//! Agent Hub's own agent: a helper process that comes with the app
//! (`helper/`, on the pi SDK) and runs one turn. The app starts it with the
//! conversation, sends it the prompt, and may send more into the turn;
//! `settled` is its last message, and ends the turn and the session alike.
//! Its conversation is the app's to keep: each entry it adds is passed on, and
//! all of them come back with the next turn. It writes no session file and never reads the user's own pi files.
//!
//! The app runs the tools it's given besides its own (Agent Hub's), over the
//! same pipe. It always has full access: it asks for no permission, only the
//! user's answers to its questions ([`ASK`]).

use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context as _;
use serde_json::{Value, json};

pub mod account;
pub mod config;
pub mod wire;

use account::Account;
use ar_agents::config::RepoConfig;
use ar_agents::delivery::Steering;
use ar_agents::title::TitleRequest;
use ar_agents::usage::{
    Credits, LimitReset, LimitResets, ResetRequest, UsageUpdate, UsageWindow, clock_time, limit_text, window_label,
};
use ar_agents::{
    AccessToken, Adapter, AgentKind, AppToolCall, Attachment, BACKGROUND_COMMAND, Capabilities, Choice, Compaction,
    ContextEntry, ContextUsage, Decoded, DetectedAgent, Event, FileEdit, ModelOption, PassingError, PermissionMode,
    PermissionRequest, Prompt, PromptAnswer, Protocol, Provider, Question, RUN_COMMAND, Readiness, Session,
    StartOptions, ToolCall, ToolContent, ToolKind, WorkUsage, parse_version,
};
use wire::FromHelper;

/// Variables of the user's the helper goes without. The first two would send
/// the user's Claude sign-in, or its traffic, somewhere else (the helper
/// refuses to run with them); the rest change how its runtime starts.
pub const WITHOUT_ENV: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "BUN_BE_BUN",
    "BUN_OPTIONS",
    "BUN_INSPECT",
    "NODE_OPTIONS",
    // Would lift the guard against usage credits, or run another `claude` than the settings'.
    "PI_CLAUDE_CODE_ALLOW_USAGE_CREDITS",
    "PI_CLAUDE_CODE_COMMAND",
];

/// The Claude models' provider, as the helper names them.
const CLAUDE: &str = "claude-code";

/// The Claude Code that turns on Claude were last tested with. They depend on
/// its flags and output, and it updates by itself, so an error names it.
pub const TESTED_CLAUDE: &str = "2.1.332";

/// What pi-claude-code says when Claude Code no longer does what it expects.
const BROKEN_CLAUDE: [&str; 6] = [
    "exited before",
    "stream-json",
    "Incomplete Claude Code",
    "history replay",
    "incremental stream",
    "complete token usage",
];

/// What's said of a Claude Code whose output Hub can't follow: its version, and
/// the older ones on this computer to go back to.
fn broken_claude(claude: Option<&Path>) -> String {
    let installed = claude.and_then(|claude| Some((version_file(&claude.canonicalize().ok()?)?, claude)));
    let said = match &installed {
        Some(((_, version), _)) => format!("Claude Code {version} is installed"),
        None => "Claude Code may have changed".to_owned(),
    };
    let older = installed.map_or_else(Vec::new, |((version, _), claude)| older_versions(claude, version));
    let way = if older.is_empty() {
        "A ChatGPT model from the model menu can go on with the thread meanwhile.".to_owned()
    } else {
        format!(
            "To go back, set Settings > Models > Claude > Command to an older one on this computer, then send \
             your message again: {}",
            older.join(", ")
        )
    };
    format!("{said}, and Hub was last tested with {TESTED_CLAUDE}. {way}")
}

/// The version `file` is named after, as Claude Code's installer names each
/// one it keeps.
fn version_file(file: &Path) -> Option<((u32, u32, u32), String)> {
    let name = file.file_name()?.to_str()?;
    let version = name.starts_with(|c: char| c.is_ascii_digit()).then(|| parse_version(name)).flatten()?;
    Some((version, name.to_owned()))
}

/// The programs kept beside the one `claude` leads to that are older than
/// `version`, newest first.
fn older_versions(claude: &Path, version: (u32, u32, u32)) -> Vec<String> {
    let folder = claude.canonicalize().ok().and_then(|real| Some(real.parent()?.to_path_buf()));
    let kept = folder.and_then(|folder| std::fs::read_dir(folder).ok()).into_iter().flatten().flatten();
    let mut older: Vec<_> = kept
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter_map(|path| Some((version_file(&path)?.0, path.display().to_string())))
        .filter(|(kept, _)| *kept < version)
        .collect();
    older.sort_unstable_by(|a, b| b.cmp(a));
    older.into_iter().map(|(_, path)| path).collect()
}

/// The numbers of a model's version in its `id`, such as 6 and 3 of
/// `openai-codex/gpt-6.3-astra`. A date in it is none of them.
pub fn model_version(id: &str) -> Vec<u32> {
    id.split(|c: char| !c.is_ascii_digit()).filter_map(|part| part.parse().ok()).filter(|part| *part < 1000).collect()
}

/// The version of pi's session format its entries are in
/// (`CURRENT_SESSION_VERSION`). When a pi update changes it, the entries
/// stored in the one before need a data migration (`src/migrations/`), tested
/// with the recorded ones, or their threads start over from the chat.
pub const ENTRY_FORMAT: u32 = 3;

/// The tool it asks the user questions with, which the app shows as a card.
const ASK: &str = "ask_user";

/// The app's tool that writes to the user's inbox, which only some sessions have.
const INBOX: &str = "mcp__agent-hub__inbox_send";

/// [`ASK`], as the helper declares it to the model; `away` when there's [`INBOX`] for a user who has left.
fn ask_tool(away: bool) -> Value {
    let away = if away { " If the user has likely left, see inbox_send." } else { "" };
    let description = format!(
        "Asks the user one or more questions, each with options to pick from, and waits for the \
            answers. The user can always answer in their own words too, so don't add an option for that. Use it for a \
            decision that's theirs and that you can't settle from the request, the code or sensible defaults, and \
            to have an approach approved before you build it when they asked for that.{away}"
    );
    json!({
        "name": ASK,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 4,
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {"type": "string", "description": "The whole question; it stands on its own."},
                            "header": {"type": "string", "description": "A word or two naming it, such as Library."},
                            "options": {
                                "type": "array",
                                "minItems": 2,
                                "maxItems": 4,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": {"type": "string", "description": "A few words."},
                                        "description": {"type": "string", "description": "What picking it means."},
                                    },
                                    "required": ["label"],
                                },
                            },
                            "multiple": {"type": "boolean", "description": "Whether several can be picked."},
                        },
                        "required": ["question", "options"],
                    },
                },
            },
            "required": ["questions"],
        },
    })
}

/// The questions of a call of [`ASK`].
fn questions(args: &Value) -> Option<Vec<Question>> {
    let questions: Vec<wire::Asked> = serde_json::from_value(args["questions"].clone()).ok()?;
    let read = |asked: wire::Asked| Question {
        question: asked.question,
        header: asked.header,
        multiple: asked.multiple,
        options: asked
            .options
            .into_iter()
            .map(|option| Choice { label: option.label, description: option.description })
            .collect(),
    };
    (!questions.is_empty()).then(|| questions.into_iter().map(read).collect())
}

/// The line that answers the call `id`.
fn tool_result(id: &str, content: &[ToolContent], is_error: bool) -> String {
    let content: Vec<Value> = content
        .iter()
        .map(|part| match part {
            ToolContent::Text(text) => json!({"type": "text", "text": text}),
            ToolContent::Image { media_type, data } => {
                json!({"type": "image", "mediaType": media_type, "data": data})
            }
        })
        .collect();
    json!({"type": "tool_result", "id": id, "content": content, "isError": is_error}).to_string()
}

/// A result that's only `text`.
fn said(text: &str) -> [ToolContent; 1] {
    [ToolContent::Text(text.to_owned())]
}

/// Who the agent is, ahead of what the app tells every session.
fn system_prompt(context: Option<&str>) -> String {
    let who = format!(
        "You are {name}, a coding agent inside Agent Hub, a desktop app where the user chats with you and reviews \
         your work. You work in the folder you're started in, with your tools: read files before you change them, \
         keep to what's asked, and say briefly what you did. Your turn is all that runs you: run what you need the \
         result of in the foreground. For what ends but should outlive it (a long build), call bash with \
         `background: true`, and you're told when it ends. Start what runs until stopped (a dev server) with \
         process_start.",
        name = AgentKind::Hub.name()
    );
    context.map_or(who.clone(), |context| format!("{who}\n\n{context}"))
}

/// Agent Hub's own agent, as the app drives it.
#[derive(Debug)]
pub struct PiAdapter {
    account: &'static dyn Account,
    /// The `claude` command of the settings, if there's one.
    claude: fn() -> Option<PathBuf>,
}

impl PiAdapter {
    pub const fn new(account: &'static dyn Account, claude: fn() -> Option<PathBuf>) -> Self {
        Self { account, claude }
    }

    /// Asks `ChatGPT` with the sign-in's token, and once more with a new one
    /// when `ask` says the first was refused (`None`).
    fn signed_in<T>(
        &self,
        agent: &DetectedAgent,
        ask: impl Fn(&str) -> anyhow::Result<Option<T>>,
    ) -> anyhow::Result<T> {
        let fresh = |refused| self.account.fresh(&agent.path, refused).map_err(anyhow::Error::msg);
        let token = fresh(None)?;
        if let Some(answer) = ask(token.access.expose())? {
            return Ok(answer);
        }
        let token = fresh(Some(token.expires))?;
        ask(token.access.expose())?.context("ChatGPT refused the sign-in")
    }
}

/// What `provider`'s plan says of its limits, as the app keeps usage.
fn usage_update(provider: Provider, limits: wire::Limits, now: i64) -> UsageUpdate {
    let windows: Vec<UsageWindow> = limits
        .windows
        .into_iter()
        .map(|window| UsageWindow {
            label: {
                let length = window.label.or_else(|| window.minutes.map(window_label));
                match (window.name, length) {
                    (Some(name), Some(length)) => format!("{name} {length}"),
                    (name, length) => name.or(length).unwrap_or_else(|| window.id.clone()),
                }
            },
            id: window.id,
            used_percent: window.used_percent,
            resets_at: window.resets_at,
        })
        .collect();
    let reason = (limits.limited == Some(true)).then(|| {
        let full = windows.iter().filter(|window| window.is_plans() && window.used_at(now) >= 100.0);
        let full = full.max_by_key(|window| window.resets_at);
        let label = full.map_or("usage", |window| window.label.as_str());
        let until = limits.until.or_else(|| full.and_then(|window| window.resets_at));
        limit_text(provider, label, until, |at| clock_time(at, now))
    });
    UsageUpdate {
        plan: limits.plan,
        windows,
        complete: limits.complete,
        limited: limits.limited,
        limited_until: limits.until,
        reason,
        credits: limits.credits.map(|credits| Credits {
            enabled: credits.has || credits.unlimited,
            unlimited: credits.unlimited,
            balance: credits.balance,
            ..Credits::default()
        }),
        limit_resets: limits.resets.map(limit_resets),
    }
}

fn limit_resets(resets: wire::Resets) -> LimitResets {
    LimitResets {
        available_count: resets.available,
        account_id: resets.account,
        // Only counted, the plan picks which one goes.
        apply_next: resets.credits.is_none(),
        resets: resets
            .credits
            .into_iter()
            .flatten()
            .map(|credit| LimitReset {
                id: Some(credit.id),
                // They're titled, such as "Full reset (Weekly + 5 hr)".
                windows: credit.title.or_else(|| credit.known.then(|| "ChatGPT limits".into())).into_iter().collect(),
                expires_at: credit.expires_at,
                count: 1,
                can_apply: credit.known,
            })
            .collect(),
    }
}

fn now() -> i64 {
    i64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_secs()).unwrap_or(i64::MAX)
}

impl Adapter for PiAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Hub
    }

    /// The app makes them for it (`ar_repo::worktree::create`).
    fn worktrees(&self) -> bool {
        true
    }

    fn protocol(&self) -> Box<dyn Protocol> {
        Box::new(Pi::default())
    }

    /// Ready once there's a model for it to run on. It comes with the app,
    /// so its version is always the right one; its models come with the
    /// sign-in.
    fn check(&self, agent: &DetectedAgent) -> Readiness {
        match models(&agent.path, self.account.signed_in(), (self.claude)().as_deref()) {
            Ok(models) if models.is_empty() => Readiness::SignedOut { command: self.account.sign_in_command() },
            Ok(_) => Readiness::Ready,
            Err(err) => Readiness::Unknown(format!("{err:#}")),
        }
    }

    /// It's only ever used from the app, which knows its repos.
    fn used_folders(&self, _home: &Path) -> Vec<(PathBuf, u64)> {
        Vec::new()
    }

    fn repo_config(&self, repo: &Path, home: &Path) -> RepoConfig {
        config::repo_config(repo, home)
    }

    fn hint(&self, error: &str) -> Option<String> {
        let claude_unsigned = self.needs_sign_in(error) == Some(Provider::Claude);
        let claude = if claude_unsigned {
            "Sign in to Claude, then send your message again."
        } else if error.contains("charged to Claude usage credits") {
            "Turn usage credits off at claude.ai/settings/usage to keep this from happening. A ChatGPT model from the \
             model menu can go on with the thread now."
        } else if error.contains("did not accept this request on your Claude plan limits") {
            "Send your message again. If Claude refuses it again, a ChatGPT model from the model menu can go on with \
             the thread."
        } else if BROKEN_CLAUDE.iter().any(|broken| error.contains(broken)) && !error.contains("plan limit") {
            return Some(broken_claude((self.claude)().as_deref()));
        } else {
            return (self.needs_sign_in(error) == Some(Provider::ChatGpt))
                .then(|| "Sign in to ChatGPT, then send your message again.".to_owned());
        };
        Some(claude.to_owned())
    }

    fn needs_sign_in(&self, error: &str) -> Option<Provider> {
        // With no sign-in at all there's no model to run on; GPT is its default.
        if ["signed in to ChatGPT", "ChatGPT sign-in", "no model to run on"].iter().any(|said| error.contains(said)) {
            return Some(Provider::ChatGpt);
        }
        // What Claude Code says of its own sign-in, passed on by the helper.
        let error = error.to_lowercase();
        ["please run /login", "not logged in"].iter().any(|said| error.contains(said)).then_some(Provider::Claude)
    }

    fn usage(&self, agent: &DetectedAgent) -> anyhow::Result<Option<UsageUpdate>> {
        if !self.account.signed_in() {
            return Ok(Some(UsageUpdate { complete: true, ..UsageUpdate::default() }));
        }
        let limits = self.signed_in(agent, |access| account::usage(&agent.path, access))?;
        Ok(Some(usage_update(Provider::ChatGpt, limits, now())))
    }

    /// Redeems it with `ChatGPT`, whose resets are the only ones it reads.
    fn apply_limit_reset(&self, agent: &DetectedAgent, request: &ResetRequest) -> anyhow::Result<()> {
        // A refused token redeemed nothing, so it's asked again with the next.
        let redeemed = self.signed_in(agent, |access| account::reset(&agent.path, access, request)).map_err(|err| {
            tracing::warn!("Couldn't redeem a limit reset: {err:#}");
            anyhow::anyhow!("ChatGPT couldn't confirm the reset. Check your usage before trying again.")
        })?;
        match redeemed {
            wire::Redeemed::Reset | wire::Redeemed::AlreadyRedeemed => Ok(()),
            wire::Redeemed::NothingToReset => anyhow::bail!("No ChatGPT usage window is eligible for a reset."),
            wire::Redeemed::NoCredit => anyhow::bail!("This limit reset is no longer available."),
            wire::Redeemed::OtherAccount => {
                anyhow::bail!("Another ChatGPT account is signed in now. Refresh usage and try again.")
            }
        }
    }

    fn name_chat(&self, agent: &DetectedAgent, request: &TitleRequest) -> anyhow::Result<Option<String>> {
        let prompt = request.prompt();
        let named = if self.account.signed_in() {
            let token = self.account.fresh(&agent.path, None).map_err(anyhow::Error::msg)?;
            account::title(&agent.path, &token, &prompt)?
        } else if let Some(claude) = (self.claude)() {
            account::title_on_claude(&agent.path, &claude, &prompt)?
        } else {
            return Ok(None);
        };
        Ok(ar_agents::title::clean(&named))
    }

    fn context_format(&self) -> Option<u32> {
        Some(ENTRY_FORMAT)
    }

    fn edits(&self, name: &str, input: &str) -> Vec<FileEdit> {
        let Ok(input) = serde_json::from_str::<Value>(input) else { return Vec::new() };
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let Some(path) = input["path"].as_str().map(PathBuf::from) else { return Vec::new() };
        match name {
            "write" => vec![FileEdit { path, old: String::new(), new: text(&input["content"]) }],
            "edit" => input["edits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|edit| FileEdit { path: path.clone(), old: text(&edit["oldText"]), new: text(&edit["newText"]) })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn launch(&self, agent: &DetectedAgent, cwd: &Path, options: &StartOptions) -> anyhow::Result<Session> {
        let mut pi = Pi::new(options.clone(), cwd.to_path_buf());
        pi.token = self.account.current();
        pi.claude = (self.claude)();
        pi.home = std::env::home_dir();
        Session::start(agent, Box::new(pi), cwd, options)
    }
}

/// The models the helper at `program` can run on now, with the `ChatGPT` plan's
/// when `signed_in`, and Claude's when `claude` is signed in to a plan.
fn models(program: &Path, signed_in: bool, claude: Option<&Path>) -> anyhow::Result<Vec<wire::Model>> {
    let mut command = Command::new(program);
    for name in WITHOUT_ENV {
        command.env_remove(name);
    }
    if let Some(claude) = claude {
        command.env("PI_CLAUDE_CODE_COMMAND", claude);
    }
    let output = command
        .arg("--models")
        .args(signed_in.then_some(account::PROVIDER))
        .args(claude.map(|_| CLAUDE))
        .stdin(Stdio::null())
        .output()
        .context("Couldn't start the helper")?;
    if !output.status.success() {
        anyhow::bail!("The helper couldn't list its models: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    serde_json::from_slice(&output.stdout).context("Couldn't read the helper's models")
}

fn option(model: wire::Model) -> ModelOption {
    let wire::Model { id, name, efforts, detail } = model;
    ModelOption { model: Some(id.clone()), id, name, efforts, detail }
}

/// The protocol of one session, which is one turn.
#[derive(Debug, Default)]
pub struct Pi {
    options: StartOptions,
    folder: PathBuf,
    /// The turn is over: nothing goes to the helper any more.
    settled: bool,
    /// The model it runs on, once it has said.
    model: Option<String>,
    /// The sign-in's token it opens with.
    token: Option<AccessToken>,
    /// The `claude` command for turns on Claude.
    claude: Option<PathBuf>,
    /// The user's home folder, whose skills it offers with the repo's; none
    /// says nothing of skills.
    home: Option<PathBuf>,
    /// The tokens it was given, which no trace keeps.
    secrets: Vec<ar_agents::mcp::Secret>,
}

/// A token as `open` and `token` carry it.
fn token_json(token: &AccessToken) -> Value {
    json!({"provider": account::PROVIDER, "access": token.access.expose(), "expires": token.expires})
}

impl Pi {
    pub fn new(options: StartOptions, folder: PathBuf) -> Self {
        Self { options, folder, ..Self::default() }
    }
}

/// A message's text and images, as `prompt` and `steer` take them. Files are
/// named in the text, for the agent to read.
fn content(text: &str, attachments: &[Attachment]) -> (String, Vec<Value>) {
    use base64::Engine as _;
    let mut text = text.to_owned();
    let mut images = Vec::new();
    let mut files = Vec::new();
    for attachment in attachments {
        match attachment {
            Attachment::Image(image) => images.push(json!({
                "mediaType": image.media_type,
                "data": base64::engine::general_purpose::STANDARD.encode(&image.data),
            })),
            Attachment::Path(path) => files.push(path.display().to_string()),
        }
    }
    if !files.is_empty() {
        text.push_str("\n\nAttached files:\n");
        text.push_str(&files.join("\n"));
    }
    (text, images)
}

/// The `open` message with the conversation's entries, each as it was stored.
fn with_entries(open: &Value, entries: &[String]) -> String {
    let mut line = open.to_string();
    line.pop();
    line.push_str(",\"entries\":[");
    line.push_str(&entries.join(","));
    line.push_str("]}");
    line
}

/// The entry in `line`, if that's what it holds, to store; it's also where
/// the conversation can later be taken back to.
fn entry(line: &str) -> Option<Vec<Event>> {
    let kind = serde_json::from_str::<wire::Kind>(line).ok()?;
    if kind.kind != "entry" {
        return None;
    }
    let read = || -> serde_json::Result<ContextEntry> {
        let wire::Entry { format, entry } = serde_json::from_str(line)?;
        let head: wire::EntryHead = serde_json::from_str(entry.get())?;
        Ok(ContextEntry {
            id: head.id,
            parent: head.parent_id,
            format,
            prompt: head.message.is_some_and(|message| message.role == "user"),
            keeps: head.first_kept_entry_id,
            json: entry.get().to_owned(),
        })
    };
    Some(match read() {
        Ok(entry) => vec![Event::Checkpoint { id: entry.id.clone() }, Event::ContextEntry(entry)],
        Err(err) => {
            // The next turn finds it missing, and starts over from the chat.
            tracing::error!(%err, "Couldn't read an entry of the conversation");
            Vec::new()
        }
    })
}

impl Protocol for Pi {
    fn args(&self, _options: &StartOptions) -> Vec<OsString> {
        Vec::new()
    }

    fn env_remove(&self) -> &'static [&'static str] {
        WITHOUT_ENV
    }

    fn ends_with_turn(&self) -> bool {
        true
    }

    fn records_commands(&self) -> bool {
        true
    }

    fn handshake(&mut self) -> Vec<String> {
        // A bot's prompt says itself when to write there.
        let away = self.options.bot.is_none() && self.options.app_tools.iter().any(|tool| tool.name == INBOX);
        let tools: Vec<Value> = std::iter::once(ask_tool(away))
            .chain(self.options.app_tools.iter().map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "inputSchema": tool.input_schema,
                    "searched": tool.searched,
                })
            }))
            .collect();
        let mut open = json!({
            "type": "open",
            "cwd": self.folder.display().to_string(),
            "agentDir": self.options.data_dir.clone().unwrap_or_else(std::env::temp_dir).display().to_string(),
            "systemPrompt": system_prompt(self.options.system_prompt.as_deref()),
            "tools": tools,
        });
        if self.options.read_only {
            open["readOnly"] = json!(true);
        }
        if let Some(bot) = &self.options.bot {
            let handoff = json!({"request": bot.handoff_request, "threshold": bot.handoff_at, "due": bot.handoff_due});
            open["bot"] = json!({"prompt": bot.prompt, "handoff": handoff});
        }
        let named =
            [("sessionId", &self.options.resume), ("model", &self.options.model), ("effort", &self.options.effort)];
        for (key, value) in named {
            if let Some(value) = value {
                open[key] = json!(value);
            }
        }
        if let Some(claude) = &self.claude {
            let kept: Vec<Value> = self
                .options
                .models
                .iter()
                .filter_map(|model| serde_json::from_str(model.detail.as_deref()?).ok())
                .collect();
            // With none kept at all, it's asked: the app's own probe, or a turn before the first one.
            let discover = self.options.models.is_empty();
            open["claude"] = json!({"command": claude.display().to_string(), "models": kept, "discover": discover});
        }
        if let Some(used) = &self.options.used_up {
            let windows: Vec<Value> = used
                .window
                .iter()
                .map(|(id, label)| json!({"id": id, "label": label, "usedPercent": 100, "resetsAt": used.until}))
                .collect();
            open["usedUp"] = json!({"windows": windows, "limited": true, "until": used.until});
        }
        if let Some(token) = &self.token {
            open["token"] = token_json(token);
            self.secrets.push(token.access.clone());
        }
        vec![with_entries(&open, &self.options.context)]
    }

    fn user_message(&mut self, text: &str, attachments: &[Attachment]) -> Vec<String> {
        let (text, images) = content(text, attachments);
        vec![json!({"type": "prompt", "text": text, "images": images}).to_string()]
    }

    /// It asks for no permission: what's declined is its questions, or allowed
    /// without an answer to them.
    fn answer(&mut self, request: &PermissionRequest, _allow: bool) -> Vec<String> {
        self.answer_app_tool(&request.id, &said("The user skipped the questions without answering."), true)
    }

    fn answer_prompt(&mut self, request: &PermissionRequest, answer: &PromptAnswer) -> Vec<String> {
        let PromptAnswer::Answers(answers) = answer;
        let Some(Prompt::Questions { questions }) = &request.prompt else { return self.answer(request, false) };
        let mut text = String::from("The user answered:");
        for (at, question) in questions.iter().enumerate() {
            let answer = answers.get(at).filter(|answer| !answer.is_empty());
            let answer = answer.map_or_else(|| "(no answer)".to_owned(), ar_agents::Answer::text);
            let _ = write!(text, "\n- {} {answer}", question.question);
        }
        self.answer_app_tool(&request.id, &said(&text), false)
    }

    fn answer_app_tool(&mut self, id: &str, content: &[ToolContent], is_error: bool) -> Vec<String> {
        if self.settled { Vec::new() } else { vec![tool_result(id, content, is_error)] }
    }

    fn app_tool_progress(&mut self, id: &str, text: &str) -> Vec<String> {
        if self.settled {
            return Vec::new();
        }
        vec![json!({"type": "tool_progress", "id": id, "text": text}).to_string()]
    }

    fn answer_handoff(&mut self, prompt: &str, summary: Option<&str>) -> Vec<String> {
        if self.settled {
            return Vec::new();
        }
        let mut done = json!({"type": "handoff_done", "prompt": prompt});
        if let Some(summary) = summary {
            done["summary"] = json!(summary);
        }
        vec![done.to_string()]
    }

    fn give_token(&mut self, token: Result<&AccessToken, &str>) -> Vec<String> {
        if self.settled {
            return Vec::new();
        }
        vec![match token {
            Ok(token) => {
                self.secrets.push(token.access.clone());
                json!({"type": "token", "token": token_json(token)}).to_string()
            }
            Err(error) => json!({"type": "token_failed", "provider": account::PROVIDER, "error": error}).to_string(),
        }]
    }

    fn traced<'a>(&self, line: &'a str) -> Cow<'a, str> {
        let mut line = Cow::Borrowed(line);
        for secret in self.secrets.iter().map(ar_agents::mcp::Secret::expose).filter(|secret| !secret.is_empty()) {
            if line.contains(secret) {
                line = Cow::Owned(line.replace(secret, "…"));
            }
        }
        line
    }

    // The model and effort are picked with each turn's session.
    fn set_model(&mut self, _id: &str) -> Vec<String> {
        Vec::new()
    }

    fn set_effort(&mut self, _effort: &str) -> Vec<String> {
        Vec::new()
    }

    /// The mode doesn't apply: it always has full access.
    fn set_permission_mode(&mut self, _mode: PermissionMode) -> Option<Vec<String>> {
        Some(Vec::new())
    }

    /// It says so by itself, before its turn ends.
    fn request_context_usage(&mut self) -> Vec<String> {
        Vec::new()
    }

    fn interrupt(&mut self) -> Vec<String> {
        vec![json!({"type": "abort"}).to_string()]
    }

    fn steering(&self) -> Steering {
        Steering::NextPoint
    }

    fn steer(&mut self, id: &str, text: &str, attachments: &[Attachment]) -> Option<Vec<String>> {
        if self.settled {
            return None;
        }
        let (text, images) = content(text, attachments);
        Some(vec![json!({"type": "steer", "id": id, "text": text, "images": images}).to_string()])
    }

    fn recall(&mut self, id: &str) -> Option<Vec<String>> {
        (!self.settled).then(|| vec![json!({"type": "recall", "id": id}).to_string()])
    }

    fn decode(&mut self, line: &str) -> Decoded {
        let mut decoded = Decoded::default();
        if let Some(events) = entry(line) {
            decoded.events = events;
            return decoded;
        }
        let message = match serde_json::from_str::<FromHelper>(line) {
            Ok(message) => message,
            Err(err) => {
                tracing::debug!(%err, "The helper wrote a line the adapter can't read");
                return decoded;
            }
        };
        let events = &mut decoded.events;
        match message {
            FromHelper::Ready { session_id, model, effort, models } => {
                self.model.clone_from(&model);
                if let Some(home) = &self.home {
                    let commands = config::skills(&self.folder, home);
                    events.push(Event::Capabilities(Capabilities { commands, subagents: Vec::new() }));
                }
                events.extend([
                    Event::Started { id: session_id, model: model.clone(), folder: None },
                    Event::Models(models.into_iter().map(option).collect()),
                    Event::Settings { model, effort },
                ]);
            }
            FromHelper::TextStart => events.push(Event::TextStarted),
            FromHelper::Text { delta } => events.push(Event::TextDelta(delta)),
            FromHelper::Dropped => events.push(Event::Dropped),
            FromHelper::ThinkingStart => events.push(Event::ThinkingStarted),
            FromHelper::Thinking { delta } => events.push(Event::ThinkingDelta(delta)),
            FromHelper::ToolStart { id, name, args } => events.push(Event::ToolCall(tool_call(id, name, &args))),
            FromHelper::ToolEnd { id, output, is_error } => events.push(Event::ToolResult { id, output, is_error }),
            FromHelper::ToolCall { id, name, args } if name == ASK => match questions(&args) {
                Some(questions) => {
                    let call = tool_call(id.clone(), name, &args);
                    events.push(Event::PermissionRequest(PermissionRequest {
                        tool_call_id: Some(id.clone()),
                        id,
                        tool: call.name,
                        kind: call.kind,
                        summary: call.summary,
                        input: call.input,
                        always: None,
                        prompt: Some(Prompt::Questions { questions }),
                    }));
                }
                None => decoded.replies.push(tool_result(&id, &said("There's no question to ask in that"), true)),
            },
            FromHelper::ToolCall { id, name, args } => {
                if [BACKGROUND_COMMAND, RUN_COMMAND].contains(&name.as_str())
                    || self.options.app_tools.iter().any(|tool| tool.name == name)
                {
                    events.push(Event::AppToolCall(AppToolCall { id, name, input: args }));
                } else {
                    decoded.replies.push(tool_result(&id, &said(&format!("Agent Hub has no tool {name}")), true));
                }
            }
            FromHelper::ToolCancel { id } => events.push(Event::AppToolCancelled { id }),
            FromHelper::Steered { id, taken } => events.push(Event::Steered { id, taken }),
            FromHelper::Usage { tokens, cost_usd, context } => {
                events.push(Event::WorkUsage(WorkUsage { tokens: Some(tokens), cost_usd_nanos: nanos(cost_usd) }));
                if let Some(wire::Context { used, max }) = context {
                    events.push(Event::ContextUsage(ContextUsage { used, max, categories: Vec::new() }));
                }
            }
            FromHelper::Compacted { tokens_before, tokens_after } => {
                events.push(Event::Compacted(Compaction { manual: false, tokens_before, tokens_after }));
            }
            FromHelper::Handoff { text } => events.push(Event::Handoff { text }),
            FromHelper::Settled { error, passing } => {
                self.settled = true;
                let why = passing.and_then(|passing| match passing {
                    wire::Passing::Unreachable => Some(PassingError::Unreachable),
                    wire::Passing::Busy => Some(PassingError::Busy),
                    wire::Passing::Unknown => None,
                });
                let error = match (error, why) {
                    (Some(detail), Some(why)) => {
                        events.push(Event::PassingError { why, detail });
                        Some(said_of(why, self.model.as_deref()))
                    }
                    (error, _) => error,
                };
                events.push(Event::TurnFinished { error });
            }
            FromHelper::TokenNeeded { provider, refused } => {
                if provider == account::PROVIDER {
                    events.push(Event::TokenNeeded { refused });
                } else {
                    let error = json!({"type": "token_failed", "provider": provider, "error": "No such sign-in"});
                    decoded.replies.push(error.to_string());
                }
            }
            FromHelper::Limits { limits, provider, charged } => {
                let provider = if provider.as_deref() == Some(CLAUDE) { Provider::Claude } else { Provider::ChatGpt };
                events.push(Event::Usage(usage_update(provider, limits, now())));
                if let Some(wire::Charged { until }) = charged {
                    events.push(Event::CreditsCharged { until });
                }
            }
            FromHelper::Unknown => {}
        }
        decoded
    }
}

/// An error that passes, in plain words: whose it is goes by the turn's `model`.
fn said_of(why: PassingError, model: Option<&str>) -> String {
    let who = match model.and_then(|model| model.split('/').next()) {
        Some(CLAUDE) => "Anthropic",
        Some(account::PROVIDER) => "OpenAI",
        _ => "the model's provider",
    };
    match why {
        PassingError::Unreachable => format!("Couldn't reach {who}. Check the connection."),
        PassingError::SignIn | PassingError::Busy => {
            format!("The turn failed on an error at {who}. It usually passes in a moment.")
        }
    }
}

/// Dollars in billionths; none for a turn that cost nothing, as on a plan.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn nanos(cost_usd: f64) -> Option<u64> {
    (cost_usd > 0.0).then(|| (cost_usd * 1_000_000_000.0).round() as u64)
}

/// A call of one of the agent's tools, as the thread shows it.
fn tool_call(id: String, name: String, args: &Value) -> ToolCall {
    let arg = |key: &str| args[key].as_str().unwrap_or_default();
    // The app's tools are named, and shown, as an MCP server's.
    if let Some((server, tool)) = name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
        let (label, server) = (tool.to_owned(), Some(server.to_owned()));
        let kind = ToolKind::Other;
        return ToolCall { id, label, server, kind, summary: String::new(), input: args.to_string(), name };
    }
    let (label, kind, summary) = match name.as_str() {
        "read" => ("Read", ToolKind::Read, arg("path")),
        "ls" => ("List", ToolKind::Read, arg("path")),
        "write" => ("Write", ToolKind::Edit, arg("path")),
        "edit" => ("Edit", ToolKind::Edit, arg("path")),
        "grep" => ("Grep", ToolKind::Search, arg("pattern")),
        "find" => ("Find", ToolKind::Search, arg("pattern")),
        "bash" => ("Bash", ToolKind::Run, arg("command")),
        "tool_search" => ("Find tools", ToolKind::Search, arg("query")),
        // As the other agents name theirs.
        "read_page" => ("WebFetch", ToolKind::Read, arg("url")),
        "search_web" => ("WebSearch", ToolKind::Search, arg("query")),
        ASK => ("Ask", ToolKind::Other, args["questions"][0]["question"].as_str().unwrap_or_default()),
        _ => (name.as_str(), ToolKind::Other, ""),
    };
    let summary = summary.lines().next().unwrap_or_default().trim().to_owned();
    ToolCall { id, label: label.to_owned(), server: None, kind, summary, input: args.to_string(), name }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_agents::usage::UsedUp;
    use ar_agents::{AppTool, Image};

    /// A sign-in that's there or not, for the adapter.
    #[derive(Debug)]
    struct Signed(bool);

    impl Account for Signed {
        fn signed_in(&self) -> bool {
            self.0
        }

        fn current(&self) -> Option<AccessToken> {
            self.0.then(|| AccessToken { access: ar_agents::mcp::Secret::new("secret-access"), expires: 7 })
        }

        fn fresh(&self, _program: &Path, _refused: Option<i64>) -> Result<AccessToken, String> {
            self.current().ok_or_else(|| "signed out".to_owned())
        }

        fn sign_in_command(&self) -> String {
            "agent-hub sign-in chatgpt".to_owned()
        }
    }

    static SIGNED_IN: Signed = Signed(true);
    static SIGNED_OUT: Signed = Signed(false);

    #[test]
    fn the_web_tools_show_as_the_other_agents_do() {
        let shown = |name: &str, args: Value| {
            let call = tool_call("t".into(), name.into(), &args);
            (call.label, call.kind, call.summary)
        };
        let url = "https://example.com/a";
        assert_eq!(shown("read_page", json!({"url": url})), ("WebFetch".into(), ToolKind::Read, url.into()));
        assert_eq!(
            shown("search_web", json!({"query": "rust"})),
            ("WebSearch".into(), ToolKind::Search, "rust".into())
        );
    }

    #[test]
    fn a_turn_opens_with_the_access_token_which_no_trace_keeps() {
        let mut pi = Pi { token: SIGNED_IN.current(), ..Pi::default() };
        let open = pi.handshake().remove(0);
        assert_eq!(
            sent(std::slice::from_ref(&open))["token"],
            json!({"provider": "openai-codex", "access": "secret-access", "expires": 7})
        );
        assert!(!pi.traced(&open).contains("secret-access"));
        // A new one, when the turn asks for it, is left out too.
        let decoded = pi.decode(r#"{"type":"token_needed","provider":"openai-codex","refused":7}"#);
        assert_eq!(decoded.events, [Event::TokenNeeded { refused: Some(7) }]);
        let next = AccessToken { access: ar_agents::mcp::Secret::new("next-access"), expires: 9 };
        let line = pi.give_token(Ok(&next)).remove(0);
        assert_eq!(sent(std::slice::from_ref(&line))["token"]["access"], "next-access");
        assert!(!pi.traced(&line).contains("next-access"));
        let failed = sent(&pi.give_token(Err("The ChatGPT sign-in ran out")));
        assert_eq!(
            (&failed["type"], &failed["error"]),
            (&json!("token_failed"), &json!("The ChatGPT sign-in ran out"))
        );
        let other = pi.decode(r#"{"type":"token_needed","provider":"other"}"#);
        assert_eq!((other.events, sent(&other.replies)["type"].clone()), (Vec::new(), json!("token_failed")));
        pi.decode(r#"{"type":"settled"}"#);
        assert_eq!(pi.give_token(Ok(&next)), Vec::<String>::new());
    }

    #[test]
    fn the_plans_limits_become_usage_and_a_refusal_says_until_when() {
        let mut pi = Pi::default();
        let limits = json!({"type": "limits", "limits": {"plan": "plus", "windows": [
            {"id": "primary", "usedPercent": 100, "minutes": 300, "resetsAt": 4_102_444_800_i64},
            {"id": "secondary", "usedPercent": 10, "minutes": 10080}],
            "credits": {"has": false, "unlimited": false, "balance": 0}, "limited": true, "until": 4_102_444_800_i64}});
        let events = pi.decode(&limits.to_string()).events;
        let [Event::Usage(update)] = &events[..] else { panic!("{events:?}") };
        assert!(update.is_limited() && !update.complete);
        assert_eq!(update.limited_until, Some(4_102_444_800));
        assert!(update.reason.as_deref().unwrap().starts_with("ChatGPT hit its 5-hour limit (resets "));
        let labels: Vec<&str> = update.windows.iter().map(|window| window.label.as_str()).collect();
        assert_eq!((update.plan.as_deref(), labels), (Some("plus"), vec!["5-hour", "Weekly"]));
        assert!(!update.credits.as_ref().unwrap().enabled);
    }

    #[test]
    fn a_plans_banked_resets_and_other_limits_come_with_its_usage() {
        let limits = json!({"plan": "pro", "complete": true, "limited": true, "until": 500, "windows": [
            {"id": "primary", "usedPercent": 100, "minutes": 300, "resetsAt": 500},
            {"id": "astra.primary", "name": "GPT-Astra", "usedPercent": 100, "minutes": 10080, "resetsAt": 900}],
            "resets": {"available": 3, "account": "digest", "credits": [
                {"id": "one", "title": "Full reset (Weekly + 5 hr)", "expiresAt": 800, "known": true},
                {"id": "two", "known": false}]}});
        let update = usage_update(Provider::ChatGpt, serde_json::from_value(limits).unwrap(), 100);
        assert_eq!(update.windows[1].label, "GPT-Astra Weekly");
        assert!(update.reason.unwrap().starts_with("ChatGPT hit its 5-hour limit"));
        let resets = update.limit_resets.unwrap();
        assert_eq!((resets.remaining(100), resets.account_id.as_deref()), (3, Some("digest")));
        assert!(resets.can_apply(Some("one"), 100) && !resets.can_apply(Some("two"), 100));
        assert!(!resets.can_apply(None, 100), "listed, the user picks one");
        let counted = json!({"windows": [], "resets": {"available": 1, "account": "digest"}});
        let update = usage_update(Provider::ChatGpt, serde_json::from_value(counted).unwrap(), 100);
        assert!(update.limit_resets.unwrap().can_apply(None, 100));
    }

    #[test]
    fn a_turn_opens_with_the_used_up_limit_that_holds_it() {
        let used = UsedUp { window: Some(("primary".into(), "5-hour".into())), until: Some(4_102_444_800) };
        let mut pi = Pi::new(StartOptions { used_up: Some(used), ..StartOptions::default() }, "/w".into());
        let window = json!({"id": "primary", "label": "5-hour", "usedPercent": 100, "resetsAt": 4_102_444_800_i64});
        assert_eq!(
            sent(&pi.handshake())["usedUp"],
            json!({"windows": [window], "limited": true, "until": 4_102_444_800_i64})
        );
        assert!(sent(&Pi::default().handshake()).get("usedUp").is_none());
    }

    #[test]
    fn a_claude_turn_opens_with_the_settings_command_and_the_kept_models() {
        let row = r#"{"value":"sonnet","resolvedModel":"claude-sonnet-5-5"}"#;
        let model = |id: &str, detail: Option<&str>| ModelOption {
            id: id.into(),
            model: None,
            name: id.into(),
            efforts: Vec::new(),
            detail: detail.map(str::to_owned),
        };
        let options = StartOptions {
            models: vec![model("openai-codex/gpt", None), model("claude-code/claude-sonnet-5-5", Some(row))],
            ..StartOptions::default()
        };
        let mut pi = Pi { claude: Some("/bin/claude".into()), ..Pi::new(options, "/w".into()) };
        let claude = sent(&pi.handshake())["claude"].clone();
        let kept: Value = serde_json::from_str(row).unwrap();
        assert_eq!(claude, json!({"command": "/bin/claude", "models": [kept], "discover": false}));
        // With nothing kept, it's asked for; without Claude Code, there's nothing to ask.
        let mut pi = Pi { claude: Some("/bin/claude".into()), ..Pi::default() };
        assert_eq!(sent(&pi.handshake())["claude"]["discover"], true);
        assert!(sent(&Pi::default().handshake()).get("claude").is_none());
    }

    #[test]
    fn claudes_limits_are_claude_codes_and_a_charge_is_told() {
        let mut pi = Pi::default();
        let limits = json!({"type": "limits", "provider": "claude-code", "limits": {"limited": true,
            "until": 4_102_444_800_i64, "windows": [
                {"id": "five_hour", "label": "5-hour", "usedPercent": 100, "resetsAt": 4_102_444_800_i64}]}});
        let events = pi.decode(&limits.to_string()).events;
        let [Event::Usage(update)] = &events[..] else { panic!("{events:?}") };
        assert!(update.reason.as_deref().unwrap().starts_with("Claude hit its 5-hour limit (resets "));
        assert_eq!(update.windows[0].label, "5-hour");
        let charged = json!({"type": "limits", "provider": "claude-code", "limits": {"windows": [], "limited": false},
            "charged": {"until": 4_102_444_800_i64}});
        let events = pi.decode(&charged.to_string()).events;
        assert_eq!(events[1], Event::CreditsCharged { until: Some(4_102_444_800) });
    }

    #[test]
    fn a_claude_error_says_how_to_go_on() {
        let adapter = PiAdapter::new(&SIGNED_OUT, || None);
        for error in [
            "Claude Code billing: a request was charged to Claude usage credits instead of your plan limits.",
            "Claude Code billing: Anthropic did not accept this request on your Claude plan limits and wants to",
        ] {
            let hint = adapter.hint(error).unwrap();
            assert!(hint.contains("ChatGPT model") && !hint.contains("Continue with"), "{hint}");
        }
        let broken = adapter.hint("Claude Code exited before completing its response (exit 1)").unwrap();
        assert!(broken.contains(TESTED_CLAUDE) && broken.contains("ChatGPT model"), "{broken}");
        assert_eq!(adapter.hint("Claude Code plan limit (quota exceeded): Incomplete Claude Code upstream"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_broken_claude_names_its_version_and_the_older_ones_there_are() {
        let dir = tempfile::tempdir().unwrap();
        let versions = dir.path().join("versions");
        std::fs::create_dir(&versions).unwrap();
        for version in ["2.1.99", "2.1.357", "2.1.358", "2.1.360", "notes.txt"] {
            std::fs::write(versions.join(version), "").unwrap();
        }
        let claude = dir.path().join("claude");
        std::os::unix::fs::symlink(versions.join("2.1.358"), &claude).unwrap();
        let hint = broken_claude(Some(&claude));
        let versions = versions.canonicalize().unwrap();
        assert!(hint.starts_with("Claude Code 2.1.358 is installed"), "{hint}");
        let older = format!("again: {0}/2.1.357, {0}/2.1.99", versions.display());
        assert!(hint.contains("Settings > Models > Claude > Command") && hint.ends_with(&older), "{hint}");
        // Nothing older to go back to, or installed another way.
        for file in ["2.1.99", "notes.txt"] {
            let hint = broken_claude(Some(&versions.join(file)));
            assert!(!hint.contains("Settings") && hint.contains(TESTED_CLAUDE), "{hint}");
        }
    }

    #[test]
    fn a_session_says_which_skills_there_are() {
        let dir = tempfile::tempdir().unwrap();
        let skill = dir.path().join("repo/.claude/skills/tidy");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\ndescription: Tidies\n---\n").unwrap();
        let mut pi =
            Pi { home: Some(dir.path().join("home")), ..Pi::new(StartOptions::default(), dir.path().join("repo")) };
        let events = pi.decode(r#"{"type":"ready","sessionId":"s","models":[]}"#).events;
        let Event::Capabilities(offered) = &events[0] else { panic!("{events:?}") };
        assert_eq!((offered.commands[0].name.as_str(), offered.commands[0].skill), ("tidy", true));
    }

    #[test]
    fn signed_out_it_reads_no_usage_names_no_chat_and_says_how_to_sign_in() {
        let adapter = PiAdapter::new(&SIGNED_OUT, || None);
        let agent = DetectedAgent { kind: AgentKind::Hub, path: "/nowhere".into(), version: None };
        let usage = adapter.usage(&agent).unwrap().unwrap();
        assert!(usage.complete && usage.windows.is_empty());
        let request = TitleRequest { user: "a".into(), reply: "b".into() };
        assert_eq!(adapter.name_chat(&agent, &request).unwrap(), None);
        let hint = adapter.hint("Hub isn't signed in to ChatGPT").unwrap();
        assert_eq!(hint, "Sign in to ChatGPT, then send your message again.");
        for said in ["Hub has no model to run on yet", "The ChatGPT sign-in ran out"] {
            assert_eq!(adapter.needs_sign_in(said), Some(Provider::ChatGpt), "{said}");
        }
        assert_eq!(adapter.needs_sign_in("Not logged in · Please run /login"), Some(Provider::Claude));
        assert_eq!(adapter.needs_sign_in("The model is overloaded"), None);
        assert_eq!(adapter.hint("The fake model failed"), None);
    }

    fn sent(lines: &[String]) -> Value {
        assert_eq!(lines.len(), 1);
        serde_json::from_str(&lines[0]).unwrap()
    }

    #[test]
    fn it_opens_with_what_the_turn_runs_with() {
        let options = StartOptions {
            resume: Some("s-1".into()),
            model: Some("fake/echo".into()),
            effort: Some("high".into()),
            system_prompt: Some("The workspace is demo.".into()),
            bot: Some(ar_agents::BotSession {
                prompt: "You are Keeper.".into(),
                handoff_request: "Hand over.".into(),
                handoff_at: 150_000,
                handoff_due: true,
            }),
            data_dir: Some("/data/pi".into()),
            ..StartOptions::default()
        };
        let mut pi = Pi::new(options, "/w/demo".into());
        let open = sent(&pi.handshake());
        assert_eq!(open["type"], "open");
        assert_eq!((&open["cwd"], &open["agentDir"]), (&json!("/w/demo"), &json!("/data/pi")));
        assert_eq!(
            (&open["sessionId"], &open["model"], &open["effort"]),
            (&json!("s-1"), &json!("fake/echo"), &json!("high"))
        );
        let prompt = open["systemPrompt"].as_str().unwrap();
        assert!(prompt.starts_with("You are Hub, ") && prompt.ends_with("\n\nThe workspace is demo."));
        let handoff = json!({"request": "Hand over.", "threshold": 150_000, "due": true});
        assert_eq!(open["bot"], json!({"prompt": "You are Keeper.", "handoff": handoff}));
        // A new conversation names no session, and leaves the model to the helper.
        let open = sent(&Pi::default().handshake());
        assert!(open.get("sessionId").is_none() && open.get("model").is_none() && open.get("effort").is_none());
        assert!(open.get("bot").is_none() && open.get("readOnly").is_none());
        let open = sent(&Pi::new(StartOptions { read_only: true, ..StartOptions::default() }, "/w".into()).handshake());
        assert_eq!(open["readOnly"], true);
    }

    #[test]
    fn a_message_goes_with_its_images_and_names_its_files() {
        let image = Attachment::Image(Image { media_type: "image/png", data: vec![1, 2, 3] });
        let sent = sent(&Pi::default().user_message("look", &[image, Attachment::Path("/w/a.txt".into())]));
        let images = json!([{"mediaType": "image/png", "data": "AQID"}]);
        assert_eq!(sent, json!({"type": "prompt", "text": "look\n\nAttached files:\n/w/a.txt", "images": images}));
    }

    #[test]
    fn nothing_goes_into_a_turn_that_is_over() {
        let mut pi = Pi::default();
        assert_eq!(sent(&pi.steer("m1", "wait", &[]).unwrap())["id"], "m1");
        assert_eq!(sent(&pi.recall("m1").unwrap()), json!({"type": "recall", "id": "m1"}));
        pi.decode(r#"{"type":"settled"}"#);
        assert_eq!((pi.steer("m2", "late", &[]), pi.recall("m1")), (None, None));
        assert!(pi.ends_with_turn());
    }

    #[test]
    fn what_it_doesnt_know_is_ignored_and_a_tool_the_app_lacks_is_refused() {
        let mut pi = Pi::default();
        assert_eq!(pi.decode(r#"{"type":"something_new","x":1}"#), Decoded::default());
        assert_eq!(pi.decode("not json"), Decoded::default());
        assert_eq!(pi.decode(r#"{"type":"dropped"}"#).events, [Event::Dropped]);
        let decoded = pi.decode(r#"{"type":"tool_call","id":"t1","name":"set_plan","args":{}}"#);
        assert_eq!(decoded.events, []);
        let reply = sent(&decoded.replies);
        assert_eq!(
            (&reply["type"], &reply["id"], &reply["isError"]),
            (&json!("tool_result"), &json!("t1"), &json!(true))
        );
    }

    #[test]
    fn its_question_tool_points_to_the_inbox_when_it_can_write_there() {
        let tool =
            AppTool { name: INBOX.into(), description: "Asks.".into(), input_schema: json!({}), searched: false };
        let mut pi = Pi::new(StartOptions { app_tools: vec![tool], ..StartOptions::default() }, "/w".into());
        let open = sent(&pi.handshake());
        assert!(open["tools"][0]["description"].as_str().unwrap().ends_with("see inbox_send."));
    }

    #[test]
    fn the_app_runs_its_tools_and_the_answer_goes_back() {
        let name = "mcp__agent-hub__task_get";
        let schema = json!({"type": "object", "properties": {"id": {"type": "string"}}});
        let tool =
            AppTool { name: name.into(), description: "Reads.".into(), input_schema: schema.clone(), searched: true };
        let mut pi = Pi::new(StartOptions { app_tools: vec![tool], ..StartOptions::default() }, "/w".into());
        let open = sent(&pi.handshake());
        assert_eq!(open["tools"][0]["name"], ASK);
        assert!(!open["tools"][0]["description"].as_str().unwrap().contains("inbox_send"));
        let declared = json!({"name": name, "description": "Reads.", "inputSchema": schema, "searched": true});
        assert_eq!(open["tools"][1], declared);
        // It's shown as a server's tool, and run by the app.
        let shown = pi.decode(&format!(r#"{{"type":"tool_start","id":"t1","name":"{name}","args":{{"id":"AH-1"}}}}"#));
        assert!(matches!(&shown.events[..], [Event::ToolCall(call)]
            if call.label == "task_get" && call.server.as_deref() == Some("agent-hub") && call.name == name));
        let decoded = pi.decode(&format!(r#"{{"type":"tool_call","id":"t1","name":"{name}","args":{{"id":"AH-1"}}}}"#));
        let call = AppToolCall { id: "t1".into(), name: name.into(), input: json!({"id": "AH-1"}) };
        assert_eq!((decoded.events, decoded.replies), (vec![Event::AppToolCall(call)], Vec::new()));
        let content = json!([{"type": "text", "text": "Fix it"}]);
        assert_eq!(
            sent(&pi.answer_app_tool("t1", &said("Fix it"), false)),
            json!({"type": "tool_result", "id": "t1", "content": content, "isError": false})
        );
        let image = [ToolContent::Image { media_type: "image/png".into(), data: "AQID".into() }];
        let answered = sent(&pi.answer_app_tool("t1", &image, false));
        assert_eq!(answered["content"], json!([{"type": "image", "mediaType": "image/png", "data": "AQID"}]));
        assert_eq!(
            sent(&pi.app_tool_progress("t1", "Half way")),
            json!({"type": "tool_progress", "id": "t1", "text": "Half way"})
        );
        let cancelled = pi.decode(r#"{"type":"tool_cancel","id":"t2"}"#);
        assert_eq!(cancelled.events, [Event::AppToolCancelled { id: "t2".into() }]);
        // An answer that comes after the turn goes nowhere.
        pi.decode(r#"{"type":"settled"}"#);
        assert_eq!(pi.answer_app_tool("t2", &said("late"), false), Vec::<String>::new());
        assert_eq!(pi.app_tool_progress("t2", "late"), Vec::<String>::new());
    }

    #[test]
    fn its_questions_wait_for_the_users_answers() {
        let mut pi = Pi::default();
        let args = json!({"questions": [
            {"question": "Which color?", "header": "Color", "options": [{"label": "Red", "description": "Warm"}, {"label": "Blue"}]},
            {"question": "Which platforms?", "options": [{"label": "Linux"}, {"label": "macOS"}], "multiple": true},
            {"question": "Which port?", "options": [{"label": "1"}, {"label": "2"}]},
        ]});
        let call = json!({"type": "tool_call", "id": "q1", "name": ASK, "args": args}).to_string();
        let mut events = pi.decode(&call).events;
        let Some(Event::PermissionRequest(request)) = events.pop() else { panic!("nothing is asked") };
        assert_eq!((request.tool_call_id.as_deref(), request.summary.as_str()), (Some("q1"), "Which color?"));
        let Some(Prompt::Questions { questions }) = &request.prompt else { panic!("{request:?}") };
        assert_eq!((questions.len(), questions[0].header.as_str(), questions[1].multiple), (3, "Color", true));
        assert_eq!(questions[0].options[0], Choice { label: "Red".into(), description: "Warm".into() });
        let both = ar_agents::Answer { picked: vec!["Linux".into()], typed: "BSD".into() };
        let answers = vec![ar_agents::Answer::picked(["Red"]), both, ar_agents::Answer::default()];
        let answer = sent(&pi.answer_prompt(&request, &PromptAnswer::Answers(answers)));
        assert_eq!(
            answer["content"][0]["text"],
            "The user answered:\n- Which color? Red\n- Which platforms? Linux, BSD\n- Which port? (no answer)"
        );
        assert_eq!((&answer["id"], &answer["isError"]), (&json!("q1"), &json!(false)));
        let skipped = sent(&pi.answer(&request, false));
        assert_eq!((&skipped["id"], &skipped["isError"]), (&json!("q1"), &json!(true)));
        // What isn't a question is answered at once.
        let decoded = pi.decode(&json!({"type": "tool_call", "id": "q2", "name": ASK, "args": {}}).to_string());
        assert!(decoded.events.is_empty() && decoded.replies.len() == 1);
    }

    #[test]
    fn its_entries_are_passed_on_and_given_back_to_the_letter() {
        // Keys in the order the model gave them, a number as it was written, and half an emoji.
        let body = r#"{"type":"message","id":"b","parentId":"a","message":{"role":"assistant","content":[{"type":"toolCall","arguments":{"path":"x","content":1.0,"a":"\ud83d"}}]}}"#;
        let mut pi = Pi::default();
        let decoded = pi.decode(&format!(r#"{{"type":"entry","format":3,"entry":{body}}}"#));
        let entry = ContextEntry {
            id: "b".into(),
            parent: Some("a".into()),
            format: 3,
            prompt: false,
            keeps: None,
            json: body.into(),
        };
        assert_eq!(decoded.events, [Event::Checkpoint { id: "b".into() }, Event::ContextEntry(entry)]);
        let options = StartOptions { context: vec![r#"{"id":"a"}"#.into(), body.into()], ..StartOptions::default() };
        let open = Pi::new(options, "/w".into()).handshake().remove(0);
        assert!(open.ends_with(&format!(r#","entries":[{{"id":"a"}},{body}]}}"#)), "{open}");
        // A message it was sent, and one the app can't tell from a gap.
        let prompt = r#"{"type":"entry","format":3,"entry":{"id":"a","parentId":null,"message":{"role":"user"}}}"#;
        assert!(
            matches!(&pi.decode(prompt).events[1], Event::ContextEntry(entry) if entry.prompt && entry.parent.is_none())
        );
        let summary = r#"{"type":"compaction","id":"c","parentId":"b","firstKeptEntryId":"a"}"#;
        let decoded = pi.decode(&format!(r#"{{"type":"entry","format":3,"entry":{summary}}}"#));
        assert!(matches!(&decoded.events[1], Event::ContextEntry(entry) if entry.keeps.as_deref() == Some("a")));
        assert_eq!(pi.decode(r#"{"type":"entry","format":3,"entry":{}}"#), Decoded::default());
        assert_eq!(sent(&Pi::default().handshake())["entries"], json!([]));
    }

    #[test]
    fn a_handoff_is_told_and_answered() {
        let mut pi = Pi::default();
        let decoded = pi.decode(r#"{"type":"handoff","text":"Watch t3."}"#);
        assert_eq!(decoded.events, [Event::Handoff { text: Some("Watch t3.".into()) }]);
        assert_eq!(pi.decode(r#"{"type":"handoff"}"#).events, [Event::Handoff { text: None }]);
        let done = sent(&pi.answer_handoff("You are Keeper.", Some("Watch t3.")));
        assert_eq!(done, json!({"type": "handoff_done", "prompt": "You are Keeper.", "summary": "Watch t3."}));
        assert!(sent(&pi.answer_handoff("You are Keeper.", None)).get("summary").is_none());
    }

    #[test]
    fn a_charge_and_a_summary_are_passed_on() {
        let mut pi = Pi::default();
        let decoded = pi.decode(r#"{"type":"usage","tokens":10,"costUsd":0.0025}"#);
        let usage = WorkUsage { tokens: Some(10), cost_usd_nanos: Some(2_500_000) };
        assert_eq!(decoded.events, [Event::WorkUsage(usage)]);
        let decoded = pi.decode(r#"{"type":"compacted","tokensBefore":900,"tokensAfter":100}"#);
        let compaction = Compaction { manual: false, tokens_before: Some(900), tokens_after: Some(100) };
        assert_eq!(decoded.events, [Event::Compacted(compaction)]);
    }

    #[test]
    fn the_files_it_changes_are_read_from_its_calls() {
        let edits = PiAdapter::new(&SIGNED_OUT, || None)
            .edits("edit", r#"{"path":"a.txt","edits":[{"oldText":"a","newText":"b"},{"oldText":"c","newText":"d"}]}"#);
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[1], FileEdit { path: "a.txt".into(), old: "c".into(), new: "d".into() });
        let written = PiAdapter::new(&SIGNED_OUT, || None).edits("write", r#"{"path":"b.txt","content":"all"}"#);
        assert_eq!(written, [FileEdit { path: "b.txt".into(), old: String::new(), new: "all".into() }]);
        assert_eq!(PiAdapter::new(&SIGNED_OUT, || None).edits("bash", r#"{"command":"ls"}"#), []);
    }

    #[cfg(unix)]
    #[test]
    fn it_is_ready_once_it_has_a_model() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("agent-hub-pi");
        std::fs::write(&program, "#!/bin/sh\necho '[{\"id\":\"fake/echo\",\"name\":\"Echo\",\"efforts\":[]}]'\n")
            .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut agent = DetectedAgent { kind: AgentKind::Hub, path: program.clone(), version: None };
        assert_eq!(PiAdapter::new(&SIGNED_OUT, || None).check(&agent), Readiness::Ready);
        std::fs::write(&program, "#!/bin/sh\necho '[]'\n").unwrap();
        let signed_out = Readiness::SignedOut { command: "agent-hub sign-in chatgpt".into() };
        assert_eq!(PiAdapter::new(&SIGNED_OUT, || None).check(&agent), signed_out);
        agent.path = dir.path().join("gone");
        assert!(matches!(PiAdapter::new(&SIGNED_OUT, || None).check(&agent), Readiness::Unknown(_)));
    }
}
