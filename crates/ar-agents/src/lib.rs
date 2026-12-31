//! The coding agents installed on the machine, and sessions with them.
//!
//! Each agent CLI speaks its own structured protocol over stdin/stdout, which
//! a [`Protocol`] translates to and from the agent-neutral [`Event`]s the chat
//! shows. A [`Session`] runs the agent's process and moves lines between it
//! and its protocol, so adding an agent means adding a protocol, in its own
//! adapter crate. Nothing here knows a particular agent's protocol.

pub mod background;
pub mod config;
pub mod decision;
pub mod delivery;
pub mod handoff;
pub mod mcp;
pub mod policy;
pub mod prompts;
pub mod sign_in;
pub mod supervisor;
pub mod title;
pub mod transcript;
pub mod usage;

use std::any::Any;
use std::borrow::Cow;
use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use title::TitleRequest;

/// Whose models an agent runs, on the user's plan with them: what the user
/// signs in to, and what usage and limits are of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Claude Code's sign-in.
    Claude,
    ChatGpt,
}

impl Provider {
    pub const ALL: [Self; 2] = [Self::Claude, Self::ChatGpt];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::ChatGpt => "ChatGPT",
        }
    }

    /// Its id, as it's stored and as tools name it.
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::ChatGpt => "chatgpt",
        }
    }
}

/// A coding agent the app knows about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Claude,
    Codex,
    /// Agent Hub's own agent, run by the helper that comes with the app.
    Hub,
}

impl AgentKind {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Hub];

    /// Whose plan the turns of a thread on `model` count against. Agent Hub's
    /// own agent goes by its model, GPT when none is known (its default); a
    /// model of neither provider is on no plan.
    pub fn plan(self, model: Option<&str>) -> Option<Provider> {
        match (self, model) {
            (Self::Claude, _) => Some(Provider::Claude),
            (Self::Codex, _) | (Self::Hub, None) => Some(Provider::ChatGpt),
            (Self::Hub, Some(model)) if model.starts_with("claude-code/") => Some(Provider::Claude),
            (Self::Hub, Some(model)) => model.starts_with("openai-codex/").then_some(Provider::ChatGpt),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Hub => "Hub",
        }
    }

    /// Its id, as tools and settings name it (`claude`, `codex`, `hub`).
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude | Self::Codex => self.program(),
            Self::Hub => "hub",
        }
    }

    /// The name of the agent's command.
    fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Hub => "agent-hub-pi",
        }
    }

    /// Where the agent's installer puts the command when it may not be on `PATH`,
    /// such as for apps started from the desktop rather than a shell.
    fn usual_locations(self, home: &Path) -> Vec<PathBuf> {
        match self {
            Self::Claude => vec![home.join(".local/bin"), home.join(".claude/local")],
            Self::Codex => vec![home.join(".local/bin"), home.join(".npm-global/bin")],
            Self::Hub => Vec::new(),
        }
    }
}

/// Whether an installed agent can be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Readiness {
    Ready,
    /// Its version is older than its adapter supports.
    Unsupported {
        version: String,
        minimum: String,
    },
    /// It isn't signed in; `command` signs in.
    SignedOut {
        command: String,
    },
    /// It couldn't be checked, so it may still work.
    Unknown(String),
}

/// How the app drives one agent CLI. Each lives in its own crate; the app
/// maps an [`AgentKind`] to its adapter.
pub trait Adapter: Send + Sync {
    fn kind(&self) -> AgentKind;

    /// A fresh protocol for one session.
    fn protocol(&self) -> Box<dyn Protocol>;

    /// Whether `agent` can be used: a supported version, signed in. It runs
    /// the CLI, so call it off the UI thread.
    fn check(&self, agent: &DetectedAgent) -> Readiness;

    /// The folders the user used the agent in, with when they last did (Unix
    /// seconds, 0 when unknown), from the agent's own records in `home`.
    fn used_folders(&self, home: &Path) -> Vec<(PathBuf, u64)>;

    /// What the user can do about an error the agent reported, if the
    /// adapter knows; shown with the error.
    fn hint(&self, _error: &str) -> Option<String> {
        None
    }

    /// The provider to sign in to for `error`, when that's what it takes.
    fn needs_sign_in(&self, _error: &str) -> Option<Provider> {
        None
    }

    /// Whether `error`, which failed a turn, is a passing one the app tries
    /// again by itself, such as the agent's sign-in being renewed by another
    /// process at the same time. Never for one the user has to act on.
    fn transient_error(&self, _error: &str) -> bool {
        false
    }

    /// When the stored sign-in needs renewing, in Unix seconds, read from the
    /// agent's own files in `home` (read only; nothing is kept). None when
    /// unknown, or when the agent keeps it elsewhere.
    fn sign_in_expiry(&self, _home: &Path) -> Option<i64> {
        None
    }

    /// Whether the agent's sessions can start in a new git worktree of their
    /// own: one its adapter sees to ([`StartOptions::worktree`]), or that the
    /// app makes for its own agent.
    fn worktrees(&self) -> bool {
        false
    }

    /// Whether the agent has a tool of its own to ask the user questions with. One
    /// without is given the app's ([`ASK_USER`]).
    fn asks_questions(&self) -> bool {
        true
    }

    /// For an agent whose own conversation the app stores: the version of the
    /// format its entries are in ([`ContextEntry::format`]), the only one it
    /// takes back. None for an agent that keeps its sessions itself.
    fn context_format(&self) -> Option<u32> {
        None
    }

    /// The model a ticket's work runs on when the ticket names none, as the
    /// agent takes it: its strongest when the ticket asks for it. None leaves
    /// the agent's own default.
    fn ticket_model(&self, _strongest: bool) -> Option<String> {
        None
    }

    /// A short title for a chat, from its first message and the start of the
    /// reply, through one request to the agent's CLI on a small model: no
    /// session, no tools, no MCP servers. It runs the CLI, so call it off
    /// the UI thread. `Ok(None)` for an agent with no such request, or an
    /// answer that isn't a title.
    fn name_chat(&self, _agent: &DetectedAgent, _request: &TitleRequest) -> Result<Option<String>> {
        Ok(None)
    }

    /// The changes to files a call of the tool `name` with `input` (JSON)
    /// makes, when it's one of the agent's file-editing tools.
    fn edits(&self, _name: &str, _input: &str) -> Vec<FileEdit> {
        Vec::new()
    }

    /// How `repo` sets the agent up, from the agent's files: the user's
    /// in `home` and the repo's. Reads files, so call it off the UI thread.
    fn repo_config(&self, _repo: &Path, _home: &Path) -> config::RepoConfig {
        config::RepoConfig::default()
    }

    /// The MCP servers set up in the agent's own files, whole (with the
    /// values of their environment variables and headers): the user's in
    /// `home`, and `repo`'s when given. For importing them into the app's
    /// own list; reads files, so call it off the UI thread.
    fn own_mcp_servers(&self, _repo: Option<&Path>, _home: &Path) -> Vec<mcp::Found> {
        Vec::new()
    }

    /// The agent's own files that can hold MCP servers: the user's in `home`,
    /// and `repo`'s when given. Copied aside before they're imported.
    fn mcp_config_files(&self, _repo: Option<&Path>, _home: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    /// The signed-in account's usage of its plan's limits, read from the
    /// CLI, whole; `None` when the agent has no such limits (an API key).
    /// Starts the CLI, so call it off the UI thread.
    fn usage(&self, _agent: &DetectedAgent) -> Result<Option<usage::UsageUpdate>> {
        Ok(None)
    }

    /// Redeems one confirmed reset through the signed-in CLI. Call off the UI thread.
    fn apply_limit_reset(&self, agent: &DetectedAgent, _request: &usage::ResetRequest) -> Result<()> {
        anyhow::bail!("{} doesn't support applying limit resets here", agent.kind.name())
    }

    /// Starts a session with `agent` in `cwd`.
    fn launch(&self, agent: &DetectedAgent, cwd: &Path, options: &StartOptions) -> Result<Session> {
        Session::start(agent, self.protocol(), cwd, options)
    }
}

/// The `major.minor.patch` at the start of a version line such as `2.1.332 (Claude Code)`.
pub fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let word = text.split_whitespace().find(|word| word.starts_with(|c: char| c.is_ascii_digit()))?;
    let mut parts = word.split(|c: char| !c.is_ascii_digit()).filter(|part| !part.is_empty());
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next().and_then(|p| p.parse().ok()).unwrap_or(0),
    ))
}

/// An agent found on the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedAgent {
    pub kind: AgentKind,
    pub path: PathBuf,
    pub version: Option<String>,
}

impl DetectedAgent {
    /// Stands for an agent whose program isn't on this machine, so that what
    /// ran on it still names it. Nothing runs it.
    pub fn missing(kind: AgentKind) -> Self {
        Self { kind, path: PathBuf::new(), version: None }
    }

    pub fn is_missing(&self) -> bool {
        self.path.as_os_str().is_empty()
    }
}

/// The agents installed on the machine, in the order of [`AgentKind::ALL`].
pub fn detect() -> Vec<DetectedAgent> {
    AgentKind::ALL.into_iter().filter_map(|kind| detect_at(kind, &program_path(kind)?)).collect()
}

/// Names the helper to run as Agent Hub's own agent, for tests (debug builds).
const HELPER_HOOK: &str = "AR_TEST_HUB_HELPER";
/// The folders the other agents are looked for in instead of `PATH`'s, for tests
/// (debug builds): those of the machine they run on aren't theirs to start.
const PATH_HOOK: &str = "AR_TEST_AGENT_PATH";

/// The folders a program that comes with the app is looked for in, given the one the app
/// runs from: beside the app, as it's installed; else where a build puts it
/// (`target/<built>/bin`, beside `target/debug`, which tests run further down in).
fn shipped_dirs(app: &Path, built: &str) -> Vec<PathBuf> {
    let up = if cfg!(debug_assertions) { 6 } else { 1 };
    let targets = app.ancestors().skip(1).take(up).map(|target| target.join(built).join("bin"));
    std::iter::once(app.to_path_buf()).chain(targets).collect()
}

/// The program that holds the ACP adapters of Claude Code and Codex, which comes with the app.
pub fn adapters_path() -> Option<PathBuf> {
    let app = std::env::current_exe().ok()?;
    find_program("agent-hub-acp", None, &shipped_dirs(app.parent()?, "adapters"))
}

/// Where the CLI would be launched from, without running it.
pub fn program_path(kind: AgentKind) -> Option<PathBuf> {
    // The app's own helper is the one it came with, never another found on `PATH`.
    if kind == AgentKind::Hub {
        if cfg!(debug_assertions)
            && let Some(path) = std::env::var_os(HELPER_HOOK)
        {
            return Some(PathBuf::from(path)).filter(|path| is_executable(path));
        }
        let app = std::env::current_exe().ok()?;
        return find_program(kind.program(), None, &shipped_dirs(app.parent()?, "helper"));
    }
    let extra = std::env::home_dir().as_deref().map_or_default(|home| kind.usual_locations(home));
    let hook = if cfg!(debug_assertions) { std::env::var_os(PATH_HOOK) } else { None };
    find_program(kind.program(), hook.or_else(|| std::env::var_os("PATH")).as_ref(), &extra)
}

/// The first executable named `name` in `path_var`'s directories, then in `extra`.
fn find_program(name: &str, path_var: Option<&OsString>, extra: &[PathBuf]) -> Option<PathBuf> {
    let dirs = path_var.map(std::env::split_paths).into_iter().flatten().chain(extra.iter().cloned());
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"].iter().map(|ext| format!("{name}.{ext}")).collect()
    } else {
        vec![name.to_owned()]
    };
    dirs.flat_map(|dir| names.iter().map(move |name| dir.join(name))).find(|path| is_executable(path))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// The first line `program --version` prints, if it runs.
fn version(program: &Path) -> Option<String> {
    let output = Command::new(program).arg("--version").stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next()?.trim();
    (output.status.success() && !line.is_empty()).then(|| line.to_owned())
}

/// Something the user attaches to a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attachment {
    /// A file or folder, which the agent reads itself.
    Path(PathBuf),
    /// An image, such as a pasted screenshot, sent along with the message.
    Image(Image),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Such as `image/png`.
    pub media_type: &'static str,
    pub data: Vec<u8>,
}

impl Image {
    /// The media types agents accept for images.
    pub const MEDIA_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
}

impl Attachment {
    /// A short name for the attachment, for the user.
    pub fn label(&self) -> String {
        match self {
            Self::Path(path) => {
                path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
            }
            Self::Image(_) => "Image".to_owned(),
        }
    }
}

/// What a tool does, whatever the agent calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolKind {
    /// Reads files or pages.
    Read,
    /// Looks for files, text or answers on the web.
    Search,
    /// Changes files.
    Edit,
    /// Runs commands.
    Run,
    /// Hands work to another agent.
    Delegate,
    /// Follows a skill's instructions.
    Skill,
    #[default]
    Other,
}

/// A model the agent can switch to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    /// What the agent calls it when switching.
    pub id: String,
    /// The model it runs, as the agent reports the session's model.
    pub model: Option<String>,
    pub name: String,
    /// The effort levels it takes, lowest first; empty when it has none.
    pub efforts: Vec<String>,
    /// What its adapter needs to run it again without asking the agent, to
    /// keep with the model and give back in [`StartOptions::models`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Usage reported for work performed, separate from the size of its context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkUsage {
    pub tokens: Option<u64>,
    /// Billionths of a US dollar, to keep small API charges without rounding each turn to cents.
    pub cost_usd_nanos: Option<u64>,
}

impl WorkUsage {
    pub fn add(&mut self, usage: Self) {
        if let Some(tokens) = usage.tokens {
            self.tokens = Some(self.tokens.unwrap_or_default().saturating_add(tokens));
        }
        if let Some(cost) = usage.cost_usd_nanos {
            self.cost_usd_nanos = Some(self.cost_usd_nanos.unwrap_or_default().saturating_add(cost));
        }
    }

    #[allow(clippy::cast_precision_loss)]
    pub fn cost_usd(self) -> Option<f64> {
        self.cost_usd_nanos.map(|nanos| nanos as f64 / 1_000_000_000.0)
    }
}

/// How much of the context window the conversation takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextUsage {
    /// The tokens counted as used, out of `max`.
    pub used: u64,
    pub max: u64,
    pub categories: Vec<ContextCategory>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCategory {
    pub name: String,
    pub tokens: u64,
    pub kind: ContextKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextKind {
    /// Counted in the used tokens.
    Used,
    /// Kept free so the conversation can be compacted.
    Buffer,
    Free,
    /// Loaded only when needed, so not counted.
    Deferred,
}

/// A step of the agent's plan for its work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: StepStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    #[default]
    Pending,
    InProgress,
    Done,
}

/// What happened in a session, in the order it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The agent is ready; `id` resumes the conversation later. `folder` is
    /// where it works, when it says: another than it was started in when it
    /// made a worktree for the session, or went back to the one it made.
    Started {
        id: String,
        model: Option<String>,
        folder: Option<PathBuf>,
    },
    /// The agent began a new block of reply text.
    TextStarted,
    /// More of the current block of reply text.
    TextDelta(String),
    /// The agent starts the message it's writing over, as when its request
    /// failed partway: what it wrote and thought of it so far is gone.
    Dropped,
    /// The agent called a tool.
    ToolCall(ToolCall),
    /// A tool call finished.
    ToolResult {
        id: String,
        output: String,
        is_error: bool,
    },
    /// The agent called a tool the app runs for it ([`StartOptions::app_tools`]);
    /// answer with [`Session::answer_app_tool`]. It's shown by its [`Event::ToolCall`].
    AppToolCall(AppToolCall),
    /// The answer to the [`Event::AppToolCall`] `id` isn't needed any more.
    AppToolCancelled {
        id: String,
    },
    /// The agent asks whether it may call a tool; answer with [`Session::answer`].
    PermissionRequest(PermissionRequest),
    /// The turn is about to finish with an error that passes by itself
    /// ([`Event::TurnFinished`] follows, saying so in a sentence); `detail` is
    /// what the agent said of it.
    PassingError {
        why: PassingError,
        detail: String,
    },
    /// The agent finished its turn and waits for the next message.
    TurnFinished {
        error: Option<String>,
    },
    /// The agent's process ended.
    Exited {
        error: Option<String>,
    },
    /// The models the user can pick.
    Models(Vec<ModelOption>),
    /// The model and effort in use, as far as the agent says.
    Settings {
        model: Option<String>,
        effort: Option<String>,
    },
    /// The mode the agent works in, as it says; it may change it by itself,
    /// such as when a plan it made is approved.
    PermissionMode(PermissionMode),
    /// How full the context window is; ask with [`Session::request_context_usage`].
    ContextUsage(ContextUsage),
    WorkUsage(WorkUsage),
    /// The models the turn ran on, as the agent names them: a cheaper one may
    /// implement what a stronger one planned, and helpers may use others.
    ModelsUsed(Vec<String>),
    /// The agent moved to work in another folder, such as a git worktree it
    /// made; `None` when it went back to where the session started.
    WorkspaceChanged {
        folder: Option<PathBuf>,
    },
    /// The agent's plan for its work, whole, as it set or updated it.
    Plan(Vec<PlanStep>),
    /// What the session offers: commands, skills, subagents and MCP servers;
    /// whole, again each time the agent says more.
    Capabilities(Capabilities),
    /// The agent began thinking before it replies.
    ThinkingStarted,
    /// More of its thinking. Agents may keep the text to themselves, so it
    /// can stay empty.
    ThinkingDelta(String),
    /// The conversation was summarized to free up context.
    Compacted(Compaction),
    /// A subagent started on the task the tool call `tool_call_id` gave it.
    SubagentStarted {
        tool_call_id: String,
        subagent: Option<String>,
        description: String,
    },
    /// What a subagent is doing now.
    SubagentProgress {
        tool_call_id: String,
        description: String,
    },
    /// A subagent finished; `error` says why when it failed.
    SubagentFinished {
        tool_call_id: String,
        error: Option<String>,
    },
    /// The session couldn't go back to where it was to ([`StartOptions::resume_at`]), for the reason
    /// `why`: what it was sent hasn't gone, and won't.
    NotRewound {
        why: String,
    },
    /// Something a subagent did (its text, tool calls and results), under the
    /// tool call that started it.
    Subagent {
        tool_call_id: String,
        event: Box<Event>,
    },
    /// What the agent said about its plan's usage limits: the windows it
    /// reported, and whether it refuses work until one resets.
    Usage(usage::UsageUpdate),
    /// A request was charged to usage credits that the plan's limits were to
    /// cover: no further turn on that plan until `until` (Unix seconds).
    CreditsCharged {
        until: Option<i64>,
    },
    /// The sign-in's access token the app gave the session is about to expire,
    /// or was refused (`refused` is when that one expires); answer with
    /// [`Session::give_token`].
    TokenNeeded {
        refused: Option<i64>,
    },
    /// A bot's conversation is about to be compacted, or has run long enough
    /// to start over ([`BotSession`]): `text` is what the bot wrote for
    /// after, none when it couldn't. Answer with [`Session::answer_handoff`].
    Handoff {
        text: Option<String>,
    },
    /// The outcome of a short session asked to redeem one reset.
    LimitResetApplied(Result<(), String>),
    /// The agent wrote a message the conversation can later be rewound to,
    /// dropping what came after it; `id` names it ([`StartOptions::resume_at`]).
    Checkpoint {
        id: String,
    },
    /// The agent added an entry to its own conversation, which the app stores
    /// for it ([`Adapter::context_format`]) and gives back in
    /// [`StartOptions::context`].
    ContextEntry(ContextEntry),
    /// The message `id`, sent into the running turn ([`Session::steer`]),
    /// was taken in (`taken`), or given back unread, as asked
    /// ([`Session::recall`]) or because the agent couldn't take it now.
    Steered {
        id: String,
        taken: bool,
    },
    /// How many pieces of work the agent started are still going on outside
    /// its turn, such as commands it runs in the background; when one ends,
    /// the agent takes up its work again by itself. Said each time it changes.
    BackgroundWork {
        running: usize,
    },
}

/// Why a turn failed that goes through once that has passed: the app tries it again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassingError {
    /// The agent's sign-in was being renewed by another process ([`Adapter::transient_error`]).
    #[default]
    SignIn,
    /// The model's provider couldn't be reached, as without a network.
    Unreachable,
    /// The provider answered with an error of its own, such as being overloaded.
    Busy,
}

impl Event {
    /// Whether the agent writes, thinks or calls a tool: with no turn running, it went on by itself.
    pub fn is_work(&self) -> bool {
        matches!(
            self,
            Self::TextStarted | Self::TextDelta(_) | Self::ThinkingStarted | Self::ThinkingDelta(_) | Self::ToolCall(_)
        )
    }

    /// Whether the agent got an answer from the model's API for this, which
    /// means its sign-in was good (or renewed): not the start-up before it.
    pub fn from_model(&self) -> bool {
        matches!(
            self,
            Self::TextStarted | Self::ThinkingStarted | Self::ToolCall(_) | Self::Usage(_) | Self::TurnFinished { .. }
        )
    }
}

/// An entry of an agent's own conversation, as the model is sent it: what the
/// chat's items can't rebuild exactly. Only its adapter reads what's in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntry {
    pub id: String,
    /// The entry it follows; none for a conversation's first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The version of the format `json` is in.
    pub format: u32,
    /// Whether it's a message the agent was sent, rather than its own doing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt: bool,
    /// For an entry that summarizes the conversation: the id of the first
    /// entry still sent as it was, its own if none is. The next session is
    /// given nothing from before that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeps: Option<String>,
    /// The entry, to the letter: written again from parsed values, a tool
    /// call's input could change, and with it what the model is sent.
    pub json: String,
}

/// A bot's own thread, as the app's own agent runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotSession {
    /// What it's told of itself. Its conversation keeps the first one it was
    /// given until it's compacted, so editing the bot's memory doesn't change
    /// what every later request starts with.
    pub prompt: String,
    /// What it's asked before its conversation is compacted: its reply is
    /// what stands for the part summarized ([`Event::Handoff`]).
    pub handoff_request: String,
    /// The context, in tokens, past which that is.
    pub handoff_at: u64,
    /// Whether to compact before this turn's message, however small the
    /// context: the bot has run long enough.
    pub handoff_due: bool,
}

/// What a session offers the user and the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// What the user can start a message with, such as `/review`; skills too.
    pub commands: Vec<SlashCommand>,
    /// The subagents the agent can hand work to.
    pub subagents: Vec<Subagent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    /// Without the leading `/`.
    pub name: String,
    pub description: String,
    /// What to type after it, such as `<name>`, if it takes something.
    pub argument_hint: Option<String>,
    /// Whether it's a skill: instructions the agent can also use by itself.
    pub skill: bool,
    pub source: Source,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagent {
    pub name: String,
    pub description: String,
    pub source: Source,
}

/// Where a command, skill, subagent or MCP server comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The agent's own.
    Builtin,
    /// The user's, for every repo.
    User,
    /// The repo's.
    Project,
    /// A plugin's.
    Plugin,
    /// The user's account with the agent's maker, such as a connector.
    Account,
    Unknown,
}

/// A summary of the conversation that replaced it, to free up context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compaction {
    /// Whether the user asked for it, rather than the agent doing it when the context filled up.
    pub manual: bool,
    /// The context's size before and after, in tokens, when the agent says.
    pub tokens_before: Option<u64>,
    pub tokens_after: Option<u64>,
}

/// A change a tool call makes to a file: `old` text becomes `new`. A file
/// written whole has no `old`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdit {
    pub path: PathBuf,
    pub old: String,
    pub new: String,
}

/// A call of one of the agent's tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    /// The tool, as the agent names it (and asks about it, and rules allow it).
    pub name: String,
    /// The tool's own name, to show: without its MCP server's, for one.
    pub label: String,
    /// The MCP server the tool is from, if it is one's.
    pub server: Option<String>,
    pub kind: ToolKind,
    /// The call in a line, such as the command or the file.
    pub summary: String,
    /// The tool's input, as the agent sent it (JSON).
    pub input: String,
}

/// A tool the app runs for the agent over the session itself, without an MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppTool {
    /// As an MCP server's: `mcp__<server>__<tool>`, so it's shown and allowed as one.
    pub name: String,
    pub description: String,
    /// The JSON schema of its input.
    pub input_schema: serde_json::Value,
    /// Whether the model isn't told of it at the start, and finds it by searching.
    pub searched: bool,
}

/// A part of what a call of an [`AppTool`] answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolContent {
    Text(String),
    Image {
        media_type: String,
        /// Base64.
        data: String,
    },
}

/// The call Agent Hub's own agent's `bash` makes of the app to run a command
/// in the background: no tool any agent is offered.
pub const BACKGROUND_COMMAND: &str = "bash_background";

/// The call it makes in a bot's own thread to run any command, which the app
/// may answer before the command ends: no tool either.
pub const RUN_COMMAND: &str = "bash_run";

/// A call of an [`AppTool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppToolCall {
    pub id: String,
    pub name: String,
    pub input: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRequest {
    /// Identifies the request in the answer.
    pub id: String,
    /// The tool call it is about, when the agent says.
    pub tool_call_id: Option<String>,
    pub tool: String,
    pub kind: ToolKind,
    pub summary: String,
    /// The tool's input, as the agent sent it.
    pub input: String,
    /// The rule that would allow calls like this one from now on, as the
    /// agent suggests it, for "Always allow"; `None` when it has none.
    #[serde(default)]
    pub always: Option<Box<policy::AllowRule>>,
    /// What the agent asks the user, when the tool is a way of asking
    /// rather than doing something: questions, or a plan to approve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<Prompt>,
}

/// The app's own tool that asks the user questions, for the agents without one ([`Adapter::asks_questions`]), as
/// an agent calls it.
pub const ASK_USER: &str = "mcp__agent-hub__ask_user";

impl PermissionRequest {
    /// Whether no call waits for the answer: asked with [`ASK_USER`], which returns at once, so the answer goes to
    /// the agent as a message. It outlives the turn it was asked in, and the app's run.
    pub fn is_posted(&self) -> bool {
        self.tool == ASK_USER && self.prompt.is_some()
    }
}

/// What the agent asks the user through a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Prompt {
    /// Questions, each with options to pick from.
    Questions { questions: Vec<Question> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    /// A short name for it, such as "Library".
    #[serde(default)]
    pub header: String,
    pub options: Vec<Choice>,
    /// Whether more than one option can be picked.
    #[serde(default)]
    pub multiple: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// The answer to one [`Question`]: the options picked, and the answer the
/// user wrote in their own words, if they did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// The labels of the options picked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picked: Vec<String>,
    /// The user's own answer, typed in; empty when they only picked.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub typed: String,
}

impl Answer {
    /// The options with `labels`, picked.
    pub fn picked<S: Into<String>>(labels: impl IntoIterator<Item = S>) -> Self {
        Self { picked: labels.into_iter().map(Into::into).collect(), typed: String::new() }
    }

    /// An answer in the user's own words.
    pub fn typed(text: impl Into<String>) -> Self {
        Self { picked: Vec::new(), typed: text.into() }
    }

    /// Whether it answers nothing: nothing picked, nothing written.
    pub fn is_empty(&self) -> bool {
        self.picked.iter().all(|label| label.trim().is_empty()) && self.typed.trim().is_empty()
    }

    /// The answer in a line: the labels picked, then the text written.
    pub fn text(&self) -> String {
        self.picked
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(self.typed.as_str()))
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The user's answer to a [`Prompt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptAnswer {
    /// The answer to each question, in the questions' order.
    Answers(Vec<Answer>),
}

/// What a protocol makes of a line the agent wrote.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    pub events: Vec<Event>,
    /// Lines to write back to the agent right away.
    pub replies: Vec<String>,
}

/// Translates between an agent's structured stdin/stdout protocol and [`Event`]s.
pub trait Protocol: Send {
    /// The arguments that start the agent in its structured mode.
    fn args(&self, options: &StartOptions) -> Vec<OsString>;
    /// Variables the agent's process gets besides the app's own, such as the
    /// secrets its MCP servers' configuration names ([`mcp::Plan`]).
    fn env(&self, _options: &StartOptions) -> Vec<(String, mcp::Secret)> {
        Vec::new()
    }
    /// The app's own variables the agent's process goes without.
    fn env_remove(&self) -> &'static [&'static str] {
        &[]
    }
    /// Whether the agent's process runs one turn and ends with it: the
    /// session is over at its [`Event::TurnFinished`], and the next message
    /// starts another.
    fn ends_with_turn(&self) -> bool {
        false
    }

    /// Whether its shells record their process groups
    /// ([`supervisor::COMMANDS_ENV`]), for the app to end what they leave
    /// behind: one whose commands the app has no other hold on.
    fn records_commands(&self) -> bool {
        false
    }
    /// Lines to write as soon as the agent has started.
    fn handshake(&mut self) -> Vec<String>;
    fn user_message(&mut self, text: &str, attachments: &[Attachment]) -> Vec<String>;
    fn answer(&mut self, request: &PermissionRequest, allow: bool) -> Vec<String>;
    /// Answers a request that asks the user something ([`PermissionRequest::prompt`]).
    /// Without the agent's own way, it is allowed.
    fn answer_prompt(&mut self, request: &PermissionRequest, _answer: &PromptAnswer) -> Vec<String> {
        self.answer(request, true)
    }
    /// Answers the call `id` of one of the app's tools ([`Event::AppToolCall`]).
    fn answer_app_tool(&mut self, _id: &str, _content: &[ToolContent], _is_error: bool) -> Vec<String> {
        Vec::new()
    }
    /// Says how far the call `id` of one of the app's tools has got.
    fn app_tool_progress(&mut self, _id: &str, _text: &str) -> Vec<String> {
        Vec::new()
    }
    /// Answers [`Event::TokenNeeded`] with the token, or with why there's none.
    fn give_token(&mut self, _token: Result<&AccessToken, &str>) -> Vec<String> {
        Vec::new()
    }
    /// Answers [`Event::Handoff`] with what the bot is told of itself from
    /// here on, and with what stands for the summarized part of its
    /// conversation; none leaves that to the agent.
    fn answer_handoff(&mut self, _prompt: &str, _summary: Option<&str>) -> Vec<String> {
        Vec::new()
    }
    /// A line sent to the agent as a session trace may keep it: without the
    /// secrets it holds.
    fn traced<'a>(&self, line: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(line)
    }
    /// Whether `rule` covers `request`. Without the agent's own rule
    /// language, only a rule for the whole tool does.
    fn allows(&self, rule: &policy::AllowRule, request: &PermissionRequest) -> bool {
        rule.tool == request.tool && rule.content.is_none()
    }
    fn set_model(&mut self, id: &str) -> Vec<String>;
    fn set_effort(&mut self, effort: &str) -> Vec<String>;
    /// Switches the running session to `mode`: the lines to write, or `None`
    /// when the agent can't switch while it runs (the mode then waits for
    /// the next session).
    fn set_permission_mode(&mut self, _mode: PermissionMode) -> Option<Vec<String>> {
        None
    }
    fn request_context_usage(&mut self) -> Vec<String>;
    /// Stops the turn the agent is working on.
    fn interrupt(&mut self) -> Vec<String>;
    /// How the agent takes a message sent while a turn runs. Without its
    /// own way, the message waits for the turn to finish.
    fn steering(&self) -> delivery::Steering {
        delivery::Steering::BetweenTurns
    }
    /// The lines that send `text` into the running turn as the message
    /// `id`, which the agent answers with [`Event::Steered`]; `None` when it
    /// can't take a message now.
    fn steer(&mut self, _id: &str, _text: &str, _attachments: &[Attachment]) -> Option<Vec<String>> {
        None
    }
    /// The lines that ask the agent to give back the message `id`, sent into
    /// the turn and not taken in yet; `None` when it can't.
    fn recall(&mut self, _id: &str) -> Option<Vec<String>> {
        None
    }
    fn decode(&mut self, line: &str) -> Decoded;
}

/// How to start a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartOptions {
    /// The id of an earlier session to continue.
    pub resume: Option<String>,
    /// The model to use, one of the [`ModelOption`] ids.
    pub model: Option<String>,
    /// The agent's models as last found, for one that doesn't look them up at
    /// each session ([`ModelOption::detail`]); empty to have it look.
    pub models: Vec<ModelOption>,
    pub effort: Option<String>,
    /// The MCP servers the session gets: the app's own tools, and the user's
    /// that apply where it runs.
    pub mcp_servers: Vec<mcp::Server>,
    /// The tools the app runs for the agent itself, for one that takes them
    /// over the session: they're in place of `mcp_servers`.
    pub app_tools: Vec<AppTool>,
    /// Whether the servers the agent has itself are left out, those of its
    /// configuration files and its account's connectors: `mcp_servers` are its
    /// only ones.
    pub without_own_mcp: bool,
    /// The program that starts an MCP server with what an agent's
    /// configuration can't say ([`mcp::launcher_args`]): the app itself.
    pub mcp_launcher: Option<PathBuf>,
    /// A folder, the user's alone, for what a session's launch needs in a
    /// file; each file is removed with its session.
    pub runtime_dir: Option<PathBuf>,
    /// A folder of the app's data for the agent's own files, for one that
    /// keeps none of the user's.
    pub data_dir: Option<PathBuf>,
    /// Variables the agent's process gets besides the app's own and its MCP servers': a bot's key,
    /// so its shell can call the app (never a worker's).
    pub env: Vec<(String, mcp::Secret)>,
    /// Tools the session may use without asking, by the agent's names.
    pub allowed_tools: Vec<String>,
    /// Added to the agent's own system prompt: what the app tells every session.
    pub system_prompt: Option<String>,
    /// A bot's own thread, for an agent that compacts its conversation in
    /// place (the app's own). The others get what a bot is told of itself in
    /// `system_prompt`, and the app gives their sessions way to fresh ones.
    pub bot: Option<BotSession>,
    /// Folders outside the working folder the agent may use too, such as the
    /// thread's scratch pad.
    pub extra_dirs: Vec<PathBuf>,
    /// Start a new session in a new git worktree of this name, which the
    /// agent makes (where its adapter [`Adapter::worktrees`]). A resumed
    /// session goes back to its own worktree by itself.
    pub worktree: Option<String>,
    /// With `resume`: continue the conversation only up to the agent's
    /// message `resume_at` (an [`Event::Checkpoint`]), dropping what followed.
    pub resume_at: Option<String>,
    /// With `resume`: the agent's conversation so far, for one whose
    /// conversation the app stores ([`ContextEntry::json`], in order).
    pub context: Vec<String>,
    /// The used-up limit of the plan the session runs on, for one that keeps
    /// from sending it anything until it resets (Agent Hub's own on `ChatGPT`).
    pub used_up: Option<usage::UsedUp>,
    /// How much the agent may do without asking; its own default when unset.
    pub permission_mode: Option<PermissionMode>,
    /// The session reads and doesn't change what it works on, as a ticket's
    /// planner does: it gets no tools that edit files, where the agent's tools
    /// are the app's to choose (Agent Hub's own). Its shell stays.
    pub read_only: bool,
}

/// The access token of a sign-in the app keeps, for a session to use until it
/// expires. The refresh token stays with the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessToken {
    pub access: mcp::Secret,
    /// When it stops working, in Unix milliseconds.
    pub expires: i64,
}

/// How much an agent may do without asking, in words every agent shares;
/// each adapter maps it to its own modes. One for the whole app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Judges by itself what's safe to do without asking, and asks (or
    /// holds back) for what's risky. The modes there were before read as it.
    #[default]
    #[serde(alias = "ask", alias = "accept_edits", alias = "plan")]
    Auto,
    /// Does anything without asking, which spends no tokens on judging.
    FullAccess,
}

impl PermissionMode {
    pub const ALL: [Self; 2] = [Self::Auto, Self::FullAccess];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::FullAccess => "Full access",
        }
    }
}

/// The agent `kind` installed at `path`, as [`detect`] would find it there;
/// `None` unless `path` is a file.
pub fn detect_at(kind: AgentKind, path: &Path) -> Option<DetectedAgent> {
    path.is_file().then(|| DetectedAgent { kind, path: path.to_path_buf(), version: version(path) })
}

/// A conversation with an agent running in `cwd`. Ends the agent's process when dropped.
pub struct Session {
    kind: AgentKind,
    pid: u32,
    /// Its descendants as last looked up, to stop with it.
    started: Vec<supervisor::Process>,
    /// Set when the app ends the session itself, so its exit isn't a failure.
    ending: Arc<AtomicBool>,
    child: Arc<Mutex<Child>>,
    writer: Arc<Mutex<Writer>>,
    events: async_channel::Receiver<Event>,
    /// Set once the agent's process has ended.
    exited: Arc<AtomicBool>,
    /// The file of its commands' process groups, when it records them.
    commands: Option<PathBuf>,
    /// The rules the session answers permission requests by itself with.
    policy: Arc<RwLock<policy::ToolPolicy>>,
    /// The code the agent's process ended with by itself.
    exit_code: Arc<OnceLock<i32>>,
    /// Files written for its launch, removed when it ends.
    files: Mutex<Vec<PathBuf>>,
    /// What its process needs as long as it runs ([`Self::hold`]).
    held: Mutex<Vec<Box<dyn Any + Send>>>,
}

struct Writer {
    /// `None` once closed, which asks the agent to finish.
    stdin: Option<Box<dyn Write + Send>>,
    protocol: Box<dyn Protocol>,
    /// Where the raw traffic goes, when traces are on.
    trace: Option<Trace>,
}

/// A session's raw traffic, line by line, as JSON: what went to the agent
/// (`to`) and what came from it (`from`).
#[derive(Clone)]
struct Trace(Arc<Mutex<std::fs::File>>);

impl Trace {
    fn record(&self, direction: &str, line: &str) {
        let entry = serde_json::json!({ direction: line });
        let _ = writeln!(self.0.lock().unwrap(), "{entry}");
    }
}

/// An agent's input written from a thread of its own, in order. A whole
/// conversation is more than a pipe holds, so writing it directly would keep
/// the app waiting until the agent has started and reads it.
struct Behind(std::sync::mpsc::Sender<Vec<u8>>);

impl Behind {
    fn new(mut stdin: ChildStdin) -> std::io::Result<Self> {
        let (sender, lines) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new().name("agent-stdin".into()).spawn(move || {
            // Ends, closing the input, once the session lets go of it or the agent has ended.
            for line in lines {
                if stdin.write_all(&line).and_then(|()| stdin.flush()).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self(sender))
    }
}

impl Write for Behind {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let ended = |_| std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        self.0.send(bytes.to_vec()).map_err(ended)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Writer {
    fn write(&mut self, lines: &[String]) -> std::io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| std::io::Error::other("The agent's input is closed"))?;
        for line in lines {
            if let Some(trace) = &self.trace {
                trace.record("to", &self.protocol.traced(line));
            }
            writeln!(stdin, "{line}")?;
        }
        stdin.flush()
    }
}

impl Session {
    /// Starts `agent` in `cwd`, spoken to through its adapter's `protocol`.
    pub fn start(
        agent: &DetectedAgent,
        mut protocol: Box<dyn Protocol>,
        cwd: &Path,
        options: &StartOptions,
    ) -> Result<Self> {
        let mut command = background::command(&agent.path);
        for name in protocol.env_remove() {
            command.env_remove(name);
        }
        command
            .args(protocol.args(options))
            .envs(protocol.env(options).iter().map(|(name, value)| (name, value.expose())))
            .envs(options.env.iter().map(|(name, value)| (name, value.expose())))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let commands = protocol
            .records_commands()
            .then(supervisor::commands_file)
            .transpose()
            .context("Couldn't record the agent's commands")?;
        if let Some(commands) = &commands {
            command.env(supervisor::COMMANDS_ENV, commands);
        }
        // A group of its own, so stopping the agent stops what it starts too.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn().with_context(|| format!("Could not start {}", agent.path.display()))?;
        let stdout = child.stdout.take().context("The agent has no output")?;
        let stderr = child.stderr.take().context("The agent has no error output")?;
        let stdin = child.stdin.take().context("The agent has no input")?;

        let handshake = protocol.handshake();
        let trace = supervisor::trace_file(child.id()).map(|file| Trace(Arc::new(Mutex::new(file))));
        let reader_trace = trace.clone();
        // One that ends with its turn is given its whole conversation each time.
        let stdin: Box<dyn Write + Send> = if protocol.ends_with_turn() {
            Box::new(Behind::new(stdin).context("Could not talk to the agent")?)
        } else {
            Box::new(stdin)
        };
        let mut writer = Writer { stdin: Some(stdin), protocol, trace };
        writer.write(&handshake).context("Could not talk to the agent")?;

        let pid = child.id();
        tracing::info!(agent = agent.kind.name(), pid, cwd = %cwd.display(), resume = options.resume.is_some(), "Session started");
        let child = Arc::new(Mutex::new(child));
        let writer = Arc::new(Mutex::new(writer));
        let exited = Arc::new(AtomicBool::new(false));
        let closing = Arc::downgrade(&writer);
        supervisor::follow(
            pid,
            &agent.path,
            Arc::clone(&exited),
            Box::new(move || {
                if let Some(writer) = closing.upgrade() {
                    writer.lock().unwrap().stdin = None;
                }
            }),
        );
        let (sender, events) = async_channel::unbounded();

        // Keep the end of the error output to explain an unexpected exit.
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let tail = Arc::clone(&stderr_tail);
        std::thread::Builder::new()
            .name("agent-stderr".into())
            .spawn(move || {
                let mut buffer = [0; 4096];
                let mut stderr = stderr;
                while let Ok(read @ 1..) = stderr.read(&mut buffer) {
                    let mut tail = tail.lock().unwrap();
                    tail.push_str(&String::from_utf8_lossy(&buffer[..read]));
                    let excess = tail.len().saturating_sub(4000);
                    if excess > 0 {
                        let cut = tail.ceil_char_boundary(excess);
                        tail.drain(..cut);
                    }
                }
            })
            .context("Could not read the agent's error output")?;

        let reader_child = Arc::clone(&child);
        let reader_exited = Arc::clone(&exited);
        let ending = Arc::new(AtomicBool::new(false));
        let reader_ending = Arc::clone(&ending);
        let reader_writer = Arc::clone(&writer);
        let reader_commands = commands.clone();
        let exit_code = Arc::new(OnceLock::new());
        let reader_code = Arc::clone(&exit_code);
        let policy: Arc<RwLock<policy::ToolPolicy>> = Arc::default();
        let reader_policy = Arc::clone(&policy);
        std::thread::Builder::new()
            .name("agent-stdout".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if let Some(trace) = &reader_trace {
                        trace.record("from", &line);
                    }
                    let decoded = reader_writer.lock().unwrap().protocol.decode(&line);
                    if !decoded.replies.is_empty() {
                        let _ = reader_writer.lock().unwrap().write(&decoded.replies);
                    }
                    for event in decoded.events {
                        // What the user always allows is answered here, without asking again.
                        if let Event::PermissionRequest(request) = &event {
                            let mut writer = reader_writer.lock().unwrap();
                            let rules = reader_policy.read().unwrap().clone();
                            // What asks the user is never answered for them.
                            if request.prompt.is_none() && rules.allows(|rule| writer.protocol.allows(rule, request)) {
                                let answer = writer.protocol.answer(request, true);
                                let _ = writer.write(&answer);
                                tracing::debug!(tool = %request.tool, "Allowed by a rule");
                                continue;
                            }
                        }
                        if sender.send_blocking(event).is_err() {
                            return;
                        }
                    }
                }
                let status = reader_child.lock().unwrap().wait();
                if let Some(code) = status.as_ref().ok().and_then(std::process::ExitStatus::code) {
                    let _ = reader_code.set(code);
                }
                reader_exited.store(true, Ordering::Relaxed);
                supervisor::forget(pid);
                // What its commands left running ends with the session, as one killed couldn't end it itself.
                if let Some(commands) = &reader_commands {
                    supervisor::end_commands(commands);
                    supervisor::forget_commands(commands);
                }
                match &status {
                    Ok(status) if status.success() => tracing::info!(pid, "Session ended"),
                    Ok(_) if reader_ending.load(Ordering::Relaxed) => tracing::info!(pid, "Session stopped"),
                    Ok(status) => {
                        tracing::warn!(pid, %status, stderr = %stderr_tail.lock().unwrap().trim(), "Agent exited");
                    }
                    Err(err) => tracing::warn!(pid, %err, "Lost track of the agent"),
                }
                let error = match status {
                    Ok(status) if status.success() => None,
                    Ok(status) => {
                        let tail = stderr_tail.lock().unwrap();
                        let detail = tail.trim();
                        Some(if detail.is_empty() {
                            format!("The agent stopped ({status})")
                        } else {
                            detail.to_owned()
                        })
                    }
                    Err(err) => Some(format!("The agent stopped: {err}")),
                };
                let _ = sender.send_blocking(Event::Exited { error });
            })
            .context("Could not read the agent's output")?;

        let started = Vec::new();
        Ok(Self {
            kind: agent.kind,
            pid,
            started,
            ending,
            child,
            writer,
            events,
            exited,
            commands,
            policy,
            exit_code,
            files: Mutex::default(),
            held: Mutex::default(),
        })
    }

    /// Keeps `what` as long as the session, whose process needs it, such as a lock.
    pub fn hold(&self, what: impl Any + Send) {
        self.held.lock().unwrap().push(Box::new(what));
    }

    /// What the agent's process ended with, once [`Event::Exited`] said it did.
    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code.get().copied()
    }

    /// Has the file `path`, written for the session's launch, removed when the session ends.
    pub fn remove_at_end(&self, path: PathBuf) {
        self.files.lock().unwrap().push(path);
    }

    /// Allows without asking what `policy` allows: the session answers those
    /// permission requests itself instead of sending them as events. Shared,
    /// so the rules added to it later apply too. Until called, every request
    /// is sent on.
    pub fn follow_policy(&self, policy: policy::ToolPolicy) {
        *self.policy.write().unwrap() = policy;
    }

    /// The session's events; each is received once, by whoever asks first.
    pub fn events(&self) -> async_channel::Receiver<Event> {
        self.events.clone()
    }

    pub fn send(&self, text: &str, attachments: &[Attachment]) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.user_message(text, attachments);
        writer.write(&lines).context("Could not send the message to the agent")
    }

    /// How the agent takes a message sent while a turn runs.
    pub fn steering(&self) -> delivery::Steering {
        self.writer.lock().unwrap().protocol.steering()
    }

    /// Whether the session is over when its turn is ([`Protocol::ends_with_turn`]).
    pub fn ends_with_turn(&self) -> bool {
        self.writer.lock().unwrap().protocol.ends_with_turn()
    }

    /// Sends `text` into the running turn as the message `id`; the agent
    /// answers with [`Event::Steered`]. False when it can't take it now.
    pub fn steer(&self, id: &str, text: &str, attachments: &[Attachment]) -> Result<bool> {
        let mut writer = self.writer.lock().unwrap();
        let Some(lines) = writer.protocol.steer(id, text, attachments) else { return Ok(false) };
        writer.write(&lines).context("Could not send the message to the agent")?;
        Ok(true)
    }

    /// Asks the agent to give back the message `id` it hasn't taken in yet;
    /// it answers with [`Event::Steered`]. False when it can't.
    pub fn recall(&self, id: &str) -> Result<bool> {
        let mut writer = self.writer.lock().unwrap();
        let Some(lines) = writer.protocol.recall(id) else { return Ok(false) };
        writer.write(&lines).context("Could not ask the agent for the message back")?;
        Ok(true)
    }

    pub fn answer(&self, request: &PermissionRequest, allow: bool) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.answer(request, allow);
        writer.write(&lines).context("Could not answer the agent")
    }

    /// Answers a request that asks the user something.
    pub fn answer_prompt(&self, request: &PermissionRequest, answer: &PromptAnswer) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.answer_prompt(request, answer);
        writer.write(&lines).context("Could not answer the agent")
    }

    /// Answers the agent's call `id` of one of the app's tools ([`Event::AppToolCall`]).
    pub fn answer_app_tool(&self, id: &str, content: &[ToolContent], is_error: bool) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.answer_app_tool(id, content, is_error);
        writer.write(&lines).context("Could not answer the agent")
    }

    /// Answers [`Event::TokenNeeded`].
    pub fn give_token(&self, token: Result<&AccessToken, &str>) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.give_token(token);
        writer.write(&lines).context("Could not give the agent a token")
    }

    /// Answers [`Event::Handoff`].
    pub fn answer_handoff(&self, prompt: &str, summary: Option<&str>) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.answer_handoff(prompt, summary);
        writer.write(&lines).context("Could not answer the agent's handoff")
    }

    /// Passes on how far the call `id` of one of the app's tools has got.
    pub fn app_tool_progress(&self, id: &str, text: &str) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.app_tool_progress(id, text);
        writer.write(&lines).context("Could not tell the agent")
    }

    /// Switches to the model `id`, one of the [`Event::Models`].
    pub fn set_model(&self, id: &str) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.set_model(id);
        writer.write(&lines).context("Could not switch the model")
    }

    pub fn set_effort(&self, effort: &str) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.set_effort(effort);
        writer.write(&lines).context("Could not change the effort")
    }

    /// Switches the session to `mode`; false when the agent can't while it
    /// runs, so the mode waits for the next session.
    pub fn set_permission_mode(&self, mode: PermissionMode) -> Result<bool> {
        let mut writer = self.writer.lock().unwrap();
        let Some(lines) = writer.protocol.set_permission_mode(mode) else { return Ok(false) };
        writer.write(&lines).context("Could not change the permission mode")?;
        Ok(true)
    }

    /// Stops the turn the agent is working on; it ends with [`Event::TurnFinished`].
    pub fn interrupt(&self) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.interrupt();
        writer.write(&lines).context("Could not stop the agent")
    }

    /// Ends the session as the supervisor ends every session when the app
    /// quits: closes the agent's input, which asks it to finish, waits up to
    /// `grace` for it, then stops its process group. Blocks; nothing of it
    /// runs afterwards.
    pub fn shutdown(mut self, grace: std::time::Duration) {
        // Looked up while the agent runs, and so are its descendants' parents.
        if !self.exited.load(Ordering::Relaxed) {
            self.started = supervisor::started_by(self.pid);
        }
        self.ending.store(true, Ordering::Relaxed);
        self.writer.lock().unwrap().stdin = None;
        let deadline = std::time::Instant::now() + grace;
        while std::time::Instant::now() < deadline && !self.exited.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // Dropping it stops what's left of the process group, and of what it started.
    }

    /// Asks how full the context window is; the answer comes as [`Event::ContextUsage`].
    pub fn request_context_usage(&self) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let lines = writer.protocol.request_context_usage();
        writer.write(&lines).context("Could not ask the agent about its context")
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.ending.store(true, Ordering::Relaxed);
        if !self.exited.load(Ordering::Relaxed) {
            self.started.extend(supervisor::started_by(self.pid));
        }
        supervisor::kill_group(self.pid);
        if let Ok(mut child) = self.child.try_lock() {
            let _ = child.kill();
        }
        supervisor::end(&self.started);
        supervisor::forget(self.pid);
        if let Some(commands) = &self.commands {
            supervisor::end_commands(commands);
            supervisor::forget_commands(commands);
        }
        for file in self.files.get_mut().map_or_default(std::mem::take) {
            let _ = std::fs::remove_file(file);
        }
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("kind", &self.kind).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_permission_modes_from_before_read_as_auto() {
        for old in ["\"ask\"", "\"accept_edits\"", "\"plan\"", "\"auto\""] {
            assert_eq!(serde_json::from_str::<PermissionMode>(old).unwrap(), PermissionMode::Auto, "{old}");
        }
        assert_eq!(serde_json::from_str::<PermissionMode>("\"full_access\"").unwrap(), PermissionMode::FullAccess);
        assert_eq!(PermissionMode::default(), PermissionMode::Auto);
    }

    use super::*;

    #[test]
    fn an_answer_reads_as_its_picks_then_its_own_words() {
        assert_eq!(Answer::picked(["Linux", "macOS"]).text(), "Linux, macOS");
        assert_eq!(Answer::typed(" Plan 9 ").text(), "Plan 9");
        let both = Answer { picked: vec!["Linux".into()], typed: "BSD".into() };
        assert_eq!(both.text(), "Linux, BSD");
        assert!(Answer { picked: vec![" ".into()], typed: " ".into() }.is_empty());
        assert!(!both.is_empty());
    }

    #[test]
    fn reads_versions() {
        assert_eq!(parse_version("2.1.332 (Claude Code)"), Some((2, 1, 332)));
        assert_eq!(parse_version("codex-cli 0.172.0"), Some((0, 172, 0)));
        assert_eq!(parse_version("v1.2"), None);
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("no version"), None);
    }

    #[cfg(unix)]
    #[test]
    fn finds_executables_on_path_then_in_extra_locations() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (on_path, extra, empty) = (dir.path().join("bin"), dir.path().join("extra"), dir.path().join("empty"));
        for d in [&on_path, &extra, &empty] {
            std::fs::create_dir(d).unwrap();
        }
        let make = |path: &Path, mode: u32| {
            std::fs::write(path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        make(&extra.join("claude"), 0o755);
        make(&empty.join("claude"), 0o644);

        let path_var = std::env::join_paths([&empty, &on_path]).unwrap();
        assert_eq!(find_program("claude", Some(&path_var), std::slice::from_ref(&extra)), Some(extra.join("claude")));

        make(&on_path.join("claude"), 0o755);
        assert_eq!(find_program("claude", Some(&path_var), std::slice::from_ref(&extra)), Some(on_path.join("claude")));
        assert_eq!(find_program("codex", Some(&path_var), &[extra]), None);
    }

    /// A protocol for an agent that asks `ask <id> <command>` and takes
    /// `allow <id>`: the shell script it holds.
    #[cfg(unix)]
    struct Asking(PathBuf);

    #[cfg(unix)]
    impl Protocol for Asking {
        fn args(&self, _: &StartOptions) -> Vec<OsString> {
            vec![self.0.clone().into_os_string()]
        }
        fn handshake(&mut self) -> Vec<String> {
            Vec::new()
        }
        fn user_message(&mut self, text: &str, _: &[Attachment]) -> Vec<String> {
            vec![text.to_owned()]
        }
        fn answer(&mut self, request: &PermissionRequest, allow: bool) -> Vec<String> {
            vec![format!("{} {}", if allow { "allow" } else { "deny" }, request.id)]
        }
        fn allows(&self, rule: &policy::AllowRule, request: &PermissionRequest) -> bool {
            rule.tool == request.tool && rule.content.as_deref() == Some(request.input.as_str())
        }
        fn set_model(&mut self, _: &str) -> Vec<String> {
            Vec::new()
        }
        fn set_effort(&mut self, _: &str) -> Vec<String> {
            Vec::new()
        }
        fn request_context_usage(&mut self) -> Vec<String> {
            Vec::new()
        }
        fn interrupt(&mut self) -> Vec<String> {
            Vec::new()
        }
        fn decode(&mut self, line: &str) -> Decoded {
            let mut words = line.split(' ');
            let (Some("ask"), Some(id), Some(command)) = (words.next(), words.next(), words.next()) else {
                return Decoded::default();
            };
            let request = PermissionRequest {
                id: id.into(),
                tool_call_id: None,
                tool: "Bash".into(),
                kind: ToolKind::Run,
                summary: command.into(),
                input: command.into(),
                always: None,
                prompt: None,
            };
            Decoded { events: vec![Event::PermissionRequest(request)], replies: Vec::new() }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_session_answers_what_its_policy_allows_itself() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("agent.sh");
        // Waits for a message, asks twice, and writes down the first answer it gets.
        std::fs::write(&script, "#!/bin/sh\nread go\necho 'ask r1 ok'\necho 'ask r2 nope'\nread answer\necho \"$answer\" > answered\nsleep 5\n").unwrap();
        // Run by the shell, not executed itself: executing a file just written
        // fails while another test's child still holds it open.
        let agent = DetectedAgent { kind: AgentKind::Claude, path: PathBuf::from("/bin/sh"), version: None };
        let session = Session::start(&agent, Box::new(Asking(script)), dir.path(), &StartOptions::default()).unwrap();
        let policy = policy::ToolPolicy::default();
        session.follow_policy(policy.clone());
        policy.add(policy::AllowRule { tool: "Bash".into(), content: Some("ok".into()) });
        session.send("go", &[]).unwrap();
        // Only what the policy doesn't allow reaches the app.
        let asked = session.events().recv_blocking().unwrap();
        assert!(matches!(asked, Event::PermissionRequest(request) if request.id == "r2"));
        let answered = dir.path().join("answered");
        for _ in 0..50 {
            if std::fs::read_to_string(&answered).is_ok_and(|text| !text.is_empty()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(std::fs::read_to_string(&answered).unwrap().trim(), "allow r1");
    }
}
