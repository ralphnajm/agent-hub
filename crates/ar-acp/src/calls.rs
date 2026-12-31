//! The agent's tool calls. ACP sends a call as a patch at a time, by its id;
//! the app shows it once, as soon as what it does is known, and its result
//! when it ends.
//!
//! Claude Code names its tools and gives their input as it always has.
//! Codex titles its calls instead: they get the names `ar-codex` gave them,
//! with an edit's changes in the same form, so the cards, the user's rules
//! and the changes read from an edit stay as they were.

use std::collections::HashMap;
use std::path::Path;

use agent_client_protocol_schema::MaybeUndefined;
use agent_client_protocol_schema::v2::{
    ContentBlock, Diff, DiffChangeOperation, SessionId, TerminalId, TerminalOutputChunk, TerminalUpdate,
    ToolCallContent, ToolCallId, ToolCallStatus, ToolCallUpdate, ToolKind as Kind,
};
use ar_agents::{Event, ToolCall, ToolKind};
use serde_json::{Value, json};

/// Claude Code's shell, and the name the app gives Codex's.
pub const BASH: &str = "Bash";
pub const SHELL: &str = "Shell";
/// Codex's file changes.
pub const EDIT: &str = "Edit";

/// What the id of a call that's no tool's starts with: Codex's own reviewer looking at one, which says
/// how that went itself.
const REVIEW: &str = "guardian_assessment:";

/// A tool call as its patches have made it so far.
#[derive(Debug, Clone, Default)]
struct Call {
    name: Option<String>,
    title: Option<String>,
    kind: Option<Kind>,
    status: Option<ToolCallStatus>,
    input: Option<Value>,
    output: Option<Value>,
    content: Vec<ToolCallContent>,
    patches: usize,
    /// The subagent's session it was made in, when it isn't the agent's own.
    child: Option<SessionId>,
    shown: bool,
    /// The input its card has.
    said: Option<Value>,
    ended: bool,
}

/// The output of a terminal the agent shows.
#[derive(Debug, Default)]
struct Output {
    bytes: Vec<u8>,
    failed: bool,
}

/// Sets `field` to what a patch says of it: a value, nothing, or no word.
fn patch<T>(field: &mut Option<T>, value: MaybeUndefined<T>) {
    if !value.is_undefined() {
        *field = value.take();
    }
}

impl Call {
    fn merge(&mut self, update: ToolCallUpdate, child: Option<&SessionId>) {
        patch(&mut self.name, update.name);
        patch(&mut self.title, update.title);
        patch(&mut self.kind, update.kind);
        patch(&mut self.status, update.status);
        patch(&mut self.input, update.raw_input);
        patch(&mut self.output, update.raw_output);
        if !update.content.is_undefined() {
            self.content = update.content.take().unwrap_or_default();
        }
        self.patches += 1;
        self.child = self.child.take().or_else(|| child.cloned());
    }
}

/// The calls of a session, its subagents' too.
#[derive(Debug)]
pub struct Calls {
    /// Whether the agent names its tools; else they're named by what they do.
    named: bool,
    calls: HashMap<ToolCallId, Call>,
    terminals: HashMap<TerminalId, Output>,
}

/// What a call is, in the app's words.
#[derive(Debug, Clone, PartialEq)]
pub struct Named {
    /// The tool as the agent names it, before a call through the gateway is taken for the tool it reaches.
    pub raw: String,
    pub name: String,
    pub label: String,
    pub server: Option<String>,
    pub kind: ToolKind,
    pub summary: String,
    pub input: Value,
}

impl Calls {
    pub fn new(named: bool) -> Self {
        Self { named, calls: HashMap::new(), terminals: HashMap::new() }
    }

    /// Takes in a patch of a call, made in the subagent's session `child` if
    /// it's one's; returns what there's to show of it now.
    pub fn update(&mut self, update: ToolCallUpdate, child: Option<&SessionId>) -> Vec<Event> {
        let id = update.tool_call_id.clone();
        if id.0.starts_with(REVIEW) {
            return Vec::new();
        }
        let call = self.calls.entry(id.clone()).or_default();
        if call.ended {
            return Vec::new();
        }
        call.merge(update, child);
        let mut events = Vec::new();
        let ended =
            matches!(call.status, Some(ToolCallStatus::Completed | ToolCallStatus::Failed | ToolCallStatus::Cancelled));
        // A call can be announced before its input has come: that waits for the next patch.
        let begun = !matches!(call.status, None | Some(ToolCallStatus::Pending));
        let known = call.input.as_ref().is_some_and(|input| call.patches > 1 || input != &json!({}));
        if begun || known {
            events.extend(self.show(&id));
        }
        if ended {
            // Its subagents' worktrees are their own.
            let tool = self.calls[&id].name.clone().filter(|_| self.named && self.child_of(&id).is_none());
            let result = self.end(&id);
            let moved = tool.and_then(|tool| moved(&tool, &result));
            events.push(result);
            events.extend(moved);
        }
        events
    }

    /// The call `update` asks about, which can say less than was said before:
    /// Codex names only the id of an MCP tool's call. Returns what it is, and
    /// its card if it had none.
    pub fn asked(&mut self, update: ToolCallUpdate, child: Option<&SessionId>) -> (Named, Option<Event>) {
        let id = update.tool_call_id.clone();
        // What's asked can be more than the call: reaching a host from a command. The call stays as it was.
        let mut call = self.calls.get(&id).cloned().unwrap_or_default();
        let reported = call.patches > 0;
        call.merge(update, child);
        let asked = named(&call, self.named);
        if !reported && !id.0.is_empty() {
            self.calls.insert(id.clone(), call);
        }
        (asked, self.show(&id))
    }

    /// Whether the call `id` has its card.
    pub fn is_shown(&self, id: &str) -> bool {
        self.calls.get(&ToolCallId::from(id.to_owned())).is_some_and(|call| call.shown)
    }

    /// The call `id` ended with what's known of it elsewhere: nothing more of it shows.
    pub fn ended(&mut self, id: &str) {
        let call = self.calls.entry(ToolCallId::from(id.to_owned())).or_default();
        *call = Call { shown: true, ended: true, ..Call::default() };
    }

    /// The call's card, the first time, and again as more of its input comes: Claude Code's is told a
    /// field at a time, as the model writes it.
    fn show(&mut self, id: &ToolCallId) -> Option<Event> {
        let call = self.calls.get_mut(id)?;
        let named = named(call, self.named);
        if std::mem::replace(&mut call.shown, true) && call.said.as_ref().is_none_or(|said| *said == named.input) {
            return None;
        }
        call.said = Some(named.input.clone());
        Some(Event::ToolCall(ToolCall {
            id: id.0.to_string(),
            name: named.name,
            label: named.label,
            server: named.server,
            kind: named.kind,
            summary: named.summary,
            input: named.input.to_string(),
        }))
    }

    /// The result of the call that ended. Only that it did is kept.
    fn end(&mut self, id: &ToolCallId) -> Event {
        let terminals: Vec<TerminalId> = self.calls[id]
            .content
            .iter()
            .filter_map(|content| match content {
                ToolCallContent::Terminal(terminal) => Some(terminal.terminal_id.clone()),
                _ => None,
            })
            .collect();
        let outputs: Vec<Output> = terminals.iter().filter_map(|id| self.terminals.remove(id)).collect();
        let call = self.calls.entry(id.clone()).or_default();
        let failed = !matches!(call.status, Some(ToolCallStatus::Completed)) || outputs.iter().any(|out| out.failed);
        let output = if outputs.iter().any(|out| !out.bytes.is_empty()) {
            let texts: Vec<_> = outputs.iter().map(|out| String::from_utf8_lossy(&out.bytes)).collect();
            texts.join("\n").replace("\r\n", "\n")
        } else {
            call.output.as_ref().and_then(result_text).unwrap_or_else(|| content_text(&call.content))
        };
        *call = Call { shown: true, ended: true, child: call.child.take(), ..Call::default() };
        Event::ToolResult { id: id.0.to_string(), output, is_error: failed }
    }

    pub fn terminal(&mut self, update: TerminalUpdate) {
        let output = self.terminals.entry(update.terminal_id).or_default();
        if let Some(whole) = update.output.value() {
            output.bytes = decode(&whole.data);
        }
        if let Some(exit) = update.exit_status.value() {
            output.failed = exit.exit_code.is_some_and(|code| code != 0) || exit.signal.is_some();
        }
    }

    pub fn terminal_output(&mut self, chunk: &TerminalOutputChunk) {
        self.terminals.entry(chunk.terminal_id.clone()).or_default().bytes.extend(decode(&chunk.data));
    }

    /// Forgets the output of terminals no running call shows, such as those of commands in the background.
    pub fn settle(&mut self) {
        let shown: Vec<TerminalId> = self
            .calls
            .values()
            .flat_map(|call| &call.content)
            .filter_map(|content| match content {
                ToolCallContent::Terminal(terminal) => Some(terminal.terminal_id.clone()),
                _ => None,
            })
            .collect();
        self.terminals.retain(|id, _| shown.contains(id));
    }

    /// The subagent's session the call `id` was made in.
    pub fn child_of(&self, id: &ToolCallId) -> Option<&SessionId> {
        self.calls.get(id)?.child.as_ref()
    }
}

/// Where Claude Code went with `result` of its `tool`, when that's one that enters or leaves a worktree.
fn moved(tool: &str, result: &Event) -> Option<Event> {
    let Event::ToolResult { output, is_error: false, .. } = result else { return None };
    match tool {
        "EnterWorktree" => {
            let edges = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '[' | ']');
            let words = output.split(edges).map(|word| Path::new(word.trim_end_matches(['.', ',', ':', ';'])));
            let folder = words.filter(|word| word.is_absolute()).find(|path| path.is_dir())?;
            Some(Event::WorkspaceChanged { folder: Some(folder.to_path_buf()) })
        }
        "ExitWorktree" => Some(Event::WorkspaceChanged { folder: None }),
        _ => None,
    }
}

fn decode(data: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default()
}

/// The MCP server, tool and arguments of a call: by its name, or by Codex's
/// title for it (`agent-hub: task_get`), which its input spells out.
fn mcp_tool(call: &Call) -> Option<(String, String, Value)> {
    let input = call.input.clone().unwrap_or_else(|| json!({}));
    if let Some((server, tool)) = call.name.as_deref().and_then(|name| name.strip_prefix("mcp__")?.split_once("__")) {
        return Some((server.to_owned(), tool.to_owned(), input));
    }
    let (server, tool) = (input.get("server")?.as_str()?, input.get("tool")?.as_str()?);
    if call.title.as_deref() != Some(&format!("{server}: {tool}")) {
        return None;
    }
    Some((server.to_owned(), tool.to_owned(), input.get("arguments").cloned().unwrap_or_else(|| json!({}))))
}

/// What `call` is, on an agent that names its tools (`by_name`) or not.
fn named(call: &Call, by_name: bool) -> Named {
    if let Some((server, tool, input)) = mcp_tool(call) {
        let raw = format!("mcp__{server}__{tool}");
        // A call through the app's gateway is the call of the tool it reaches.
        let (server, tool, input) = match ar_agents::mcp::proxied(&server, &tool, &input) {
            Some(reached) => (server_name(&reached.server), reached.tool, reached.arguments),
            None => (server, tool, input),
        };
        return Named {
            raw,
            name: format!("mcp__{server}__{tool}"),
            label: tool,
            server: Some(server),
            kind: ToolKind::Other,
            summary: first_line(&compact(&input)),
            input,
        };
    }
    let title = call.title.clone().unwrap_or_default();
    let mut input = call.input.clone().unwrap_or_else(|| json!({}));
    let given = call.name.clone().filter(|_| by_name);
    let name = given.unwrap_or_else(|| match call.kind {
        // The host a sandboxed command wants to reach, which isn't leave to run the command.
        Some(Kind::Execute) if input.get("url").is_some() => "Network".to_owned(),
        Some(Kind::Execute) => {
            // Its input wraps the command in a shell; the title has it alone.
            input = json!({ "command": title });
            SHELL.to_owned()
        }
        Some(Kind::Edit | Kind::Delete | Kind::Move) => {
            input = json!({ "changes": changes(&call.content) });
            EDIT.to_owned()
        }
        Some(Kind::Search) if input.get("query").is_some() => "WebSearch".to_owned(),
        Some(Kind::Search) => "Search".to_owned(),
        Some(Kind::Read) => "Read".to_owned(),
        _ => call.name.clone().or_else(|| call.title.clone()).unwrap_or_else(|| "Tool".to_owned()),
    });
    let kind = match (name.as_str(), &call.kind) {
        ("Agent" | "Task", _) => ToolKind::Delegate,
        ("Skill", _) => ToolKind::Skill,
        ("WebSearch" | "ToolSearch", _) | (_, Some(Kind::Search)) => ToolKind::Search,
        (_, Some(Kind::Read | Kind::Fetch)) => ToolKind::Read,
        (_, Some(Kind::Edit | Kind::Delete | Kind::Move)) => ToolKind::Edit,
        (_, Some(Kind::Execute)) => ToolKind::Run,
        _ => ToolKind::Other,
    };
    let summary = first_line(&summary(&input, &title));
    Named { raw: name.clone(), label: name.clone(), name, server: None, kind, summary, input }
}

/// A server's name as agents have it in a tool's name.
fn server_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// A call in a line: its command, file or question, or else its title.
fn summary(input: &Value, title: &str) -> String {
    const KEYS: [&str; 8] =
        ["command", "file_path", "notebook_path", "pattern", "url", "query", "description", "skill"];
    if let Some(question) = input.pointer("/questions/0/question").and_then(Value::as_str) {
        return question.to_owned();
    }
    if let Some(changes) = input.get("changes").and_then(Value::as_array).filter(|changes| !changes.is_empty()) {
        return changes.iter().filter_map(|change| change["path"].as_str()).collect::<Vec<_>>().join(", ");
    }
    let said = KEYS.iter().find_map(|key| input.get(key).and_then(Value::as_str));
    said.unwrap_or(title).to_owned()
}

/// The changes to files in `content`, as Codex reports them itself: an added
/// or deleted file's whole text, or the hunks of a change.
fn changes(content: &[ToolCallContent]) -> Vec<Value> {
    let diffs = content.iter().filter_map(|content| match content {
        ToolCallContent::Diff(diff) => Some(diff),
        _ => None,
    });
    diffs.flat_map(|diff| changes_of(diff)).collect()
}

fn changes_of(diff: &Diff) -> Vec<Value> {
    let text = diff.patch.as_ref().map_or("", |patch| patch.text.as_str());
    // A patch of several files has a part for each, in their order.
    let starts: Vec<usize> =
        text.match_indices("diff --git ").map(|(at, _)| at).filter(|at| line_start(text, *at)).collect();
    let part = |index: usize| {
        let Some(start) = starts.get(index) else { return "" };
        &text[*start..starts.get(index + 1).copied().unwrap_or(text.len())]
    };
    diff.changes
        .iter()
        .enumerate()
        .filter_map(|(index, change)| {
            let text = part(index);
            let hunks = text.find("\n@@").map_or("", |at| &text[at + 1..]);
            let (path, kind, diff) = match &change.operation {
                DiffChangeOperation::Add(add) => (&add.path, "add", side(hunks, '+')),
                DiffChangeOperation::Delete(delete) => (&delete.path, "delete", side(hunks, '-')),
                DiffChangeOperation::Modify(modify) => (&modify.path, "update", hunks.to_owned()),
                DiffChangeOperation::Move(pair) | DiffChangeOperation::Copy(pair) => {
                    (&pair.path, "update", hunks.to_owned())
                }
                _ => return None,
            };
            Some(json!({"path": path.0.display().to_string(), "kind": {"type": kind}, "diff": diff}))
        })
        .collect()
}

fn line_start(text: &str, at: usize) -> bool {
    at == 0 || text.as_bytes()[at - 1] == b'\n'
}

/// The lines of `hunks` that `sign` marks, without it: a whole file's text.
fn side(hunks: &str, sign: char) -> String {
    let mut text = String::new();
    for line in hunks.lines() {
        if let Some(line) = line.strip_prefix(sign) {
            text.push_str(line);
            text.push('\n');
        }
    }
    if hunks.lines().any(|line| line.starts_with("\\ No newline")) {
        text.pop();
    }
    text
}

/// The text of a tool's raw output: a plain one, an MCP result's blocks, or its error.
fn result_text(output: &Value) -> Option<String> {
    if let Some(text) = output.as_str() {
        return Some(text.to_owned());
    }
    if let Some(error) = output.get("error").filter(|error| !error.is_null()) {
        return Some(error.get("message").and_then(Value::as_str).map_or_else(|| compact(error), str::to_owned));
    }
    let blocks = output.as_array().or_else(|| output.pointer("/result/content")?.as_array())?;
    let texts: Vec<_> = blocks.iter().filter_map(|block| block.get("text")?.as_str()).collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

fn content_text(content: &[ToolCallContent]) -> String {
    let texts = content.iter().filter_map(|content| match content {
        ToolCallContent::Content(content) => text(&content.content),
        _ => None,
    });
    texts.collect::<String>().trim_end().to_owned()
}

/// The text of `block`, if it's one of text.
pub fn text(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::Text(text) => Some(&text.text),
        _ => None,
    }
}

pub fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() > 200 || text.lines().nth(1).is_some() {
        format!("{}…", line.chars().take(200).collect::<String>())
    } else {
        line.to_owned()
    }
}

fn compact(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Object(map) if map.is_empty() => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(json: Value) -> Named {
        let mut calls = Calls::new(false);
        calls.asked(serde_json::from_value(json).unwrap(), None).0
    }

    #[test]
    fn a_call_through_the_gateway_is_the_tool_it_reaches() {
        let input = json!({"server": "gateway", "tool": "tool_call",
            "arguments": {"server": "my mail", "tool": "send", "arguments": {"to": "ada"}}});
        let named =
            call(json!({"toolCallId": "1", "kind": "execute", "title": "gateway: tool_call", "rawInput": input}));
        assert_eq!((named.raw.as_str(), named.name.as_str()), ("mcp__gateway__tool_call", "mcp__my_mail__send"));
        assert_eq!((named.server.as_deref(), named.input), (Some("my mail").map(|_| "my_mail"), json!({"to": "ada"})));
    }

    #[test]
    fn the_app_follows_the_agent_into_a_worktree_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut calls = Calls::new(true);
        let mut call = |name: &str, text: &str| {
            let update = json!({"toolCallId": name, "name": name, "title": name, "status": "completed", "rawInput": {},
                "rawOutput": text});
            let mut events = calls.update(serde_json::from_value(update).unwrap(), None);
            events.split_off(2)
        };
        let entered = call("EnterWorktree", &format!("Created worktree at {} on branch fix.", dir.path().display()));
        assert_eq!(entered, [Event::WorkspaceChanged { folder: Some(dir.path().to_path_buf()) }]);
        assert_eq!(call("Bash", &dir.path().display().to_string()), []);
        assert_eq!(call("ExitWorktree", "Back"), [Event::WorkspaceChanged { folder: None }]);
    }

    #[test]
    fn a_card_is_told_again_as_more_of_its_input_comes() {
        let mut calls = Calls::new(true);
        let mut tell = |input: Value, status: &str| -> Vec<Value> {
            let update =
                json!({"toolCallId": "1", "name": "Edit", "kind": "edit", "status": status, "rawInput": input});
            let shown = calls.update(serde_json::from_value(update).unwrap(), None);
            let input = |event| match event {
                Event::ToolCall(call) => Some(serde_json::from_str(&call.input).unwrap()),
                _ => None,
            };
            shown.into_iter().filter_map(input).collect()
        };
        let whole = json!({"file_path": "a.rs", "old_string": "a", "new_string": "b"});
        assert_eq!(tell(json!({}), "pending"), [] as [Value; 0]);
        assert_eq!(tell(json!({"file_path": "a.rs"}), "pending"), [json!({"file_path": "a.rs"})]);
        assert_eq!(tell(whole.clone(), "pending"), std::slice::from_ref(&whole));
        assert_eq!(tell(whole, "completed"), [] as [Value; 0]);
    }

    #[test]
    fn codexs_review_of_a_call_is_no_call() {
        let mut calls = Calls::new(false);
        let review = json!({"toolCallId": "guardian_assessment:1", "kind": "think", "title": "Guardian Review",
            "status": "in_progress"});
        assert_eq!(calls.update(serde_json::from_value(review).unwrap(), None), []);
    }

    #[test]
    fn a_command_that_reads_like_an_mcp_title_is_still_a_command() {
        let named = call(json!({"toolCallId": "1", "kind": "execute", "title": "agent-hub: echo",
            "rawInput": {"command": "/bin/bash -lc 'agent-hub: echo'", "cwd": "/"}}));
        assert_eq!((named.name.as_str(), named.input), (SHELL, json!({"command": "agent-hub: echo"})));
        // Reaching a host is asked about by itself: a rule for the command doesn't cover it.
        let named = call(json!({"toolCallId": "2", "kind": "execute", "title": "https network access to docs.rs",
            "rawInput": {"command": "curl https://docs.rs", "url": "https://docs.rs"}}));
        assert_eq!(named.name, "Network");
    }

    #[test]
    fn a_patch_of_several_files_is_read_a_file_at_a_time() {
        let text = "diff --git /a /a\nnew file mode 100644\n--- /dev/null\n+++ /a\n@@ -0,0 +1,2 @@\n+one\n+two\n\\ No newline at end of file\n\
            diff --git /b /c\nrename from /b\nrename to /c\n--- /b\n+++ /c\n@@ -1 +1 @@\n-old\n+new\n\
            diff --git /d /d\ndeleted file mode 100644\n--- /d\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n";
        let diff = serde_json::from_value(json!({
            "changes": [{"operation": "add", "path": "/a"}, {"operation": "move", "oldPath": "/b", "path": "/c"},
                {"operation": "delete", "path": "/d"}],
            "patch": {"format": "git_patch", "text": text},
        }));
        assert_eq!(
            changes_of(&diff.unwrap()),
            [
                json!({"path": "/a", "kind": {"type": "add"}, "diff": "one\ntwo"}),
                json!({"path": "/c", "kind": {"type": "update"}, "diff": "@@ -1 +1 @@\n-old\n+new\n"}),
                json!({"path": "/d", "kind": {"type": "delete"}, "diff": "gone\n"}),
            ]
        );
    }
}
