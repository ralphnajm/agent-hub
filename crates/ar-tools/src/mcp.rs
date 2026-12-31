//! The tools the app gives each agent session, as a Model Context Protocol
//! server run with `agent-hub --mcp-tools`: what the thread's workspace is,
//! what changed in it, a file's diff, showing a file to the user, the plan,
//! the tasks (see [`crate::tasks`]), which only the app can answer, and the
//! agents' plan usage (see [`crate::usage`]), from the app's local copy.
//!
//! The agent starts the server and talks to it over stdio, one JSON-RPC
//! message per line. The server asks the running app which folder the thread
//! works in now and to show files (see [`crate::ipc`]); without the app
//! it uses the folder it started in.

use std::fmt::Write as _;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::documents;
use crate::ipc::{self, Request, Response};
use crate::keys::Key;
use crate::names;
use crate::projects;
use crate::tasks::{self as task_tools, ToolRole};
use crate::usage;
use crate::{ask_user, bot_create, bot_delete, cards, integrations, repo_checks, settings};
use ar_agents::mcp::{Server as SessionServer, Transport};
use ar_agents::{AppTool, PlanStep, StepStatus};
use ar_repo::files::{self, WorkspaceInfo};

/// The name the agent knows the server by; its tools are `mcp__agent-hub__<tool>`.
pub const SERVER_NAME: &str = "agent-hub";
/// The tools of every role, all read-only apart from showing a file to the user and the progress steps.
pub const TOOLS: [&str; 7] =
    ["workspace_info", "changed_files", "file_diff", "reveal_file", "set_steps", cards::TOOL, usage::TOOL];

/// Every tool a session of `role` gets, by name: the workspace's and the tasks'.
pub fn tool_names(role: ToolRole) -> Vec<&'static str> {
    TOOLS
        .iter()
        .chain(role.tools())
        .chain(documents::NAMES)
        .chain(projects::NAMES)
        .chain([&bot_create::TOOL, &bot_delete::TOOL])
        .chain(settings::NAMES)
        .chain(integrations::NAMES)
        .chain(repo_checks::NAMES)
        .copied()
        .collect()
}

/// How the app shows a call of one of its own tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Described {
    /// Shown elsewhere already (the plan has a card of its own).
    Hidden,
    /// A pull request opened or updated, shown as its card.
    Review,
    /// Tickets and pull requests the agent shows, as their cards.
    Cards,
    /// A few words, and the file it's about, if any (`path` or `path:line`).
    Shown { title: &'static str, file: Option<String> },
}

/// How to show the call of the app's tool `tool` with `input` (the input's
/// JSON); `None` for a tool the app doesn't have.
pub fn describe(tool: &str, input: &str) -> Option<Described> {
    let input: Value = serde_json::from_str(input).unwrap_or_default();
    let path = input.get("path").and_then(Value::as_str).map(str::to_owned);
    let shown = |title, file| Some(Described::Shown { title, file });
    match names::tool(tool) {
        // `set_plan` is what it was called, in the history of earlier threads.
        // The questions of `ask_user` have a card of their own.
        "set_steps" | "set_plan" | ask_user::TOOL => Some(Described::Hidden),
        cards::TOOL => Some(Described::Cards),
        "repo_checks_get" => shown("Read the repo's checks", None),
        "repo_checks_set" => shown("Changed the repo's checks", Some(ar_repo::checks::FILE.to_owned())),
        "settings_get" => shown("Read the settings", None),
        "settings_set" => shown("Changed a setting", None),
        "integration_list" => shown("Read the integrations", None),
        "integration_get" => shown("Read an integration", None),
        "integration_update" => shown("Changed an integration", None),
        "project_list" => shown("Listed projects", None),
        "project_get" => shown("Read a project", None),
        "project_create" => shown("Created a project", None),
        "project_update" => shown("Changed a project", None),
        "project_update_post" => shown("Posted a project update", None),
        "project_update_edit" => shown("Edited a project update", None),
        "project_update_list" => shown("Listed project updates", None),
        "project_update_delete" => shown("Deleted a project update", None),
        "doc_create" => shown("Created a document", None),
        "doc_get" => shown("Read a document", None),
        "doc_update" => shown("Saved a document version", None),
        "doc_list" => shown("Listed documents", None),
        "doc_archive" => shown("Archived a document", None),
        "doc_restore" => shown("Restored a document", None),
        "doc_move" => shown("Moved a document", None),
        "doc_rename" => shown("Renamed a document", None),
        "folder_create" => shown("Created a folder", None),
        "folder_list" => shown("Listed document folders", None),
        "folder_rename" => shown("Renamed a folder", None),
        "folder_move" => shown("Moved a folder", None),
        "folder_delete" => shown("Deleted a folder", None),
        "task_attach_doc" => shown("Linked a document to a task", None),
        "task_detach_doc" => shown("Unlinked a document from a task", None),
        "task_get" => shown("Read a task", None),
        "task_plan" if input.get("decision").is_some() => shown("Decided a task's plan", None),
        "task_plan" if input.get("plan").is_some() => shown("Wrote a task's plan", None),
        "task_plan" => shown("Read a task's plan", None),
        "task_list" => shown("Listed the tasks", None),
        "task_create" => shown("Made a task", None),
        "task_delete" => shown("Deleted a task", None),
        "task_restore" => shown("Restored a task", None),
        "task_update" => shown("Updated a task", None),
        "task_comment" => shown("Commented on a task", None),
        "task_add_file" => shown("Attached a file to a task", None),
        "task_complete" => shown("Completed a task", None),
        "task_attach" => shown("Linked a task", None),
        "task_assign" => shown("Assigned a task", None),
        "task_pause" => shown("Paused a task's work", None),
        "task_resume" => shown("Resumed a task's work", None),
        "task_start" => shown("Started a task", None),
        "automation_create" => shown("Made an automation", None),
        bot_create::TOOL => shown("Made a bot", None),
        bot_delete::TOOL => shown("Deleted a bot", None),
        "bot_settings_get" => shown("Read its own settings", None),
        "bot_settings_set" if input.get("id").and_then(Value::as_str) == Some("avatar") => {
            shown("Changed its avatar", None)
        }
        "bot_settings_set" => shown("Changed its own settings", None),
        "automation_list" => shown("Listed the automations", None),
        "automation_update" => shown("Changed an automation", None),
        "automation_pause" => shown("Paused or resumed an automation", None),
        "automation_delete" => shown("Deleted an automation", None),
        "thread_list" => shown("Listed the threads", None),
        "thread_read" if input.get("thread").and_then(Value::as_str).is_some_and(|id| !id.trim().is_empty()) => {
            shown("Read another thread", None)
        }
        "thread_read" => shown("Looked back in the conversation", None),
        "thread_send" => shown("Messaged another thread", None),
        "thread_stop" => shown("Stopped another thread", None),
        "thread_rename" => shown("Renamed a chat", None),
        "thread_watch" => shown("Watched another thread", None),
        "thread_answer" => shown("Answered another thread", None),
        "thread_permit" => shown("Decided another thread's tool", None),
        "thread_continue_with" => shown("Continued another thread with another model", None),
        "pull_request_open" => Some(Described::Review),
        "pull_request_list" => shown("Listed pull requests", None),
        "pull_request_get" => shown("Read a pull request", None),
        "pull_request_comment" => shown("Commented on a pull request", None),
        "pull_request_update" => shown("Edited a pull request", None),
        "pull_request_review" => shown("Reviewed a pull request", None),
        "pull_request_add_reviewer" => shown("Added a reviewer", None),
        crate::app_usage::TOOL => shown("Looked at how the app is used", None),
        crate::inbox::TOOL => shown("Wrote to your inbox", None),
        "usage_status" => shown("Checked the agents' usage", None),
        "process_start" => shown("Started a process", None),
        "process_list" => shown("Listed the processes", None),
        "process_logs" => shown("Read a process's output", None),
        "process_stop" => shown("Stopped a process", None),
        "workspace_info" => shown("Looked at the workspace", None),
        "changed_files" => shown("Listed the changes", None),
        "file_diff" => shown("Read the changes to", path),
        "reveal_file" => {
            let line = input.get("line").and_then(Value::as_u64);
            shown("Showed", path.map(|path| line.map_or_else(|| path.clone(), |line| format!("{path}:{line}"))))
        }
        _ => None,
    }
}

/// How the agent shows the server to the user.
const TITLE: &str = "Agent Hub";

const PROTOCOL_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

const REPO_GUIDANCE: &str = "\
## Working in a repo
Follow the repo's AGENTS.md or CLAUDE.md first. A Linear (WW-…) ticket is an Agent Hub ticket synced with Linear: work it directly, and never make a mirror ticket for it.
Never edit files on the base branch in the main checkout. Use your own branch and your own worktree when you have one.
If a chat starts in the main checkout, create a branch or worktree before your first edit.
Your work is done when it merges into the repo's main branch, unless the task or user names another base.
Commit on your branch in the repo's commit style. Pull requests show committed work only.
Before opening a pull request and again before merging, fetch if there's a remote and rebase onto the latest base.
Resolve conflicts yourself. If you're stuck, ask the user or the bot that runs the task. Merge only from an up-to-date branch.
Use pull_request_open when the change should be reviewed. Set target to the base branch on the first request. Updates keep that target. A pull request is the default for tasks.
When you make a change a review asked for, resolve its thread without a reply.
Reply in one or two sentences only to explain why you took a different approach, disagree, ask a question, or say how you read an ambiguous comment.
When asking for another review, summarize the round in a few lines without repeating each thread.
Small fixes the user asks you to merge directly can skip review.
Squash-merge into the base once the review is approved or the user tells you to merge.
Push only when told to.";

/// The repo guidance for a session of `role`: an agent working for a bot
/// finishes with `task_complete`, and the bot asks for the review.
fn repo_guidance(role: ToolRole) -> String {
    if role != ToolRole::Worker {
        return REPO_GUIDANCE.to_owned();
    }
    REPO_GUIDANCE
        .replace(
            "Use pull_request_open when the change should be reviewed. Set target to the base branch on the first request. Updates keep that target. A pull request is the default for tasks.",
            "You work for a bot: when the work is committed on your branch, finish with task_complete and name the branch in the outcome. The bot opens the pull request and passes on what comes back; if it asks for changes, make them, commit and complete again.",
        )
        .replace("When asking for another review, summarize the round in a few lines without repeating each thread.\n", "")
}

/// How Hub shows tickets and reviews as cards in its messages
/// ([`ar_tasks::widgets`]), with one short example. The others have
/// [`cards::TOOL`], which says it itself.
const CARDS_GUIDANCE: &str = r#"## Cards in your messages
To show tickets and pull requests as cards the user can act on (a status, say), put a fenced block with the language agent-hub-cards in your message, holding JSON. The app reads each ticket's title and status and each pull request's state live: give only what it doesn't know, such as facts (a label and a value, such as a preview's URL; one without a value is left out) and a note, and up to 3 actions an item.
An action's "do" is open (its ticket or pull request, or a "url" or "thread"), start or continue (a ticket), or reply (a "message" the user sends you by clicking it). Actions on an item act on its ticket or pull request. The row itself opens its pull request, or its ticket without one, so give no open action for that.
```agent-hub-cards
{"kind": "work-items", "items": [{"ticket": "AH-154", "pull_request": "PR-12", "facts": [{"label": "Preview", "value": "https://ah-154.example.com"}]}, {"ticket": "AH-160", "note": "not deployed", "actions": [{"do": "start"}]}], "actions": [{"do": "reply", "label": "Start the rest", "message": "Start AH-157 and AH-159"}]}
```"#;

/// What the app adds to the system prompt of its own agent, Hub: context only
/// (where the agent works and the app's conventions), never the tools, which
/// describe themselves. The installed agents keep their own prompt, and read
/// what they need of this in the tools' descriptions and in a ticket's first
/// message.
pub fn session_prompt(info: &WorkspaceInfo, scratch: &Path, role: ToolRole) -> String {
    let mut text = String::from(
        "You're running inside Agent Hub, a desktop app where the user chats with you and sees a file viewer \
         of the folder you work in beside the conversation.",
    );
    let _ = write!(text, "\nYou work in {}", info.folder.display());
    if let Some(main) = &info.worktree_of {
        let _ = write!(text, ", a git worktree of {}", main.display());
    }
    if let Some(branch) = &info.branch {
        let _ = write!(text, ", on the branch {branch}");
    }
    text.push('.');
    if info.worktree_of.is_some() {
        text.push_str(
            " Keep build output in this worktree's own folders (such as its own target/), and don't create other \
             worktrees.",
        );
    }
    if info.root.is_some() {
        text.push_str("\nThe user sees your work as the changes not committed yet, against this folder's HEAD.");
        text.push_str("\n\n");
        text.push_str(&repo_guidance(role));
        text.push('\n');
    }
    text.push('\n');
    text.push_str(CARDS_GUIDANCE);
    text.push('\n');
    let _ = write!(
        text,
        "\nYour scratch pad, private to this conversation and outside the repository, for notes, drafts and \
         intermediate files: {}",
        scratch.display()
    );
    text
}

/// The app, as the server sees it.
pub trait Host {
    /// The folder the thread works in now, if the app says.
    fn workspace(&self) -> Option<PathBuf>;
    fn reveal(&self, path: &str, line: Option<u32>) -> Result<()>;
    fn set_steps(&self, steps: Vec<PlanStep>) -> Result<()>;
    /// Carries out a task tool's call; what it answers.
    fn task(&self, tool: &str, arguments: Value) -> Result<String>;
    /// Every agent's plan usage, as the app last saved it.
    fn usage(&self) -> Vec<ar_agents::usage::UsageStatus>;
    /// A script's note to its bot (`agent-hub notify`), from the script `from`.
    fn notify(&self, _text: &str, _from: Option<&str>) -> Result<String> {
        bail!("Only a bot's scripts can send notices")
    }
    /// A bot's script's call of `tool` of the user's MCP server `server` (`agent-hub call
    /// <server>.<tool>`), from the script `from`: the tool's own result (its `content`, and
    /// `isError` if it failed). An error says why there's none; an [`ipc::Refused`] if the app won't.
    fn mcp_call(&self, _server: &str, _tool: &str, _arguments: Value, _from: Option<&str>) -> Result<Value> {
        bail!("Only a bot's scripts can call MCP servers")
    }
    /// The tools of the MCP servers that are on, as the app lists them for a bot's scripts (JSON).
    fn mcp_tools(&self) -> Result<Value> {
        bail!("Only a bot's scripts can call MCP servers")
    }
}

/// The running app: over its socket, or from within itself.
pub struct AppHost {
    pub app: Option<ipc::App>,
    pub thread: String,
    /// The key of the bot whose script calls: the app then takes the call as that bot's, whatever
    /// thread this says.
    pub key: Option<Key>,
}

impl Host for AppHost {
    fn workspace(&self) -> Option<PathBuf> {
        let app = self.app.as_ref()?;
        match app.ask(self.key.as_ref(), &Request::Workspace { thread: self.thread.clone() }) {
            Ok(Response::Workspace { folder }) => Some(folder),
            _ => None,
        }
    }

    fn reveal(&self, path: &str, line: Option<u32>) -> Result<()> {
        self.ask(&Request::Reveal { thread: self.thread.clone(), path: path.to_owned(), line }).map(drop)
    }

    fn set_steps(&self, steps: Vec<PlanStep>) -> Result<()> {
        self.ask(&Request::Plan { thread: self.thread.clone(), steps }).map(drop)
    }

    fn task(&self, tool: &str, arguments: Value) -> Result<String> {
        let request = Request::Task { thread: self.thread.clone(), tool: tool.to_owned(), arguments };
        self.ask(&request).map(Option::unwrap_or_default)
    }

    fn notify(&self, text: &str, from: Option<&str>) -> Result<String> {
        let request =
            Request::Notify { thread: self.thread.clone(), text: text.to_owned(), from: from.map(str::to_owned) };
        self.ask(&request).map(Option::unwrap_or_default)
    }

    fn mcp_call(&self, server: &str, tool: &str, arguments: Value, from: Option<&str>) -> Result<Value> {
        let request = Request::McpCall {
            thread: self.thread.clone(),
            server: server.to_owned(),
            tool: tool.to_owned(),
            arguments,
            from: from.map(str::to_owned),
        };
        let text = self.ask(&request)?.unwrap_or_default();
        serde_json::from_str(&text).context("Agent Hub's answer wasn't a tool result")
    }

    fn mcp_tools(&self) -> Result<Value> {
        let text = self.ask(&Request::McpTools { thread: self.thread.clone() })?.unwrap_or_default();
        serde_json::from_str(&text).context("Agent Hub's answer wasn't a list of tools")
    }

    /// Read from the data layer, so it answers at once and without the app too.
    fn usage(&self) -> Vec<ar_agents::usage::UsageStatus> {
        let path = ar_store::settings::hub_file();
        if !path.exists() {
            return Vec::new();
        }
        match ar_data::Hub::read_file(&path, ar_data::usage::all) {
            Ok(usage) => usage.into_iter().map(|usage| usage.status).collect(),
            Err(err) => {
                tracing::warn!("Couldn't read the agents' usage: {err}");
                Vec::new()
            }
        }
    }
}

impl AppHost {
    /// Asks the app; its text answer, if it gave one.
    fn ask(&self, request: &Request) -> Result<Option<String>> {
        let app = self.app.as_ref().context("Agent Hub isn't running")?;
        match app.ask(self.key.as_ref(), request).context("Agent Hub isn't reachable")? {
            Response::Done | Response::Workspace { .. } | Response::Token { .. } | Response::NeedsSignIn => Ok(None),
            Response::Text { text } => Ok(Some(text)),
            Response::Error { message } => bail!(message),
            Response::Refused { message } => Err(ipc::Refused(message).into()),
        }
    }
}

/// Serves requests from stdin until it closes, as version `version` of the app.
pub fn serve(args: ServerArgs, version: &str) -> Result<()> {
    let ServerArgs { workspace, role, asks, host } = args;
    let server = Server { workspace, role, asks, host, version: version.to_owned() };
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        if let Some(response) = server.handle(&line?) {
            writeln!(stdout, "{response}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// What the tool server is started with ([`parse_args`]).
pub struct ServerArgs {
    pub workspace: PathBuf,
    pub role: ToolRole,
    /// Whether the agent is given [`ask_user`], as it has no question tool of its own.
    pub asks: bool,
    pub host: AppHost,
}

/// The arguments `agent-hub --mcp-tools` takes: `--workspace <folder>
/// --thread <id> [--role agent|bot] [--ask-user] [--app <socket>]`.
pub fn parse_args(args: impl Iterator<Item = std::ffi::OsString>) -> Result<ServerArgs> {
    let (mut workspace, mut thread, mut socket, mut role) = (None, None, None, ToolRole::Agent);
    let mut asks = false;
    let mut args = args;
    while let Some(arg) = args.next() {
        let value = || anyhow!("{} needs a value", arg.to_string_lossy());
        match arg.to_str() {
            Some("--workspace") => workspace = Some(PathBuf::from(args.next().ok_or_else(value)?)),
            Some("--thread") => thread = Some(args.next().ok_or_else(value)?.to_string_lossy().into_owned()),
            Some("--app") => socket = Some(PathBuf::from(args.next().ok_or_else(value)?)),
            Some("--role") => {
                let name = args.next().ok_or_else(value)?;
                role = ToolRole::parse(&name.to_string_lossy()).context("--role is agent or bot")?;
            }
            Some("--ask-user") => asks = true,
            _ => bail!("Unknown argument {}", arg.to_string_lossy()),
        }
    }
    let workspace = workspace.context("--workspace is missing")?;
    let app = socket.map(ipc::App::Socket);
    let host = AppHost { app, thread: thread.unwrap_or_default(), key: None };
    Ok(ServerArgs { workspace, role, asks, host })
}

/// The server as a session is started with it: this app run again as the
/// tool server, with the tools of `role`, which run without asking, and with
/// [`ask_user`] when it `asks` with that.
pub fn server_command(
    program: &Path,
    workspace: &Path,
    thread: &str,
    role: ToolRole,
    asks: bool,
    socket: Option<&Path>,
) -> SessionServer {
    let mut args = vec![
        "--mcp-tools".to_owned(),
        "--workspace".to_owned(),
        workspace.display().to_string(),
        "--thread".to_owned(),
        thread.to_owned(),
        "--role".to_owned(),
        role.name().to_owned(),
    ];
    if asks {
        args.push("--ask-user".to_owned());
    }
    if let Some(socket) = socket {
        args.extend(["--app".to_owned(), socket.display().to_string()]);
    }
    let transport = Transport::Stdio { command: program.display().to_string(), args, env: Vec::new(), cwd: None };
    SessionServer { name: SERVER_NAME.to_owned(), transport, trusted: true }
}

/// Every tool a session of `role` has, as the tool server lists them: name, description and input schema.
pub fn definitions(role: ToolRole) -> Value {
    let mut tools = tools();
    if let Value::Array(list) = &mut tools {
        list.extend(task_tools::definitions(role));
        list.extend(documents::definitions());
        list.extend(projects::definitions());
        list.push(bot_create::definition());
        list.push(bot_delete::definition());
        list.extend(settings::definitions());
        list.extend(integrations::definitions());
        list.extend(repo_checks::definitions());
    }
    tools
}

/// The tools an agent whose tools the app runs itself is told of from the start:
/// what a turn on a ticket or a chat usually needs. The others it finds by
/// searching ([`catalog`]), so they cost its first request nothing. A bot's
/// are [`BOT_EVERYDAY`].
const EVERYDAY: [&str; 10] = [
    crate::inbox::TOOL,
    "set_steps",
    "task_get",
    "task_plan",
    "task_update",
    "task_comment",
    "task_complete",
    "pull_request_open",
    "pull_request_get",
    "pull_request_comment",
];

/// [`EVERYDAY`] for a bot, which hands out work, follows it and answers for it.
const BOT_EVERYDAY: [&str; 14] = [
    crate::inbox::TOOL,
    "task_get",
    "task_list",
    "task_create",
    "task_assign",
    "task_plan",
    "task_update",
    "task_comment",
    "thread_list",
    "thread_read",
    "thread_send",
    "pull_request_open",
    "pull_request_get",
    "pull_request_review",
];

/// What an agent with the [`catalog`] is told of the tools it finds by
/// searching, as nothing else says there are any.
pub const SEARCH_GUIDANCE: &str = "\
You're shown only the Agent Hub tools you need most. It has more, which tool_search finds and loads: the folder you \
work in and its changes, showing the user a file, tickets (listing, making, assigning, pausing), pull requests, other \
threads and this conversation's earlier messages, processes that keep running after your turn, projects, documents, \
repo checks, settings, integrations and the agents' usage. Search before you say something can't be done.";

/// The tools of a session of `role` for an agent whose tools the app runs
/// itself: those of [`definitions`], named as an MCP server's are.
pub fn catalog(role: ToolRole) -> Vec<AppTool> {
    let definitions = definitions(role);
    let everyday: &[&str] = if role == ToolRole::Bot { &BOT_EVERYDAY } else { &EVERYDAY };
    let text = |tool: &Value, key: &str| tool[key].as_str().unwrap_or_default().to_owned();
    definitions.as_array().map_or_default(|tools| {
        tools
            .iter()
            .map(|tool| {
                let name = text(tool, "name");
                AppTool {
                    searched: !everyday.contains(&name.as_str()),
                    name: format!("mcp__{SERVER_NAME}__{name}"),
                    description: text(tool, "description"),
                    input_schema: tool["inputSchema"].clone(),
                }
            })
            .collect()
    })
}

/// The app's own name for its tool `name`, as an agent calls it (`mcp__agent-hub__<tool>`).
pub fn tool_of(name: &str) -> Option<&str> {
    name.strip_prefix("mcp__")?.strip_prefix(SERVER_NAME)?.strip_prefix("__")
}

/// What a tool answered: its text, and whether that's an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub text: String,
    pub is_error: bool,
    /// The raw result, as the tool server answers a `tools/call`.
    pub raw: Value,
    /// The app refused the call (see [`ipc::Refused`]), as opposed to the tool failing.
    pub refused: bool,
}

/// Calls `tool` with `arguments` as a session of `role` would, working in `workspace`
/// (`agent-hub call` runs this with the bot's key on `host`).
pub fn call(host: impl Host, workspace: PathBuf, role: ToolRole, tool: &str, arguments: &Value) -> Outcome {
    let server = Server { workspace, role, asks: false, host, version: String::new() };
    let (raw, refused) = server.run_tool(&json!({ "name": tool, "arguments": arguments }));
    let text = raw["content"]
        .as_array()
        .map_or_default(|parts| parts.iter().filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n"));
    Outcome { text, is_error: raw["isError"].as_bool().unwrap_or(false), raw, refused }
}

struct Server<H> {
    /// The folder the thread started in.
    workspace: PathBuf,
    /// Which task tools it lists.
    role: ToolRole,
    /// Whether it lists [`ask_user`] too.
    asks: bool,
    host: H,
    /// The app's version, for the agent.
    version: String,
}

impl<H: Host> Server<H> {
    /// Answers one JSON-RPC message; notifications get no answer.
    fn handle(&self, line: &str) -> Option<String> {
        if line.trim().is_empty() {
            return None;
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Some(error(&Value::Null, -32700, "Parse error").to_string());
        };
        let id = message.get("id")?.clone();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let result = match message.get("method").and_then(Value::as_str) {
            Some("initialize") => initialize(&params, &self.version),
            Some("ping") => json!({}),
            Some("tools/list") => json!({ "tools": self.tools() }),
            Some("tools/call") => self.call_tool(&params),
            Some(method) => return Some(error(&id, -32601, &format!("Unknown method {method}")).to_string()),
            None => return Some(error(&id, -32600, "Invalid request").to_string()),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
    }

    fn tools(&self) -> Value {
        let mut tools = definitions(self.role);
        if let Value::Array(list) = &mut tools
            && self.asks
        {
            list.push(ask_user::definition(self.role));
        }
        tools
    }

    fn call_tool(&self, params: &Value) -> Value {
        self.run_tool(params).0
    }

    /// Runs a `tools/call`: its result, and whether the app refused it.
    fn run_tool(&self, params: &Value) -> (Value, bool) {
        let given = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
        let name = params.get("name").and_then(Value::as_str);
        // The role check and everything after it see the app's own names.
        let (name, arguments) = name.map_or((None, given.clone()), |name| {
            let (name, arguments) = names::call(name, &given);
            (Some(name), arguments)
        });
        let text = |key: &str| arguments.get(key).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
        let info = WorkspaceInfo::of(&self.folder());
        let outcome = match name {
            Some("workspace_info") => workspace_info(&info),
            Some("changed_files") => changed_files(&info),
            Some("file_diff") => text("path").context("path is missing").and_then(|path| file_diff(&info, path)),
            Some("reveal_file") => text("path").context("path is missing").and_then(|path| {
                let line = arguments.get("line").and_then(Value::as_u64).and_then(|line| u32::try_from(line).ok());
                files::resolve(&info.folder, path)?;
                self.host.reveal(path, line)?;
                Ok(format!("Showing {path} to the user."))
            }),
            Some("set_steps") => plan_steps(&arguments).and_then(|steps| {
                let count = steps.len();
                self.host.set_steps(steps)?;
                Ok(format!("The plan has {count} steps; the user sees it in the conversation."))
            }),
            Some(usage::TOOL) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX));
                Ok(usage::report(&self.host.usage(), now))
            }
            Some(tool)
                if (self.asks && tool == ask_user::TOOL)
                    || tool == cards::TOOL
                    || self.role.tools().contains(&tool)
                    || documents::NAMES.contains(&tool)
                    || projects::NAMES.contains(&tool)
                    || [bot_create::TOOL, bot_delete::TOOL].contains(&tool)
                    || settings::NAMES.contains(&tool)
                    || repo_checks::NAMES.contains(&tool)
                    || integrations::NAMES.contains(&tool) =>
            {
                self.host.task(tool, arguments.clone())
            }
            other => Err(anyhow!("Unknown tool {}", other.unwrap_or("(none)"))),
        };
        match outcome {
            Ok(text) => (json!({ "content": [text_content(&text)] }), false),
            Err(err) => (
                json!({ "content": [text_content(&format!("{err:#}"))], "isError": true }),
                err.downcast_ref::<ipc::Refused>().is_some(),
            ),
        }
    }

    /// The folder the thread works in now: the app's answer, or where it started.
    fn folder(&self) -> PathBuf {
        self.host.workspace().filter(|folder| folder.is_dir()).unwrap_or_else(|| self.workspace.clone())
    }
}

/// The steps of a `set_steps` call: `{"steps": [{"text", "status"}]}`.
fn plan_steps(arguments: &Value) -> Result<Vec<PlanStep>> {
    let steps = arguments.get("steps").and_then(Value::as_array).context("steps is missing")?;
    steps
        .iter()
        .map(|step| {
            let text = step.get("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
            let status = match step.get("status").and_then(Value::as_str) {
                None | Some("pending") => StepStatus::Pending,
                Some("in_progress") => StepStatus::InProgress,
                Some("done") => StepStatus::Done,
                Some(other) => bail!("{other} isn't a step status: use pending, in_progress or done"),
            };
            Ok(PlanStep { text: text.context("a step's text is missing")?.to_owned(), status })
        })
        .collect()
}

fn workspace_info(info: &WorkspaceInfo) -> Result<String> {
    let changes = files::changes(info)?;
    let mut text = format!("Folder: {}\n", info.folder.display());
    if let Some(root) = &info.root {
        let _ = writeln!(text, "Repository: {}", root.display());
    }
    if let Some(main) = &info.worktree_of {
        let _ = writeln!(text, "Worktree of: {}", main.display());
    }
    let _ = writeln!(text, "Branch: {}", info.branch.as_deref().unwrap_or("(none)"));
    if let Some(base) = &info.base_branch {
        let _ = writeln!(text, "Main branch: {base}");
    }
    let _ = write!(
        text,
        "Changes are measured from: {}\nChanged files: {}",
        measured_from(&changes.base),
        changes.files.len()
    );
    Ok(text)
}

fn changed_files(info: &WorkspaceInfo) -> Result<String> {
    if info.root.is_none() {
        return Ok("The folder isn't in a git repository, so there are no changes to list.".into());
    }
    let changes = files::changes(info)?;
    if changes.files.is_empty() {
        return Ok(format!("No changes ({}).", measured_from(&changes.base)));
    }
    let mut text = format!("{} changed files ({}):\n", changes.files.len(), measured_from(&changes.base));
    for file in &changes.files {
        let _ = writeln!(text, "{} {} (+{} -{})", file.kind.letter(), file.path, file.additions, file.deletions);
    }
    Ok(text.trim_end().to_owned())
}

fn file_diff(info: &WorkspaceInfo, path: &str) -> Result<String> {
    files::resolve(&info.folder, path)?;
    let changes = files::changes(info)?;
    let diff =
        changes.diff(path).with_context(|| format!("{path} hasn't changed ({})", measured_from(&changes.base)))?;
    if diff.is_binary {
        return Ok(format!("{path} is a binary file; its contents changed."));
    }
    let mut text = format!(
        "--- {}\n+++ {}\n",
        diff.old_path.as_deref().unwrap_or("/dev/null"),
        diff.new_path.as_deref().unwrap_or("/dev/null")
    );
    for hunk in &diff.hunks {
        let _ = writeln!(text, "{}", hunk.header);
        for line in &hunk.lines {
            let _ = writeln!(text, "{}", line.prefixed());
        }
    }
    Ok(text.trim_end().to_owned())
}

fn measured_from(base: &str) -> String {
    format!("uncommitted, against {base}")
}

fn text_content(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn initialize(params: &Value, app_version: &str) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = requested.filter(|v| PROTOCOL_VERSIONS.contains(v)).unwrap_or(PROTOCOL_VERSIONS[2]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": SERVER_NAME, "title": TITLE, "version": app_version },
    })
}

fn tools() -> Value {
    let read_only = json!({ "readOnlyHint": true });
    let path = |what: &str| json!({ "type": "string", "description": what });
    json!([
        {
            "name": "workspace_info",
            "description": "The folder you work in, as the user's file viewer in Agent Hub shows it beside your conversation: its repository, whether it's a worktree, the branch, the main branch, what the user's review measures changes from, and how many files changed. Use it when you need to know where your work lands.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only,
        },
        {
            "name": "changed_files",
            "description": "The files changed and not committed yet in the folder you work in, against its HEAD. The user sees them in the file viewer beside your conversation, on a branch together with what its commits changed. Each with its status (A added, M modified, D deleted, R renamed) and lines added and removed. Use it to check your work as the user will see it, for example before telling them you're done.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only,
        },
        {
            "name": "file_diff",
            "description": "The diff of one changed file as the user's file viewer shows it for review (measured as changed_files measures it), as a unified diff. Use it to check exactly what the user will review in a file.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": path("The file's path, relative to the folder you work in.") },
                "required": ["path"],
            },
            "annotations": read_only,
        },
        {
            "name": "reveal_file",
            "description": "Opens a file for the user while they look at your conversation in Agent Hub (elsewhere, you're told so instead): its diff if it changed, else its contents, scrolled to the line you give. Use it whenever you want the user to look at something specific, such as a change you made, code you're asking about, or the line an error points to, instead of quoting it at length.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path("The file's path, relative to the folder you work in."),
                    "line": { "type": "integer", "minimum": 1, "description": "The line to show, in the file as it is now." },
                },
                "required": ["path"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
        },
        {
            "name": "set_steps",
            "description": "Sets the progress checklist of this conversation, which the user follows in Agent Hub: the whole list of steps, each pending, in progress or done. It isn't a ticket's plan (that's task_plan, written by its planner). Use it for work of more than a couple of steps: set the steps when you start, and call it again with the whole list each time a step starts or finishes, so the user sees where you are.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": { "type": "string", "description": "What the step does, in a few words." },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "done"] },
                            },
                            "required": ["text", "status"],
                        },
                    },
                },
                "required": ["steps"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
        },
        cards::definition(),
        usage::definition(),
    ])
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn the_apps_own_calls_read_as_words() {
        assert_eq!(describe("set_steps", r#"{"steps":[]}"#), Some(Described::Hidden));
        assert_eq!(describe("set_plan", r#"{"steps":[]}"#), Some(Described::Hidden));
        assert_eq!(
            describe("reveal_file", r#"{"path":"src/a.rs","line":12}"#),
            Some(Described::Shown { title: "Showed", file: Some("src/a.rs:12".into()) })
        );
        assert_eq!(describe("changed_files", "{}"), Some(Described::Shown { title: "Listed the changes", file: None }));
        assert_eq!(describe("other", "{}"), None);
        // Every tool the app gives has its words.
        assert!(tool_names(ToolRole::Bot).iter().all(|tool| describe(tool, "{}").is_some()));
    }

    #[derive(Default)]
    struct FakeHost {
        folder: Option<PathBuf>,
        revealed: RefCell<Vec<(String, Option<u32>)>>,
        plans: RefCell<Vec<Vec<PlanStep>>>,
    }

    impl Host for FakeHost {
        fn workspace(&self) -> Option<PathBuf> {
            self.folder.clone()
        }

        fn reveal(&self, path: &str, line: Option<u32>) -> Result<()> {
            self.revealed.borrow_mut().push((path.to_owned(), line));
            Ok(())
        }

        fn set_steps(&self, steps: Vec<PlanStep>) -> Result<()> {
            self.plans.borrow_mut().push(steps);
            Ok(())
        }

        fn task(&self, tool: &str, arguments: Value) -> Result<String> {
            Ok(format!("{tool} {arguments}"))
        }

        fn usage(&self) -> Vec<ar_agents::usage::UsageStatus> {
            Vec::new()
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn call(server: &Server<FakeHost>, tool: &str, arguments: &Value) -> (String, bool) {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}});
        let response: Value = serde_json::from_str(&server.handle(&request.to_string()).unwrap()).unwrap();
        let result = &response["result"];
        (result["content"][0]["text"].as_str().unwrap().to_owned(), result["isError"].as_bool().unwrap_or(false))
    }

    #[cfg(unix)]
    /// Calls `tool` with `arguments` on `server`, as the agent's CLI would; the text and whether it's an error.
    fn call_on<H: Host>(server: &Server<H>, tool: &str, arguments: &Value) -> (String, bool) {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}});
        let response: Value = serde_json::from_str(&server.handle(&request.to_string()).unwrap()).unwrap();
        let result = &response["result"];
        (result["content"][0]["text"].as_str().unwrap().to_owned(), result["isError"].as_bool().unwrap_or(false))
    }

    #[test]
    fn a_pull_request_tool_answers_to_either_name_and_its_role_still_holds() {
        let host = || FakeHost { folder: None, revealed: RefCell::default(), plans: RefCell::default() };
        let run =
            |role, tool: &str| super::call(host(), std::env::temp_dir(), role, tool, &json!({"pull_request": "PR-3"}));
        for tool in ["pull_request_get", "review_get"] {
            assert_eq!(run(ToolRole::Worker, tool).text, r#"pull_request_get {"pull_request":"PR-3"}"#);
        }
        // A bot's worker has no way to open a pull request, whatever it calls the tool.
        for tool in ["pull_request_open", "request_review"] {
            let refused = run(ToolRole::Worker, tool);
            assert!(refused.is_error && refused.text.starts_with("Unknown tool"), "{}", refused.text);
            assert!(!run(ToolRole::Agent, tool).is_error);
            assert_eq!(describe(tool, "{}"), Some(Described::Review));
        }
    }

    /// The task tools end to end: the agent's tool server asks the app over its
    /// socket, and the app (here, a fake one with a session's thread) carries
    /// the calls out as task actions on the data layer, as the agent.
    #[cfg(unix)]
    #[test]
    fn the_task_tools_change_the_data_as_the_calling_agent() {
        use std::sync::Arc;

        use ar_data::Hub;
        use ar_tasks::{AgentSpec, NewTask, Op, Role, Status, TaskAction, TaskId, ThreadRef, data};

        use crate::ipc::{self, Request, Response};
        use crate::tasks::{self as task_tools, HubTasks};

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let hub = Arc::new(Hub::open(&dir.path().join("hub.db")).unwrap());
        let session = ThreadRef { repo: repo.clone(), id: "session-1".into() };
        // The operator's task, which the session works on.
        let agent = AgentSpec { kind: ar_agents::AgentKind::Claude, model: None, effort: None };
        let new = NewTask {
            title: "Fix the parser".into(),
            repo: Some(repo.clone()),
            agent: Some(agent),
            ready: true,
            ..NewTask::default()
        };
        let operator = |op| hub.apply(&ar_data::Actor::Operator, &TaskAction::new(Role::Operator, op)).unwrap();
        operator(Op::Create(new.clone()));
        operator(Op::Start { id: TaskId(1), thread: session.clone() });
        operator(Op::Create(NewTask { title: "The operator's own".into(), ..new }));

        // The app: each task request carried out for the agent of its thread.
        let socket = dir.path().join("app.sock");
        let (sender, requests) = async_channel::unbounded();
        let listener = ipc::listen(&socket, sender).unwrap();
        let app_hub = hub.clone();
        let app_repo = repo.clone();
        std::thread::spawn(move || {
            while let Ok((envelope, answer)) = requests.recv_blocking() {
                let response = match envelope.request {
                    Request::Workspace { .. } => Response::Workspace { folder: app_repo.clone() },
                    Request::Task { thread, tool, arguments } => {
                        let caller = ThreadRef { repo: app_repo.clone(), id: thread };
                        let role = Role::Agent { thread: caller.clone() };
                        let mut base = HubTasks::new(app_hub.clone()).unwrap();
                        let answered =
                            task_tools::parse(&tool, &arguments).map_err(|err| format!("{err:#}")).and_then(|call| {
                                task_tools::carry_out(&mut base, &role, &caller, &app_repo, call)
                                    .unwrap_or_else(|_| Err("not here".into()))
                            });
                        match answered {
                            Ok(text) => Response::Text { text },
                            Err(message) => Response::Error { message },
                        }
                    }
                    _ => Response::Done,
                };
                answer.send_blocking(response).unwrap();
            }
        });

        let server = Server {
            workspace: repo.clone(),
            role: ToolRole::Agent,
            asks: false,
            host: AppHost { app: Some(ipc::App::Socket(socket)), thread: session.id.clone(), key: None },
            version: "1.0".into(),
        };
        // Its own task, without an id.
        let (text, error) = call_on(&server, "task_get", &json!({}));
        assert!(!error && text.contains("Fix the parser"), "{text}");
        // A subtask of its own task, made by it.
        let (text, error) = call_on(&server, "task_create", &json!({"title": "Add a test"}));
        assert!(!error && text.contains("AH-3"), "{text}");
        let made = hub.read(|read| read.get::<ar_tasks::Task>("t3")).unwrap().unwrap();
        assert_eq!(made.created_by, ar_tasks::Actor::Agent { thread: session.clone() });
        assert_eq!(made.parent, Some(TaskId(1)));
        let (_, error) = call_on(&server, "task_update", &json!({"comment": "On it"}));
        assert!(!error);
        let (_, error) = call_on(&server, "task_complete", &json!({"outcome": "Fixed"}));
        assert!(!error);
        let tasks = hub.read(data::load).unwrap();
        assert_eq!(tasks.get(TaskId(1)).unwrap().status, Status::InReview);
        // Blocking asks someone: without a mention it's refused, says how, and changes nothing.
        let before = hub.read(data::load).unwrap();
        let (text, error) = call_on(&server, "task_update", &json!({"id": "t2", "status": "blocked"}));
        assert!(error && text.contains("@you (the operator)"), "{text}");
        let blocked = json!({"id": "t2", "status": "blocked", "comment": "Which key?"});
        let (text, error) = call_on(&server, "task_update", &blocked);
        assert!(error && text.contains("mention"), "{text}");
        assert_eq!(hub.read(data::load).unwrap(), before);
        let blocked = json!({"id": "t2", "status": "blocked", "comment": "@you which key should it use?"});
        let (text, error) = call_on(&server, "task_update", &blocked);
        assert!(!error && text.contains("[blocked, waiting on @operator]"), "{text}");
        let (text, error) = call_on(&server, "task_list", &json!({"status": ["blocked"]}));
        assert!(!error && text.contains("AH-2"), "{text}");
        let (text, _) = call_on(&server, "task_get", &json!({"id": "t2"}));
        assert!(
            text.contains("commented: @operator which key") && text.contains("blocked it: waiting on @operator"),
            "{text}"
        );
        // It assigns, deletes and restores any task in its repo, not only what it made.
        assert!(!call_on(&server, "task_assign", &json!({"id": "t2", "assignee": "operator"})).1);
        for id in [TaskId(2), TaskId(3)] {
            assert!(!call_on(&server, "task_delete", &json!({"id": id.to_string()})).1);
            assert!(hub.read(data::load).unwrap().get(id).is_none());
            assert!(!call_on(&server, "task_restore", &json!({"id": id.to_string()})).1);
            assert!(hub.read(data::load).unwrap().get(id).is_some());
        }
        // Every change was the agent's own action in the log.
        let history = hub.read(|read| data::history(read, TaskId(1))).unwrap();
        assert!(history.iter().any(|entry| entry.actor == ar_tasks::Actor::Agent { thread: session.clone() }));
        drop(listener);
    }

    /// An agent whose tools the app runs itself has the tools of its role's MCP
    /// server, and hears the same answers and refusals.
    #[cfg(unix)]
    #[test]
    fn the_app_runs_the_same_tools_with_the_same_answers_as_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("app.sock");
        let (sender, requests) = async_channel::unbounded::<ipc::Incoming>();
        let _listener = ipc::listen(&socket, sender.clone()).unwrap();
        // The app: answers some, refuses others and fails the rest, saying what it was asked.
        std::thread::spawn(move || {
            while let Ok((envelope, answer)) = requests.recv_blocking() {
                let message = format!("{envelope:?}");
                let response = match envelope.request {
                    Request::Task { tool, .. } if tool.starts_with("task_") => Response::Text { text: message },
                    Request::Task { tool, .. } if tool.starts_with("pull_request_") => Response::Refused { message },
                    _ => Response::Error { message },
                };
                let _ = answer.send_blocking(response);
            }
        });
        let every = tool_names(ToolRole::Bot).into_iter().chain(["nothing"]);
        let calls: Vec<_> = every.filter(|tool| *tool != usage::TOOL).collect();
        for role in [ToolRole::Agent, ToolRole::Worker, ToolRole::Bot] {
            let host = |app| AppHost { app: Some(app), thread: "t1".into(), key: None };
            let server = Server {
                workspace: dir.path().into(),
                role,
                asks: false,
                host: host(ipc::App::Socket(socket.clone())),
                version: String::new(),
            };
            let listed = definitions(role);
            let catalog = catalog(role);
            assert_eq!(catalog.len(), listed.as_array().unwrap().len());
            for (tool, listed) in catalog.iter().zip(listed.as_array().unwrap()) {
                assert_eq!(tool.name, format!("mcp__agent-hub__{}", listed["name"].as_str().unwrap()));
                assert_eq!(
                    (&json!(tool.description), &tool.input_schema),
                    (&listed["description"], &listed["inputSchema"])
                );
            }
            for tool in &calls {
                let arguments = json!({"path": "a.txt", "steps": [{"text": "One"}]});
                let itself = host(ipc::App::Itself(sender.clone()));
                let outcome = super::call(itself, dir.path().into(), role, tool, &arguments);
                assert_eq!((outcome.text, outcome.is_error), call_on(&server, tool, &arguments), "{role:?} {tool}");
            }
        }
        // An agent working for a bot isn't given, and is refused, what asks for a review.
        let names = |role| catalog(role).into_iter().map(|tool| tool.name).collect::<Vec<_>>();
        assert!(names(ToolRole::Agent).contains(&"mcp__agent-hub__pull_request_open".to_owned()));
        assert!(!names(ToolRole::Worker).contains(&"mcp__agent-hub__pull_request_open".to_owned()));
        // What each is told of at the start is there to call.
        let told = |role| catalog(role).into_iter().filter(|tool| !tool.searched).count();
        assert_eq!(told(ToolRole::Agent), EVERYDAY.len());
        assert_eq!(told(ToolRole::Bot), BOT_EVERYDAY.len());
    }

    #[test]
    fn speaks_the_protocol_and_lists_its_tools() {
        let server = Server {
            workspace: PathBuf::from("/"),
            role: ToolRole::Agent,
            asks: false,
            host: FakeHost::default(),
            version: "1.0".into(),
        };
        let init = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#;
        let response: Value = serde_json::from_str(&server.handle(init).unwrap()).unwrap();
        assert_eq!(response["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(server.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#), None);
        let list: Value =
            serde_json::from_str(&server.handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap()).unwrap();
        let names: Vec<_> =
            list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, tool_names(ToolRole::Agent));
        // The app answers the task tools of the server's role; others aren't there.
        assert_eq!(call(&server, "task_get", &json!({"id": "t1"})), (r#"task_get {"id":"t1"}"#.to_owned(), false));
        assert_eq!(
            call(&server, bot_create::TOOL, &json!({"name": "Scout"})),
            (r#"bot_create {"name":"Scout"}"#.to_owned(), false)
        );
        assert!(call(&server, "task_start", &json!({"id": "t1"})).1);
        // Only an agent with no question tool of its own has this one.
        assert!(call(&server, ask_user::TOOL, &json!({})).1);
        let asks = Server { asks: true, ..server };
        assert_eq!(call(&asks, ask_user::TOOL, &json!({})), ("ask_user {}".to_owned(), false));
        let tools = asks.tools();
        let tools = tools.as_array().unwrap();
        assert_eq!((tools.len(), &tools[names.len()]["name"]), (names.len() + 1, &json!(ask_user::TOOL)));
        assert_eq!(ar_agents::ASK_USER, format!("mcp__{SERVER_NAME}__{}", ask_user::TOOL));
    }

    #[test]
    fn tells_the_agent_what_changed_and_shows_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "Start"]);
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        // The app says where the thread works now.
        let server = Server {
            version: "1.0".into(),
            role: ToolRole::Agent,
            asks: false,
            workspace: PathBuf::from("/nowhere"),
            host: FakeHost { folder: Some(root.clone()), ..FakeHost::default() },
        };

        let (info, _) = call(&server, "workspace_info", &json!({}));
        assert!(info.contains("Branch: main") && info.contains("Changed files: 1"), "{info}");
        let (changed, _) = call(&server, "changed_files", &json!({}));
        assert!(changed.contains("M a.txt (+1 -0)"), "{changed}");
        let (diff, _) = call(&server, "file_diff", &json!({"path": "a.txt"}));
        assert!(diff.contains("+two"), "{diff}");
        let (missing, is_error) = call(&server, "file_diff", &json!({"path": "b.txt"}));
        assert!(is_error && missing.contains("hasn't changed"), "{missing}");

        let (shown, _) = call(&server, "reveal_file", &json!({"path": "a.txt", "line": 2}));
        assert_eq!(shown, "Showing a.txt to the user.");
        assert_eq!(*server.host.revealed.borrow(), [("a.txt".to_owned(), Some(2))]);
        let (outside, is_error) = call(&server, "reveal_file", &json!({"path": "../x"}));
        assert!(is_error, "{outside}");

        let steps = json!({"steps": [{"text": "Read", "status": "done"}, {"text": "Fix", "status": "in_progress"}]});
        let (planned, _) = call(&server, "set_steps", &steps);
        assert!(planned.starts_with("The plan has 2 steps"), "{planned}");
        let step = |text: &str, status| PlanStep { text: text.into(), status };
        assert_eq!(
            *server.host.plans.borrow(),
            [vec![step("Read", StepStatus::Done), step("Fix", StepStatus::InProgress)]]
        );
        let (bad, is_error) = call(&server, "set_steps", &json!({"steps": [{"text": "x", "status": "later"}]}));
        assert!(is_error && bad.contains("isn't a step status"), "{bad}");
    }

    #[test]
    fn the_cards_example_is_a_widget() {
        let blocks = ar_tasks::widgets::blocks(CARDS_GUIDANCE);
        assert_eq!(blocks.len(), 1);
        let block = ar_tasks::widgets::parse(blocks[0].1, &ar_tasks::hosted_keys::HostedKeys::default());
        assert!(matches!(block, ar_tasks::widgets::Block::Widget(_)), "{block:?}");
        assert!(CARDS_GUIDANCE.lines().count() <= 8);
    }

    #[test]
    fn tells_hub_where_it_works() {
        let info = WorkspaceInfo {
            folder: PathBuf::from("/p/app-fix"),
            root: Some(PathBuf::from("/p/app-fix")),
            worktree_of: Some(PathBuf::from("/p/app")),
            branch: Some("fix".into()),
            base_branch: Some("main".into()),
        };
        let prompt = session_prompt(&info, Path::new("/data/t1.scratch"), ToolRole::Agent);
        assert!(prompt.contains("You work in /p/app-fix, a git worktree of /p/app, on the branch fix."), "{prompt}");
        assert!(prompt.contains("its own target/), and don't create other worktrees."), "{prompt}");
        assert!(prompt.contains("changes not committed yet, against this folder's HEAD"), "{prompt}");
        // Context only: the tools describe themselves (the cards' language only shares the server's name).
        let without_cards = prompt.replace(ar_tasks::widgets::LANGUAGE, "");
        assert!(!prompt.contains("reveal_file") && !without_cards.contains(SERVER_NAME), "{prompt}");
        assert!(prompt.contains(CARDS_GUIDANCE), "{prompt}");
        assert!(prompt.contains("scratch pad") && prompt.contains("/data/t1.scratch"), "{prompt}");
        assert!(prompt.contains(REPO_GUIDANCE), "{prompt}");
        for guidance in [
            "When you make a change a review asked for, resolve its thread without a reply.",
            "Reply in one or two sentences only to explain why you took a different approach, disagree, ask a question, or say how you read an ambiguous comment.",
            "When asking for another review, summarize the round in a few lines without repeating each thread.",
        ] {
            assert!(prompt.contains(guidance), "{prompt}");
        }
        assert!(REPO_GUIDANCE.lines().count() <= 15);

        // An agent working for a bot finishes with task_complete: the bot opens the review.
        let worker = session_prompt(&info, Path::new("/data/t1.scratch"), ToolRole::Worker);
        assert!(
            worker.contains("You work for a bot: when the work is committed on your branch, finish with task_complete")
        );
        assert!(!worker.contains("Use pull_request_open") && !worker.contains("asking for another review"), "{worker}");
        assert!(worker.contains("When you make a change a review asked for, resolve its thread without a reply."));

        let checkout = WorkspaceInfo {
            folder: PathBuf::from("/p/app"),
            root: Some(PathBuf::from("/p/app")),
            worktree_of: None,
            branch: Some("main".into()),
            base_branch: Some("main".into()),
        };
        let prompt = session_prompt(&checkout, Path::new("/data/t1.scratch"), ToolRole::Agent);
        assert!(prompt.contains(REPO_GUIDANCE), "{prompt}");
        assert!(!prompt.contains("don't create other worktrees"), "{prompt}");

        let plain = WorkspaceInfo { root: None, branch: None, base_branch: None, ..checkout };
        let prompt = session_prompt(&plain, Path::new("/data/t1.scratch"), ToolRole::Agent);
        assert!(!prompt.contains("## Working in a repo"), "{prompt}");
    }

    #[test]
    fn reads_its_arguments_and_makes_its_command() {
        let args = ["--workspace", "/w", "--thread", "t1", "--role", "bot", "--app", "/run/a.sock"]
            .map(std::ffi::OsString::from);
        let ServerArgs { workspace, role, asks, host } = parse_args(args.into_iter()).unwrap();
        assert!(!asks);
        let Some(ipc::App::Socket(socket)) = host.app else { panic!("no socket") };
        assert_eq!(
            (workspace, role, host.thread, socket),
            (PathBuf::from("/w"), ToolRole::Bot, "t1".into(), PathBuf::from("/run/a.sock"))
        );
        assert!(parse_args(["--thread", "t"].map(std::ffi::OsString::from).into_iter()).is_err());
        let command = server_command(Path::new("/bin/ar"), Path::new("/w"), "t1", ToolRole::Agent, true, None);
        let Transport::Stdio { command, args, .. } = command.transport else { panic!("not a program") };
        assert_eq!(command, "/bin/ar");
        assert_eq!(args, ["--mcp-tools", "--workspace", "/w", "--thread", "t1", "--role", "agent", "--ask-user"]);
    }
}
