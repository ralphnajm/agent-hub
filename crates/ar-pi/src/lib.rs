//! Agent Hub's own agent: a helper process that comes with the app
//! (`helper/`, on the pi SDK) and runs one turn. The app starts it with the
//! conversation, sends it the prompt, and may send more into the turn;
//! `settled` is its last message, and ends the turn and the session alike.
//! Its conversation is the app's to keep: each entry it adds is passed on, and
//! all of them come back with the next turn. It writes no session file and never reads the user's own pi files.
//!
//! It always has full access: it asks about nothing.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::Context as _;
use serde_json::{Value, json};

pub mod wire;

use ar_agents::delivery::Steering;
use ar_agents::{
    Adapter, AgentKind, Attachment, Compaction, ContextEntry, ContextUsage, Decoded, DetectedAgent, Event, FileEdit,
    ModelOption, PermissionMode, PermissionRequest, Protocol, Readiness, Session, StartOptions, ToolCall, ToolKind,
    WorkUsage,
};
use wire::FromHelper;

/// Variables of the user's the helper goes without. The first two would send
/// the user's Claude sign-in, or its traffic, somewhere else (the helper
/// refuses to run with them); the rest change how its runtime starts.
const WITHOUT_ENV: &[&str] =
    &["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "BUN_BE_BUN", "BUN_OPTIONS", "BUN_INSPECT", "NODE_OPTIONS"];

/// The version of pi's session format its entries are in
/// (`CURRENT_SESSION_VERSION`). When a pi update changes it, the entries
/// stored in the one before need a data migration (`src/migrations/`), tested
/// with the recorded ones, or their threads start over from the chat.
pub const ENTRY_FORMAT: u32 = 3;

/// Who the agent is, ahead of what the app tells every session.
fn system_prompt(context: Option<&str>) -> String {
    let who = format!(
        "You are {name}, a coding agent inside Agent Hub, a desktop app where the user chats with you and reviews \
         your work. You work in the folder you're started in, with your tools: read files before you change them, \
         keep to what's asked, and say briefly what you did.",
        name = AgentKind::Hub.name()
    );
    context.map_or(who.clone(), |context| format!("{who}\n\n{context}"))
}

/// Agent Hub's own agent, as the app drives it.
#[derive(Debug, Default)]
pub struct PiAdapter;

impl Adapter for PiAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Hub
    }

    fn protocol(&self) -> Box<dyn Protocol> {
        Box::new(Pi::default())
    }

    /// Ready once there's a model for it to run on. It comes with the app,
    /// so its version is always the right one.
    fn check(&self, agent: &DetectedAgent) -> Readiness {
        match models(&agent.path) {
            Ok(models) if models.is_empty() => {
                Readiness::Unknown(format!("{} has no model to run on yet", AgentKind::Hub.name()))
            }
            Ok(_) => Readiness::Ready,
            Err(err) => Readiness::Unknown(format!("{err:#}")),
        }
    }

    /// It's only ever used from the app, which knows its repos.
    fn used_folders(&self, _home: &Path) -> Vec<(PathBuf, u64)> {
        Vec::new()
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
        Session::start(agent, Box::new(Pi::new(options.clone(), cwd.to_path_buf())), cwd, options)
    }
}

/// The models the helper at `program` can run on now.
fn models(program: &Path) -> anyhow::Result<Vec<wire::Model>> {
    let mut command = Command::new(program);
    for name in WITHOUT_ENV {
        command.env_remove(name);
    }
    let output = command.arg("--models").stdin(Stdio::null()).output().context("Couldn't start the helper")?;
    if !output.status.success() {
        anyhow::bail!("The helper couldn't list its models: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    serde_json::from_slice(&output.stdout).context("Couldn't read the helper's models")
}

fn option(model: wire::Model) -> ModelOption {
    ModelOption { model: Some(model.id.clone()), id: model.id, name: model.name, efforts: model.efforts }
}

/// The protocol of one session, which is one turn.
#[derive(Debug, Default)]
pub struct Pi {
    options: StartOptions,
    folder: PathBuf,
    /// The turn is over: nothing goes to the helper any more.
    settled: bool,
}

impl Pi {
    pub fn new(options: StartOptions, folder: PathBuf) -> Self {
        Self { options, folder, settled: false }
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

    fn handshake(&mut self) -> Vec<String> {
        let mut open = json!({
            "type": "open",
            "cwd": self.folder.display().to_string(),
            "agentDir": self.options.data_dir.clone().unwrap_or_else(std::env::temp_dir).display().to_string(),
            "systemPrompt": system_prompt(self.options.system_prompt.as_deref()),
            // The app's tools aren't given to it yet.
            "tools": [],
        });
        let named =
            [("sessionId", &self.options.resume), ("model", &self.options.model), ("effort", &self.options.effort)];
        for (key, value) in named {
            if let Some(value) = value {
                open[key] = json!(value);
            }
        }
        vec![with_entries(&open, &self.options.context)]
    }

    fn user_message(&mut self, text: &str, attachments: &[Attachment]) -> Vec<String> {
        let (text, images) = content(text, attachments);
        vec![json!({"type": "prompt", "text": text, "images": images}).to_string()]
    }

    /// It asks about nothing.
    fn answer(&mut self, _request: &PermissionRequest, _allow: bool) -> Vec<String> {
        Vec::new()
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
            FromHelper::Ready { session_id, model, effort, models } => events.extend([
                Event::Started { id: session_id, model: model.clone(), folder: None },
                Event::Models(models.into_iter().map(option).collect()),
                Event::Settings { model, effort },
            ]),
            FromHelper::TextStart => events.push(Event::TextStarted),
            FromHelper::Text { delta } => events.push(Event::TextDelta(delta)),
            FromHelper::ThinkingStart => events.push(Event::ThinkingStarted),
            FromHelper::Thinking { delta } => events.push(Event::ThinkingDelta(delta)),
            FromHelper::ToolStart { id, name, args } => events.push(Event::ToolCall(tool_call(id, name, &args))),
            FromHelper::ToolEnd { id, output, is_error } => events.push(Event::ToolResult { id, output, is_error }),
            FromHelper::ToolCall { id, name } => {
                // It was given none of the app's tools, so this is one the app doesn't have.
                let text = format!("Agent Hub has no tool {name}");
                decoded.replies.push(
                    json!({
                        "type": "tool_result",
                        "id": id,
                        "content": [{"type": "text", "text": text}],
                        "isError": true,
                    })
                    .to_string(),
                );
            }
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
            FromHelper::Settled { error } => {
                self.settled = true;
                events.push(Event::TurnFinished { error });
            }
            FromHelper::TokenNeeded { provider } => {
                tracing::warn!(provider, "The helper asked for a sign-in the app doesn't have");
            }
            FromHelper::ToolCancel { .. } | FromHelper::Unknown => {}
        }
        decoded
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
    let (label, kind, summary) = match name.as_str() {
        "read" => ("Read", ToolKind::Read, arg("path")),
        "ls" => ("List", ToolKind::Read, arg("path")),
        "write" => ("Write", ToolKind::Edit, arg("path")),
        "edit" => ("Edit", ToolKind::Edit, arg("path")),
        "grep" => ("Grep", ToolKind::Search, arg("pattern")),
        "find" => ("Find", ToolKind::Search, arg("pattern")),
        "bash" => ("Bash", ToolKind::Run, arg("command")),
        _ => (name.as_str(), ToolKind::Other, ""),
    };
    let summary = summary.lines().next().unwrap_or_default().trim().to_owned();
    ToolCall { id, label: label.to_owned(), server: None, kind, summary, input: args.to_string(), name }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_agents::Image;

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
        // A new conversation names no session, and leaves the model to the helper.
        let open = sent(&Pi::default().handshake());
        assert!(open.get("sessionId").is_none() && open.get("model").is_none() && open.get("effort").is_none());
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
        let decoded = pi.decode(r#"{"type":"tool_call","id":"t1","name":"set_plan","args":{}}"#);
        let reply = sent(&decoded.replies);
        assert_eq!(
            (&reply["type"], &reply["id"], &reply["isError"]),
            (&json!("tool_result"), &json!("t1"), &json!(true))
        );
    }

    #[test]
    fn its_entries_are_passed_on_and_given_back_to_the_letter() {
        // Keys in the order the model gave them, a number as it was written, and half an emoji.
        let body = r#"{"type":"message","id":"b","parentId":"a","message":{"role":"assistant","content":[{"type":"toolCall","arguments":{"path":"x","content":1.0,"a":"\ud83d"}}]}}"#;
        let mut pi = Pi::default();
        let decoded = pi.decode(&format!(r#"{{"type":"entry","format":3,"entry":{body}}}"#));
        let entry =
            ContextEntry { id: "b".into(), parent: Some("a".into()), format: 3, prompt: false, json: body.into() };
        assert_eq!(decoded.events, [Event::Checkpoint { id: "b".into() }, Event::ContextEntry(entry)]);
        let options = StartOptions { context: vec![r#"{"id":"a"}"#.into(), body.into()], ..StartOptions::default() };
        let open = Pi::new(options, "/w".into()).handshake().remove(0);
        assert!(open.ends_with(&format!(r#","entries":[{{"id":"a"}},{body}]}}"#)), "{open}");
        // A message it was sent, and one the app can't tell from a gap.
        let prompt = r#"{"type":"entry","format":3,"entry":{"id":"a","parentId":null,"message":{"role":"user"}}}"#;
        assert!(
            matches!(&pi.decode(prompt).events[1], Event::ContextEntry(entry) if entry.prompt && entry.parent.is_none())
        );
        assert_eq!(pi.decode(r#"{"type":"entry","format":3,"entry":{}}"#), Decoded::default());
        assert_eq!(sent(&Pi::default().handshake())["entries"], json!([]));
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
        let edits = PiAdapter
            .edits("edit", r#"{"path":"a.txt","edits":[{"oldText":"a","newText":"b"},{"oldText":"c","newText":"d"}]}"#);
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[1], FileEdit { path: "a.txt".into(), old: "c".into(), new: "d".into() });
        let written = PiAdapter.edits("write", r#"{"path":"b.txt","content":"all"}"#);
        assert_eq!(written, [FileEdit { path: "b.txt".into(), old: String::new(), new: "all".into() }]);
        assert_eq!(PiAdapter.edits("bash", r#"{"command":"ls"}"#), []);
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
        assert_eq!(PiAdapter.check(&agent), Readiness::Ready);
        std::fs::write(&program, "#!/bin/sh\necho '[]'\n").unwrap();
        assert_eq!(PiAdapter.check(&agent), Readiness::Unknown("Hub has no model to run on yet".into()));
        agent.path = dir.path().join("gone");
        assert!(matches!(PiAdapter.check(&agent), Readiness::Unknown(_)));
    }
}
