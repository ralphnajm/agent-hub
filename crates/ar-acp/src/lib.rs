//! The agents installed on the machine, over the Agent Client Protocol: one
//! client for all of them, in place of an adapter each.
//!
//! An agent speaks ACP through its ACP adapter, a program that runs the
//! installed agent ([`launch`]). [`Acp`] is the app's side of one session
//! with it: a process has one ACP session, which is the thread's.
//!
//! It speaks version 2, which says when the agent works and when it's idle,
//! also when it goes on by itself, and takes a message during a turn like any
//! other. An agent with only version 1 gets an error that says so.

mod calls;
mod codex;
mod options;
mod questions;
mod quota;
mod rules;
mod updates;

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use agent_client_protocol_schema::v2::{
    self, AGENT_METHOD_NAMES as METHODS, CLIENT_METHOD_NAMES, ContentBlock, ErrorCode, PROTOCOL_LEVEL_METHOD_NAMES,
    PermissionOptionId, PermissionOptionKind as OptionKind, RequestPermissionOutcome, SessionConfigValueId,
};
use agent_client_protocol_schema::{IndexMap, ProtocolVersion};
use ar_agents::delivery::Steering;
use ar_agents::mcp::{Secret, Transport, expand, launcher_args};
use ar_agents::policy::AllowRule;
use ar_agents::{
    AgentKind, Attachment, Decoded, DetectedAgent, Event, PermissionMode, PermissionRequest, PromptAnswer, Protocol,
    Session, StartOptions,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use calls::Calls;
use options::Config;
use questions::Form;
use updates::Conversation;

/// What a checkpoint of a session over ACP starts with; the rest is the id of
/// the user's message whose turn it lies after.
const CHECKPOINT: &str = "acp:";

/// Whether `checkpoint` ([`Event::Checkpoint`]) is one a session over ACP can
/// go back to, rather than one of the agent's from before.
pub fn is_checkpoint(checkpoint: &str) -> bool {
    checkpoint.starts_with(CHECKPOINT)
}

/// The app's own variables the adapters' program goes without: what would have it be plain Bun, or
/// load the user's files.
const NOT_PASSED: [&str; 3] = ["BUN_BE_BUN", "BUN_OPTIONS", "BUN_INSPECT"];

/// Keeps Claude Code's adapter from compacting a long conversation by itself, on the user's plan, once
/// it has been idle for most of an hour: the longest wait it takes, 24 days.
const NO_IDLE_COMPACTION: (&str, &str) = ("CLAUDE_AGENT_ACP_IDLE_COMPACT_DELAY_MS", "2147483647");

/// The variable that names Anthropic's Claude Agent SDK, by its folder, which Claude Code's adapter
/// needs (`adapters/README.md`).
pub const CLAUDE_SDK: &str = "AGENT_HUB_CLAUDE_SDK";

/// What the adapters' program ends with when that SDK isn't there, or doesn't load.
pub const NO_CLAUDE_SDK: i32 = 78;

/// Starts a session with `agent`, the one installed, in `cwd`, through
/// `adapters`, the program that holds the ACP adapters.
///
/// Codex keeps a session to one process: end the one that has it before
/// resuming it in another.
pub fn launch(agent: &DetectedAgent, adapters: &Path, cwd: &Path, options: &StartOptions) -> anyhow::Result<Session> {
    let program = DetectedAgent { path: adapters.to_path_buf(), ..agent.clone() };
    Session::start(&program, Box::new(Acp::new(agent, cwd, options)), cwd, options)
}

/// A JSON-RPC line the agent wrote: a request, a notification or an answer.
#[derive(serde::Deserialize)]
struct Line {
    #[serde(default)]
    id: Value,
    method: Option<String>,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    result: Value,
    error: Option<v2::Error>,
}

/// What a request of the app's was for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Initialize,
    /// The options a session would have, to know their ids before it's opened.
    Options,
    Open,
    Rewind,
    /// A message, which starts a turn.
    Prompt,
    /// The app's message of this id, sent into the running turn.
    Steer(String),
    SetOption,
    Title,
}

/// A request of the agent's the user answers.
#[derive(Debug)]
struct Ask {
    /// Its JSON-RPC id, as the agent sent it.
    id: Value,
    answers: Answers,
}

#[derive(Debug)]
enum Answers {
    /// The options that allow and refuse, if there are such.
    Permission {
        allow: Option<PermissionOptionId>,
        reject: Option<PermissionOptionId>,
    },
    Form(Form),
}

/// Going back to a checkpoint: the agent rewinds to a cursor, which it says
/// only as it replays the conversation.
///
/// A cursor lies before a message of the user's, and is announced once that
/// message is in. The app keeps a checkpoint for the message to come, so it's
/// named by the message before, and the cursor looked up when it's needed.
#[derive(Debug)]
struct Replay {
    /// The user's message to keep, with its turn.
    keep: String,
    kept: bool,
    /// The user's message after it, the first to go.
    drop: Option<String>,
    cursor: Option<v2::CursorId>,
}

/// Where the session's opening is.
#[derive(Debug, Default, PartialEq, Eq)]
enum Opening {
    #[default]
    Waits,
    Done,
    /// It couldn't be opened; the next message tries again.
    Failed,
}

/// One session with an agent over ACP.
#[derive(Debug)]
pub struct Acp {
    agent: AgentKind,
    /// Tells its requests from those of the sessions before it, whose ids start over.
    run: u128,
    /// The installed agent's own program, which the ACP adapter runs.
    program: PathBuf,
    options: StartOptions,
    folder: PathBuf,
    next_id: u64,
    pending: HashMap<u64, Asked>,
    initialized: bool,
    /// Whether the agent says a session's options without opening one.
    says_options: bool,
    opening: Opening,
    session: Option<v2::SessionId>,
    /// Whether Codex's adapter would ask a model for the session's title, which the app has no use for.
    untitled: bool,
    /// Messages sent before the session was open.
    waiting: Vec<Vec<ContentBlock>>,
    /// The app's messages sent into the turn that waits for it, by their ids; none for one asked back since.
    joining: Vec<(String, Option<Vec<ContentBlock>>)>,
    /// Asked to stop before the session was open: what waits doesn't go.
    stopped: bool,
    replay: Option<Replay>,
    config: Config,
    calls: Calls,
    conversation: Conversation,
    asks: HashMap<String, Ask>,
    /// The names of Codex's skills, which its adapter takes in its own form.
    skills: Vec<String>,
}

/// `value` as the JSON it's sent as.
fn to_json(value: &impl Serialize) -> Value {
    // The schema's types are plain data, which always serializes.
    serde_json::to_value(value).unwrap_or_default()
}

/// Reads `value`, unless it isn't what's expected.
fn read<T: DeserializeOwned>(what: &str, value: Value) -> Option<T> {
    serde_json::from_value(value).inspect_err(|err| tracing::debug!("Can't read the agent's {what}: {err}")).ok()
}

fn answer_line(id: &Value, result: &impl Serialize) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": to_json(result)}).to_string()
}

fn notification(method: &str, params: &impl Serialize) -> String {
    json!({"jsonrpc": "2.0", "method": method, "params": to_json(params)}).to_string()
}

/// What an error says, without the wrapping agents put around the API's.
fn error_text(error: &v2::Error) -> String {
    if error.code == ErrorCode::AuthRequired {
        let why = error.message.strip_prefix("Authentication required").unwrap_or(&error.message);
        let why = why.trim_start_matches(':').trim();
        return if why.is_empty() { "Not logged in".to_owned() } else { why.to_owned() };
    }
    let details = || error.data.as_ref()?.get("details")?.as_str().filter(|details| !details.trim().is_empty());
    let message = match error.message.as_str() {
        "Internal error" => details().unwrap_or("Internal error"),
        message => message.strip_prefix("Internal error: ").unwrap_or(message),
    };
    let inner = serde_json::from_str::<Value>(message).ok();
    let inner = inner.as_ref().and_then(|body| body.pointer("/error/message")?.as_str());
    inner.unwrap_or(message).trim().to_owned()
}

impl Acp {
    pub fn new(agent: &DetectedAgent, folder: &Path, options: &StartOptions) -> Self {
        Self {
            agent: agent.kind,
            run: std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos(),
            program: if agent.kind == AgentKind::Codex { codex::native(&agent.path) } else { agent.path.clone() },
            options: options.clone(),
            folder: folder.to_path_buf(),
            next_id: 0,
            pending: HashMap::new(),
            initialized: false,
            says_options: false,
            opening: Opening::default(),
            session: None,
            untitled: agent.kind == AgentKind::Codex && options.resume.is_none(),
            waiting: Vec::new(),
            joining: Vec::new(),
            stopped: false,
            replay: None,
            config: Config::new(&options.models),
            calls: Calls::new(agent.kind != AgentKind::Codex),
            conversation: Conversation::new(options.resume.is_some(), agent.kind != AgentKind::Codex),
            asks: HashMap::new(),
            skills: Vec::new(),
        }
    }

    /// `event`, with what it says Codex's skills are kept, and named as the app names them.
    fn noted(&mut self, mut event: Event) -> Event {
        if let Event::Capabilities(offered) = &mut event
            && self.agent == AgentKind::Codex
        {
            self.skills.clear();
            for command in &mut offered.commands {
                if let Some(name) = command.name.strip_prefix('$').map(str::to_owned) {
                    self.skills.push(name.clone());
                    command.name = name;
                    command.skill = true;
                }
            }
        }
        event
    }

    /// The blocks of a message.
    fn content(&self, text: &str, attachments: &[Attachment]) -> Vec<ContentBlock> {
        match codex::with_skill(text, &self.skills) {
            Some(text) => blocks(&text, attachments),
            None => blocks(text, attachments),
        }
    }

    /// What the app knows the agent's request `id` by.
    fn key(&self, id: &Value) -> String {
        format!("{}-{id}", self.run)
    }

    fn request(&mut self, asked: Asked, method: &str, params: &impl Serialize) -> String {
        self.next_id += 1;
        self.pending.insert(self.next_id, asked);
        json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": to_json(params)}).to_string()
    }

    fn initialize(&mut self) -> String {
        let info = v2::Implementation::new("agent-hub", env!("CARGO_PKG_VERSION")).title("Agent Hub".to_owned());
        let session = v2::ClientSessionCapabilities::new().rewind(v2::SessionRewindCapabilities::new());
        let elicitation = v2::ElicitationCapabilities::new().form(v2::ElicitationFormCapabilities::new());
        let capabilities = v2::ClientCapabilities::new().session(session).elicitation(elicitation);
        let request = v2::InitializeRequest::new(ProtocolVersion::V2, info).capabilities(capabilities);
        self.request(Asked::Initialize, METHODS.initialize, &request)
    }

    /// Begins to open the session: the options first, when any is to be set.
    fn begin(&mut self) -> String {
        self.opening = Opening::Waits;
        let StartOptions { model, effort, permission_mode, extra_dirs, resume, .. } = &self.options;
        if !self.says_options || (model.is_none() && effort.is_none() && permission_mode.is_none()) {
            return self.open();
        }
        let request = v2::SessionOptionsRequest::new(self.folder.clone())
            .additional_directories(extra_dirs.clone())
            .session_id(resume.clone().map(v2::SessionId::from));
        self.request(Asked::Options, METHODS.session_options, &request)
    }

    fn open(&mut self) -> String {
        let servers = self.mcp_servers();
        let options = self
            .wanted()
            .into_iter()
            .map(|(option, value)| v2::InitialSessionConfigOption::new(option, SessionConfigValueId::from(value)));
        let options: Vec<_> = options.collect();
        let StartOptions { resume, resume_at, system_prompt, extra_dirs, .. } = self.options.clone();
        let prompt = system_prompt.map(|text| v2::SystemPrompt::new(vec![text_block(text)]));
        let Some(resume) = resume else {
            let request = v2::NewSessionRequest::new(self.folder.clone())
                .additional_directories(extra_dirs)
                .mcp_servers(servers)
                .system_prompt(prompt)
                .config_options(options);
            return self.request(Asked::Open, METHODS.session_new, &request);
        };
        self.replay = resume_at.map(|checkpoint| Replay {
            keep: checkpoint.strip_prefix(CHECKPOINT).unwrap_or(&checkpoint).to_owned(),
            kept: false,
            drop: None,
            cursor: None,
        });
        let from = self.replay.is_some().then(|| v2::ReplayFrom::Start(v2::ReplayFromStart::new()));
        // What's said from here on is of this session, before the answer comes too.
        self.session = Some(v2::SessionId::from(resume.clone()));
        let request = v2::ResumeSessionRequest::new(resume, self.folder.clone())
            .additional_directories(extra_dirs)
            .mcp_servers(servers)
            .replay_from(from)
            .system_prompt(prompt)
            .config_options(options);
        self.request(Asked::Open, METHODS.session_resume, &request)
    }

    /// The options the app sets, as far as the agent offers them, by their ids.
    fn wanted(&self) -> Vec<(String, String)> {
        let StartOptions { model, effort, permission_mode, .. } = &self.options;
        [
            model.as_ref().and_then(|model| self.config.model(model)),
            effort.as_ref().and_then(|effort| self.config.effort(effort)),
            permission_mode.and_then(|mode| self.config.mode(mode)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// The session's MCP servers. Their secrets go to the agent with them, on
    /// its input: [`Protocol::traced`] keeps them out of a trace.
    fn mcp_servers(&self) -> Vec<v2::McpServer> {
        let lookup = |name: &str| std::env::var(name).ok();
        let value = |secret: &Secret| expand(secret.expose(), &lookup);
        let launcher = self.options.mcp_launcher.as_deref();
        let servers = self.options.mcp_servers.iter().filter_map(|server| match &server.transport {
            Transport::Stdio { command, args, env, cwd } => {
                let mut command = expand(command, &lookup);
                let mut args: Vec<String> = args.iter().map(|arg| expand(arg, &lookup)).collect();
                // ACP has no word for a server's folder: the app's launcher goes there and becomes the server.
                if let (Some(cwd), Some(launcher)) = (cwd, launcher) {
                    args = launcher_args(&command, &args, &[], Some(cwd));
                    command = launcher.display().to_string();
                }
                let Some(command) = absolute(&command) else {
                    tracing::warn!(server = %server.name, command, "Left out an MCP server whose program isn't found");
                    return None;
                };
                let env = env.iter().map(|(name, secret)| v2::EnvVariable::new(name, value(secret))).collect();
                Some(v2::McpServer::Stdio(v2::McpServerStdio::new(&server.name, command).args(args).env(env)))
            }
            Transport::Remote { kind: ar_agents::mcp::RemoteKind::Http, url, headers } => {
                let headers = headers.iter().map(|(name, secret)| v2::HttpHeader::new(name, value(secret))).collect();
                Some(v2::McpServer::Http(v2::McpServerHttp::new(&server.name, expand(url, &lookup)).headers(headers)))
            }
            // The gateway speaks the older way; ACP doesn't.
            Transport::Remote { kind: ar_agents::mcp::RemoteKind::Sse, .. } => {
                tracing::warn!(server = %server.name, "Left out an MCP server that ACP has no way to reach");
                None
            }
        });
        servers.collect()
    }

    /// A message that starts a turn. A new session of Codex's is titled with the first one's first line
    /// ahead of it: its adapter asks a model for a title of its own unless there is one.
    fn message(&mut self, content: Vec<ContentBlock>) -> Vec<String> {
        let first = content.iter().find_map(|block| match block {
            ContentBlock::Text(text) if self.untitled => Some(calls::first_line(text.text.trim())),
            _ => None,
        });
        let title = first.filter(|title| !title.is_empty());
        let title = title.zip(self.session.clone()).map(|(title, session)| {
            self.untitled = false;
            self.request(Asked::Title, METHODS.session_set_title, &v2::SetSessionTitleRequest::new(session, title))
        });
        title.into_iter().chain(self.prompt(Asked::Prompt, content)).collect()
    }

    fn prompt(&mut self, asked: Asked, content: Vec<ContentBlock>) -> Option<String> {
        let request = v2::PromptRequest::new(self.session.clone()?, content);
        Some(self.request(asked, METHODS.session_prompt, &request))
    }

    fn set_option(&mut self, option: &str, value: String) -> Option<String> {
        let session = self.session.clone().filter(|_| self.opening == Opening::Done)?;
        let value = SessionConfigValueId::from(value);
        let request = v2::SetSessionConfigOptionRequest::new(session, option.to_owned(), value);
        Some(self.request(Asked::SetOption, METHODS.session_set_config_option, &request))
    }

    /// The session couldn't be opened: `why` is what the turn that waits for it ends with.
    fn fail(&mut self, why: String, decoded: &mut Decoded) {
        if !self.gave_up(&why, decoded) {
            return;
        }
        decoded.events.push(Event::TurnFinished { error: Some(why) });
    }

    /// The session couldn't go back, for the reason `why`: nothing goes to it.
    fn stay(&mut self, why: String, decoded: &mut Decoded) {
        if !self.gave_up(&why, decoded) {
            return;
        }
        decoded.events.push(Event::NotRewound { why });
    }

    /// The session isn't open, for the reason `why`. Whether a message waited for it, which has to be
    /// told: one that comes later tries again, and would be told the same a second time.
    fn gave_up(&mut self, why: &str, decoded: &mut Decoded) -> bool {
        self.opening = Opening::Failed;
        self.stopped = false;
        self.give_back(decoded);
        let waited = !std::mem::take(&mut self.waiting).is_empty();
        if !waited {
            tracing::warn!("The session didn't open, before its first message: {why}");
        }
        waited
    }

    /// Gives back what was sent into a turn that doesn't come.
    fn give_back(&mut self, decoded: &mut Decoded) {
        let joining = std::mem::take(&mut self.joining);
        decoded.events.extend(joining.into_iter().map(|(id, _)| Event::Steered { id, taken: false }));
    }

    /// The events and replies of the answer to the app's request `id`.
    fn answered(&mut self, id: u64, line: Line, decoded: &mut Decoded) {
        let Some(asked) = self.pending.remove(&id) else { return };
        match (asked, line.error) {
            (Asked::Initialize, None) => self.initialized(line.result, decoded),
            // Without the ids of its options, a session is opened as it is, and they're set after.
            (Asked::Options, error) => {
                if error.is_none()
                    && let Some(said) = read::<v2::SessionOptionsResponse>("options", line.result)
                {
                    self.config.read(said.config_options);
                }
                decoded.replies.push(self.open());
            }
            (Asked::Open, None) => self.opened(line.result, decoded),
            (Asked::Rewind, None) => self.ready(decoded),
            (Asked::Rewind, Some(error)) => self.stay(error_text(&error), decoded),
            (Asked::Initialize | Asked::Open, Some(error)) => self.fail(error_text(&error), decoded),
            (Asked::SetOption, None) => {
                if let Some(set) = read::<v2::SetSessionConfigOptionResponse>("options", line.result) {
                    self.config.read(set.config_options);
                    decoded.events.extend(self.config.events());
                }
            }
            (Asked::SetOption, Some(error)) => {
                tracing::warn!("The agent didn't change a setting: {}", error.message);
                // The app shows what holds.
                decoded.events.extend(self.config.events());
            }
            (Asked::Title, Some(error)) => tracing::info!("The agent didn't take a title: {}", error.message),
            (Asked::Prompt | Asked::Title, None) => {}
            (Asked::Prompt, Some(error)) => {
                // No turn came of it, which would end otherwise.
                if !self.conversation.working() {
                    let error = if error.code == ErrorCode::RequestCancelled { None } else { Some(error) };
                    decoded.events.extend(updates::ended(error.as_ref(), true));
                }
            }
            (Asked::Steer(id), error) => decoded.events.push(Event::Steered { id, taken: error.is_none() }),
        }
    }

    fn initialized(&mut self, result: Value, decoded: &mut Decoded) {
        // Read by itself: another version's answer has another shape.
        let version = result.get("protocolVersion").and_then(Value::as_u64);
        if version != Some(u64::from(ProtocolVersion::V2.as_u16())) {
            let version = version.map_or_else(|| "another version".to_owned(), |version| format!("version {version}"));
            let why = format!(
                "{} speaks {version} of the Agent Client Protocol. Agent Hub needs version 2.",
                self.agent.name()
            );
            self.fail(why, decoded);
            return;
        }
        self.initialized = true;
        let said = read::<v2::InitializeResponse>("capabilities", result);
        let session = said.and_then(|said| said.capabilities.session);
        self.says_options = session.is_some_and(|session| session.options.is_some());
        decoded.replies.push(self.begin());
    }

    /// The session is open: it's what the app is told of, and what waited goes.
    fn opened(&mut self, result: Value, decoded: &mut Decoded) {
        // Both answers say the options and the commands; only a new session's says its id.
        if let Some(id) = result.get("sessionId").and_then(Value::as_str) {
            self.session = Some(v2::SessionId::from(id.to_owned()));
        }
        let (options, commands) = match read::<v2::ResumeSessionResponse>("session", result) {
            Some(opened) => (opened.config_options, opened.available_commands),
            None => (Vec::new(), Vec::new()),
        };
        self.config.read(options);
        let id = self.session.as_ref().map_or_default(|id| id.0.to_string());
        let (model, folder) = (self.config.current_model(), Some(self.folder.clone()));
        decoded.events.push(Event::Started { id, model, folder });
        decoded.events.extend(self.config.events());
        let offered = self.noted(updates::capabilities(commands));
        decoded.events.push(offered);
        match self.replay.take() {
            Some(Replay { kept: false, .. } | Replay { drop: Some(_), cursor: None, .. }) => {
                let why = format!("{} can't go back to before that message.", self.agent.name());
                self.stay(why, decoded);
            }
            Some(Replay { cursor: Some(cursor), .. }) => {
                let session = self.session.clone().unwrap_or_else(|| v2::SessionId::from(String::new()));
                let request = v2::RewindSessionRequest::new(session, cursor);
                decoded.replies.push(self.request(Asked::Rewind, METHODS.session_rewind, &request));
            }
            // Nothing came after the message it goes back to, or it doesn't go back.
            Some(_) | None => self.ready(decoded),
        }
    }

    /// The session takes messages: those that waited go, unless they were stopped.
    fn ready(&mut self, decoded: &mut Decoded) {
        self.opening = Opening::Done;
        // Gone back once: a session opened again after an error goes on from there.
        self.options.resume_at = None;
        // What was picked while it opened, or couldn't be set as it did.
        for (option, value) in self.wanted() {
            if !self.config.has(&option, &value) {
                decoded.replies.extend(self.set_option(&option, value));
            }
        }
        let waiting = std::mem::take(&mut self.waiting);
        if std::mem::take(&mut self.stopped) {
            self.give_back(decoded);
            if !waiting.is_empty() {
                decoded.events.extend(updates::ended(None, true));
            }
            return;
        }
        for content in waiting {
            decoded.replies.extend(self.message(content));
        }
        for (id, content) in std::mem::take(&mut self.joining) {
            match content {
                Some(content) => decoded.replies.extend(self.prompt(Asked::Steer(id), content)),
                None => decoded.events.push(Event::Steered { id, taken: false }),
            }
        }
    }

    /// Follows the replay of the conversation up to the cursor to go back to.
    fn replayed(&mut self, update: &v2::SessionUpdate) {
        let Some(replay) = &mut self.replay else { return };
        match update {
            v2::SessionUpdate::UserMessage(v2::UserMessage { message_id, .. })
            | v2::SessionUpdate::UserMessageChunk(v2::ContentChunk { message_id, .. }) => {
                if *message_id.0 == *replay.keep {
                    replay.kept = true;
                } else if replay.kept && replay.drop.is_none() {
                    replay.drop = Some(message_id.0.to_string());
                }
            }
            v2::SessionUpdate::CursorUpdate(cursor) => {
                let before_dropped = match &cursor.anchor {
                    Some(v2::CursorAnchor::UserMessage(anchor)) => {
                        anchor.position == v2::CursorAnchorPosition::Before
                            && replay.drop.as_deref() == Some(&*anchor.message_id.0)
                    }
                    _ => false,
                };
                let rewinds = cursor.capabilities.value().is_some_and(|can| can.rewind.is_some());
                if before_dropped && rewinds {
                    replay.cursor = Some(cursor.cursor_id.clone());
                }
            }
            _ => {}
        }
    }

    /// The events of a notification.
    fn notified(&mut self, method: &str, params: Value, decoded: &mut Decoded) {
        if method == CLIENT_METHOD_NAMES.session_update {
            let Some(said) = read::<v2::UpdateSessionNotification>("update", params) else { return };
            // What the conversation was, told again while the session is opened to go back in it.
            if self.replay.is_some() {
                self.replayed(&said.update);
                return;
            }
            let own = self.session.as_ref() == Some(&said.session_id);
            if own && let v2::SessionUpdate::ConfigOptionUpdate(update) = said.update {
                self.config.read(update.config_options);
                // An answer that opens the session tells the same.
                if self.opening == Opening::Done {
                    decoded.events.extend(self.config.events());
                }
                return;
            }
            let child = (!own).then_some(&said.session_id);
            for event in self.conversation.follow(said.update, child, &mut self.calls) {
                let event = self.noted(event);
                decoded.events.push(event);
            }
        } else if method == CLIENT_METHOD_NAMES.quota_status_update {
            let said = read::<v2::QuotaStatusUpdateNotification>("quota", params);
            decoded.events.extend(said.and_then(|said| quota::from_pools(&said.pools)).map(Event::Usage));
        } else if method == PROTOCOL_LEVEL_METHOD_NAMES.cancel_request {
            // The agent doesn't wait for this answer any more: a late one isn't sent.
            self.asks.remove(&self.key(&params["requestId"]));
        }
    }

    /// The agent asks the app something: whether it may, or the user's answers.
    fn asked(&mut self, id: &Value, method: &str, params: Value, decoded: &mut Decoded) {
        let event = if method == CLIENT_METHOD_NAMES.session_request_permission {
            read::<v2::RequestPermissionRequest>("permission request", params)
                .and_then(|request| self.permission(id, request, decoded))
        } else if method == CLIENT_METHOD_NAMES.elicitation_create {
            read::<v2::CreateElicitationRequest>("questions", params).and_then(|request| self.form(id, request))
        } else {
            None
        };
        if let Some(request) = event {
            decoded.events.push(Event::PermissionRequest(request));
        } else if decoded.replies.is_empty() {
            // Answered in any case, or the agent would wait forever.
            let error = json!({"code": -32601, "message": "Not supported by Agent Hub"});
            decoded.replies.push(json!({"jsonrpc": "2.0", "id": id, "error": error}).to_string());
        }
    }

    /// The agent asks whether it may make a call. None when that's answered here.
    fn permission(
        &mut self,
        id: &Value,
        request: v2::RequestPermissionRequest,
        decoded: &mut Decoded,
    ) -> Option<PermissionRequest> {
        let call = match request.subject {
            Some(v2::RequestPermissionSubject::ToolCall(subject)) => subject.tool_call,
            // Asked about something that's no call yet: its title says what.
            subject => {
                let (id, command) = match subject {
                    Some(v2::RequestPermissionSubject::Command(asked)) => (asked.tool_call_id, Some(asked.command)),
                    _ => (None, None),
                };
                let kind = if command.is_some() { v2::ToolKind::Execute } else { v2::ToolKind::Other };
                v2::ToolCallUpdate::new(id.unwrap_or_else(|| v2::ToolCallId::from(String::new())))
                    .title(command.unwrap_or(request.title))
                    .kind(kind)
            }
        };
        let option = |kinds: [OptionKind; 2]| {
            let mut offered =
                kinds.iter().filter_map(|kind| request.options.iter().find(|option| option.kind == *kind));
            offered.next().map(|option| option.option_id.clone())
        };
        // Allowed for this call alone: what's always allowed is the app's to keep.
        let allow = option([OptionKind::AllowOnce, OptionKind::AllowAlways]);
        let reject = option([OptionKind::RejectOnce, OptionKind::RejectAlways]);
        let tool_call_id = call.tool_call_id.clone();
        let own = self.session.as_ref() == Some(&request.session_id);
        let (named, card) = self.calls.asked(call, (!own).then_some(&request.session_id));
        let card = card.and_then(|card| self.conversation.placed(card, self.calls.child_of(&tool_call_id)));
        decoded.events.extend(card);
        if self.options.allowed_tools.contains(&named.raw)
            && let Some(allow) = &allow
        {
            decoded.replies.push(selected(id, allow));
            return None;
        }
        let always = match named.kind {
            ar_agents::ToolKind::Run => updates::command_rule(&named, &request.options),
            _ => Some(AllowRule { tool: named.name.clone(), content: None }),
        };
        let key = self.key(id);
        let request = PermissionRequest {
            id: key.clone(),
            tool_call_id: Some(tool_call_id.0.to_string()).filter(|id| !id.is_empty()),
            tool: named.name,
            kind: named.kind,
            summary: named.summary,
            input: named.input.to_string(),
            always: always.map(Box::new),
            prompt: None,
        };
        if self.agent == AgentKind::Claude
            && rules::in_own_folder(&self.options.extra_dirs, &request)
            && let Some(allow) = &allow
        {
            decoded.replies.push(selected(id, allow));
            return None;
        }
        self.asks.insert(key, Ask { id: id.clone(), answers: Answers::Permission { allow, reject } });
        Some(request)
    }

    /// The agent asks the user questions.
    fn form(&mut self, id: &Value, request: v2::CreateElicitationRequest) -> Option<PermissionRequest> {
        let v2::ElicitationMode::Form(mode) = request.mode else { return None };
        let (prompt, form) = questions::read(&request.message, &mode.requested_schema);
        let tool_call_id = match mode.scope {
            v2::ElicitationScope::Session(scope) => scope.tool_call_id,
            _ => None,
        };
        let key = self.key(id);
        self.asks.insert(key.clone(), Ask { id: id.clone(), answers: Answers::Form(form) });
        Some(PermissionRequest {
            id: key,
            tool_call_id: tool_call_id.map(|id| id.0.to_string()),
            tool: "AskUserQuestion".to_owned(),
            kind: ar_agents::ToolKind::Other,
            summary: calls::first_line(&request.message),
            input: "{}".to_owned(),
            always: None,
            prompt,
        })
    }
}

/// `command` as a path from the root, looked up on `PATH` when it's a name.
fn absolute(command: &str) -> Option<PathBuf> {
    let path = PathBuf::from(command);
    if path.is_absolute() {
        return Some(path);
    }
    let endings: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat", ""] } else { &[""] };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| endings.iter().map(move |ending| dir.join(format!("{command}{ending}"))))
        .find(|path| path.is_file())
}

fn selected(id: &Value, option: &PermissionOptionId) -> String {
    let outcome = RequestPermissionOutcome::Selected(v2::SelectedPermissionOutcome::new(option.clone()));
    answer_line(id, &v2::RequestPermissionResponse::new(outcome))
}

/// The answer to `ask` for a turn that's stopped, or a request with no option for the answer.
fn cancelled(ask: &Ask) -> String {
    match ask.answers {
        Answers::Permission { .. } => {
            let outcome = RequestPermissionOutcome::Cancelled(v2::CancelledPermissionOutcome::new());
            answer_line(&ask.id, &v2::RequestPermissionResponse::new(outcome))
        }
        Answers::Form(_) => answer_line(&ask.id, &v2::CreateElicitationResponse::new(v2::ElicitationAction::Cancel)),
    }
}

fn text_block(text: String) -> ContentBlock {
    ContentBlock::Text(v2::TextContent::new(text))
}

/// A message as ACP's blocks: its text, with the files it comes with listed
/// for the agent to read, and its images.
fn blocks(text: &str, attachments: &[Attachment]) -> Vec<ContentBlock> {
    use base64::Engine as _;
    let mut text = text.to_owned();
    let mut images = Vec::new();
    let mut files = Vec::new();
    for attachment in attachments {
        match attachment {
            Attachment::Path(path) => files.push(format!("- {}", path.display())),
            Attachment::Image(image) => {
                let data = base64::engine::general_purpose::STANDARD.encode(&image.data);
                images.push(ContentBlock::Image(v2::ImageContent::new(data, image.media_type)));
            }
        }
    }
    if !files.is_empty() {
        let gap = if text.is_empty() { "" } else { "\n\n" };
        text = format!("{text}{gap}Attached files:\n{}", files.join("\n"));
    }
    let mut blocks = Vec::new();
    if !text.is_empty() || images.is_empty() {
        blocks.push(text_block(text));
    }
    blocks.extend(images);
    blocks
}

impl Protocol for Acp {
    /// Which of the adapters the program holds to run.
    fn args(&self, _: &StartOptions) -> Vec<OsString> {
        vec![self.agent.id().into()]
    }

    /// The installed agent, for the adapter to run in place of one of its own.
    fn env(&self, _: &StartOptions) -> Vec<(String, Secret)> {
        let program = Secret::new(self.program.display().to_string());
        match self.agent {
            AgentKind::Claude => vec![
                ("CLAUDE_CODE_EXECUTABLE".to_owned(), program),
                (NO_IDLE_COMPACTION.0.to_owned(), Secret::new(NO_IDLE_COMPACTION.1)),
            ],
            AgentKind::Codex => vec![("CODEX_PATH".to_owned(), program)],
            AgentKind::Hub => Vec::new(),
        }
    }

    fn env_remove(&self) -> &'static [&'static str] {
        &NOT_PASSED
    }

    fn handshake(&mut self) -> Vec<String> {
        vec![self.initialize()]
    }

    fn user_message(&mut self, text: &str, attachments: &[Attachment]) -> Vec<String> {
        let content = self.content(text, attachments);
        self.conversation.sent(text);
        if self.opening == Opening::Done {
            return self.message(content);
        }
        self.waiting.push(content);
        if self.opening == Opening::Waits {
            return Vec::new();
        }
        // It couldn't be opened before, as when another process still had it.
        if self.initialized {
            vec![self.begin()]
        } else {
            self.opening = Opening::Waits;
            vec![self.initialize()]
        }
    }

    fn steering(&self) -> Steering {
        // Codex takes a message in as it comes; Claude Code at its next point, until which it gives it back.
        if self.agent == AgentKind::Codex { Steering::AtOnce } else { Steering::NextPoint }
    }

    fn steer(&mut self, id: &str, text: &str, attachments: &[Attachment]) -> Option<Vec<String>> {
        // Claude Code takes it in at its next point; for Codex it waits until the turn has ended.
        let joins = self.steering() == Steering::NextPoint;
        if joins && self.opening == Opening::Waits && !self.waiting.is_empty() && !self.stopped {
            self.joining.push((id.to_owned(), Some(self.content(text, attachments))));
            return Some(Vec::new());
        }
        let turn = self.conversation.working() || self.pending.values().any(|asked| *asked == Asked::Prompt);
        if self.opening != Opening::Done || !turn {
            return None;
        }
        self.prompt(Asked::Steer(id.to_owned()), self.content(text, attachments)).map(|line| vec![line])
    }

    fn recall(&mut self, id: &str) -> Option<Vec<String>> {
        if let Some((_, content)) = self.joining.iter_mut().find(|(joining, _)| joining == id) {
            *content = None;
            return Some(Vec::new());
        }
        if self.steering() != Steering::NextPoint {
            return None;
        }
        let request = self.pending.iter().find(|(_, asked)| matches!(asked, Asked::Steer(steered) if steered == id));
        let request = v2::RequestId::Number(i64::try_from(*request?.0).ok()?);
        let cancel = v2::CancelRequestNotification::new(request);
        Some(vec![notification(PROTOCOL_LEVEL_METHOD_NAMES.cancel_request, &cancel)])
    }

    fn answer(&mut self, request: &PermissionRequest, allow: bool) -> Vec<String> {
        let Some(ask) = self.asks.remove(&request.id) else { return Vec::new() };
        if !allow {
            self.conversation.refused();
        }
        let option = match &ask.answers {
            Answers::Permission { allow: yes, reject: no } => if allow { yes } else { no }.as_ref(),
            Answers::Form(_) => {
                let accept = v2::ElicitationAcceptAction::new().content(IndexMap::new());
                let action = if allow { v2::ElicitationAction::Accept(accept) } else { v2::ElicitationAction::Decline };
                return vec![answer_line(&ask.id, &v2::CreateElicitationResponse::new(action))];
            }
        };
        vec![option.map_or_else(|| cancelled(&ask), |option| selected(&ask.id, option))]
    }

    fn answer_prompt(&mut self, request: &PermissionRequest, answer: &PromptAnswer) -> Vec<String> {
        let PromptAnswer::Answers(answers) = answer;
        let Some(Ask { id, answers: Answers::Form(form) }) = self.asks.get(&request.id) else {
            return self.answer(request, true);
        };
        let accept = v2::ElicitationAcceptAction::new().content(form.content(answers));
        let line = answer_line(id, &v2::CreateElicitationResponse::new(v2::ElicitationAction::Accept(accept)));
        self.asks.remove(&request.id);
        vec![line]
    }

    /// Without the values of the MCP servers' variables and headers.
    fn traced<'a>(&self, line: &'a str) -> Cow<'a, str> {
        if !line.contains("\"mcpServers\"") {
            return Cow::Borrowed(line);
        }
        let Ok(mut message) = serde_json::from_str::<Value>(line) else { return Cow::Borrowed("…") };
        let servers = message.pointer_mut("/params/mcpServers").and_then(Value::as_array_mut);
        for server in servers.into_iter().flatten() {
            for held in ["env", "headers"] {
                for pair in server.get_mut(held).and_then(Value::as_array_mut).into_iter().flatten() {
                    pair["value"] = json!("…");
                }
            }
        }
        Cow::Owned(message.to_string())
    }

    fn allows(&self, rule: &AllowRule, request: &PermissionRequest) -> bool {
        rules::covers(rule, request)
    }

    fn set_model(&mut self, id: &str) -> Vec<String> {
        self.options.model = Some(id.to_owned());
        let set = self.config.model(id);
        set.and_then(|(option, value)| self.set_option(&option, value)).into_iter().collect()
    }

    fn set_effort(&mut self, effort: &str) -> Vec<String> {
        self.options.effort = Some(effort.to_owned());
        let set = self.config.effort(effort);
        set.and_then(|(option, value)| self.set_option(&option, value)).into_iter().collect()
    }

    fn set_permission_mode(&mut self, mode: PermissionMode) -> Option<Vec<String>> {
        self.options.permission_mode = Some(mode);
        if self.opening != Opening::Done {
            return Some(Vec::new());
        }
        let (option, value) = self.config.mode(mode)?;
        Some(self.set_option(&option, value).into_iter().collect())
    }

    fn request_context_usage(&mut self) -> Vec<String> {
        // The agent says it by itself as it changes.
        Vec::new()
    }

    fn interrupt(&mut self) -> Vec<String> {
        let Some(session) = self.session.clone().filter(|_| self.opening == Opening::Done) else {
            self.stopped = !self.waiting.is_empty();
            return Vec::new();
        };
        self.conversation.stopped();
        let mut lines = vec![notification(METHODS.session_cancel, &v2::CancelSessionNotification::new(session))];
        // What it asked is answered too, which stopping asks of a client.
        lines.extend(self.asks.drain().map(|(_, ask)| cancelled(&ask)));
        lines
    }

    fn decode(&mut self, line: &str) -> Decoded {
        let mut decoded = Decoded::default();
        let Ok(message) = serde_json::from_str::<Line>(line) else {
            tracing::debug!(line, "The agent wrote a line the client can't read");
            return decoded;
        };
        match (message.id.is_null(), message.method.clone()) {
            (false, Some(method)) => self.asked(&message.id, &method, message.params, &mut decoded),
            (true, Some(method)) => self.notified(&method, message.params, &mut decoded),
            (false, None) => {
                if let Some(id) = message.id.as_u64() {
                    self.answered(id, message, &mut decoded);
                }
            }
            (true, None) => {}
        }
        decoded
    }
}
