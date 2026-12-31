//! The process tools: agents and bots start long-running commands (dev
//! servers, watchers, a local stack) through Agent Hub, which owns them
//! (`ar_store::processes`), rather than as background shell jobs the user
//! can't see or stop. The calls read here are carried out by the app; the
//! answers are written here.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};

use ar_store::processes::{Process, Status, Stopped, short_duration};

/// The tools' names.
pub const TOOLS: [&str; 4] = ["process_start", "process_list", "process_logs", "process_stop"];

/// How many lines of its output a background command's end comes with.
pub const ENDED_LINES: usize = 20;

/// A command to run in the background, telling its thread when it ends.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Background {
    pub command: String,
    /// The shell to run it in, its program and arguments.
    #[serde(default)]
    pub shell: Vec<String>,
}

/// What the call of `ar_agents::BACKGROUND_COMMAND` answers once `process` is asked for.
pub fn in_background(process: &Process) -> String {
    let id = &process.id;
    format!(
        "Running in the background as {id}. You're told when it ends, so there's no need to wait for it or to check: \
         end your turn if there's nothing else to do. process_logs shows its output and process_stop stops it."
    )
}

/// What whoever left `process` in the background is told now that it ended,
/// with the last `lines` of its output.
pub fn ended(process: &Process, lines: &[String]) -> String {
    let Process { id, command, .. } = process;
    let outcome = process.outcome().unwrap_or_default();
    let after = short_duration(process.uptime(process.ended.unwrap_or(process.started)));
    let mut text = format!("Your background command {id} ended: {outcome}, after {after}.\n\n```\n{command}\n```");
    if matches!(process.stopped, Some(Stopped::AppQuit)) {
        text.push_str("\n\nAgent Hub doesn't run it again by itself.");
    }
    if lines.is_empty() {
        text.push_str("\n\nIt wrote nothing.");
    } else {
        let _ = write!(text, "\n\nThe last lines of its output:\n\n```\n{}\n```", lines.join("\n"));
    }
    text
}

/// The most of its output a command's result comes with, as `bash` gives it.
pub const RESULT_LINES: usize = 2000;
pub const RESULT_BYTES: usize = 50 * 1024;

/// What a bot is told when `process`, a command that outlived the call that started it, ended:
/// with `lines`, the last of what it wrote since, and where it's all kept (`log`) if they were `cut`.
pub fn result(process: &Process, lines: &[String], cut: bool, log: &Path) -> String {
    let Process { id, command, .. } = process;
    let outcome = match &process.stopped {
        Some(Stopped::Asked { who }) if who == "operator" => "Stopped by the user".to_owned(),
        _ => process.outcome().unwrap_or_default(),
    };
    let after = short_duration(process.uptime(process.ended.unwrap_or(process.started)));
    let mut text = format!("Your command {id} ended: {outcome}, after {after}.\n\n```\n{command}\n```");
    if matches!(process.stopped, Some(Stopped::AppQuit)) {
        text.push_str("\n\nAgent Hub doesn't run it again by itself.");
    }
    if lines.is_empty() {
        text.push_str("\n\nIt wrote nothing more.");
        return text;
    }
    let _ = write!(text, "\n\nWhat it wrote since:\n\n```\n{}\n```", lines.join("\n"));
    if cut {
        let _ = write!(text, "\n\n[Only its last {} lines. Full output: {}]", lines.len(), log.display());
    }
    text
}

/// How many lines `process_logs` gives by default, and at most.
const LINES: usize = 100;
const MOST_LINES: usize = 2000;

/// A process tool's call, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Start {
        command: String,
        /// Relative to the caller's folder, or absolute; the caller's folder when left out.
        folder: Option<String>,
        name: Option<String>,
        env: Vec<(String, String)>,
        /// Whether the caller is told when it ends.
        wake: bool,
    },
    List {
        all: bool,
    },
    Logs {
        id: String,
        lines: usize,
        cursor: Option<u64>,
    },
    Stop {
        id: String,
    },
}

/// Reads the call of process tool `tool` with `arguments`.
pub fn parse(tool: &str, arguments: &Value) -> Result<Call> {
    let text = |key: &str| arguments.get(key).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
    let id = || text("id").map(str::to_owned).context("id is missing: a process's id, such as p3");
    match tool {
        "process_start" => {
            let mut env: Vec<(String, String)> = match arguments.get("env") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Object(variables)) => variables
                    .iter()
                    .map(|(name, value)| {
                        let value = match value {
                            Value::String(text) => text.clone(),
                            Value::Number(_) | Value::Bool(_) => value.to_string(),
                            _ => bail!("env's {name} isn't a string"),
                        };
                        Ok((name.clone(), value))
                    })
                    .collect::<Result<_>>()?,
                Some(_) => bail!("env is an object of variable names and their values"),
            };
            // By name, whatever order the JSON map keeps.
            env.sort();
            Ok(Call::Start {
                command: text("command").context("command is missing")?.to_owned(),
                folder: text("folder").map(str::to_owned),
                name: text("name").map(str::to_owned),
                env,
                wake: match arguments.get("wake") {
                    None | Some(Value::Null) => false,
                    Some(wake) => wake.as_bool().context("wake is true or false")?,
                },
            })
        }
        "process_list" => Ok(Call::List { all: arguments.get("all").and_then(Value::as_bool).unwrap_or(false) }),
        "process_logs" => {
            let lines = arguments
                .get("lines")
                .and_then(Value::as_u64)
                .map_or(LINES, |lines| usize::try_from(lines).unwrap_or(MOST_LINES).clamp(1, MOST_LINES));
            Ok(Call::Logs { id: id()?, lines, cursor: arguments.get("cursor").and_then(Value::as_u64) })
        }
        "process_stop" => Ok(Call::Stop { id: id()? }),
        other => Err(anyhow!("Unknown tool {other}")),
    }
}

/// The folder a start names, from the caller's `folder`: there when it
/// leaves it out, else relative to it or absolute; it must exist.
pub fn folder_of(asked: Option<&str>, caller: &Path) -> Result<std::path::PathBuf> {
    let folder = asked.map_or_else(|| caller.to_path_buf(), |asked| caller.join(asked));
    if !folder.is_dir() {
        bail!("There's no folder {}", folder.display());
    }
    Ok(ar_repo::canonical(&folder).unwrap_or(folder))
}

/// What `process_start` answers once process `process` is asked for.
pub fn started(process: &Process) -> String {
    if process.wake.is_some() {
        return in_background(process);
    }
    format!(
        "Started {id} ({command}) in {folder}. Agent Hub runs it in a terminal of its own and shows it to the user \
         beside this conversation; it runs until it's stopped (process_stop), this thread is done, or Agent Hub \
         quits. Read its output, and the local address it shows, with process_logs {id}.",
        id = process.id,
        command = process.command,
        folder = process.folder.display(),
    )
}

/// What `process_list` answers: `processes` at `now`, a few lines each;
/// `threads` says each one's thread when they're everyone's.
pub fn list(processes: &[Process], now: i64, threads: bool) -> String {
    if processes.is_empty() {
        return if threads {
            "No processes have been started through Agent Hub.".to_owned()
        } else {
            "This thread hasn't started any processes. Start one with process_start.".to_owned()
        };
    }
    let mut text = String::new();
    for process in processes {
        let _ = writeln!(text, "{}", summary(process, now));
        if process.name.is_some() {
            let _ = writeln!(text, "  command: {}", process.command);
        }
        let _ = writeln!(text, "  folder: {}", process.folder.display());
        if threads {
            let _ = writeln!(text, "  thread: {}", process.thread);
        }
    }
    text.trim_end().to_owned()
}

/// One line about `process` at `now`: its id, what it is, where it stands and its address.
fn summary(process: &Process, now: i64) -> String {
    let mut line = format!("{} {}: {}", process.id, process.label(), process.state(now));
    if let Some(url) = process.url.as_deref().filter(|_| process.status == Status::Running) {
        let _ = write!(line, ", at {url}");
    }
    line
}

/// What `process_logs` answers: where `process` stands at `now`, then the
/// lines `read` of its log.
pub fn logs(process: &Process, read: &ar_pty::log::Read, now: i64) -> String {
    let mut text = summary(process, now);
    let _ = write!(text, "\nCommand: {}", process.command);
    let more = if read.more { "; there's more after it already" } else { "" };
    let _ = write!(text, "\nCursor: {} (pass it as cursor to read what comes after{more})\n", read.cursor);
    if read.lines.is_empty() {
        text.push_str("\n(no output)");
    }
    for line in &read.lines {
        text.push('\n');
        text.push_str(line.trim_end());
    }
    text
}

/// The tools, as `tools/list` lists them.
pub fn definitions() -> Vec<Value> {
    let id = json!({ "type": "string", "description": "The process's id, such as p3." });
    vec![
        json!({
            "name": "process_start",
            "description": "Starts a command that keeps running after your turn, such as a dev server, a file watcher or a local stack (docker compose up), as a process Agent Hub owns: it runs in a terminal of its own, the user sees it beside this conversation with its output and the local address it shows, and can open, stop or restart it. Use it, not a background shell job (&, nohup, a background Bash), for anything that should outlive your turn; run commands that finish soon as usual. It's stopped when this thread is done or deleted, and when Agent Hub quits. For a command that ends by itself but takes too long to wait for (a build, a full test run, a deploy), set wake: you get a message when it ends, with its last lines, so end your turn instead of waiting or checking on it. Answers with its id (such as p3); read its output, and whether it started, with process_logs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "The shell command line to run, as in a terminal, such as npm run dev." },
                    "folder": { "type": "string", "description": "Where to run it: absolute, or relative to the folder you work in. The folder you work in when left out." },
                    "name": { "type": "string", "description": "A short name for it the user sees, such as web or api. Its command when left out." },
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Environment variables to set for it, such as {\"PORT\": \"3001\"}, over Agent Hub's own environment. Not for secrets: they're kept with the process." },
                    "wake": { "type": "boolean", "description": "Whether you get a message when it ends, once, with how it ended and its last lines, also if someone stops it or Agent Hub quits. For a command that ends by itself; leave it out for a server or watcher. Leave it out too if your own shell tool can run a command in the background and tell you when it ends." },
                },
                "required": ["command"],
            },
        }),
        json!({
            "name": "process_list",
            "description": "Lists the processes started through Agent Hub: this thread's, or every thread's with all. Each with its id, name, where it stands (starting, running and for how long, stopping, exited with its code, stopped, failed), the local address it showed, its command and folder. Use it to find a server already running before starting another.",
            "inputSchema": {
                "type": "object",
                "properties": { "all": { "type": "boolean", "description": "Every thread's processes, not only this thread's." } },
            },
            "annotations": { "readOnlyHint": true },
        }),
        json!({
            "name": "process_logs",
            "description": "A process's output, as plain text (colours and terminal codes taken out), with where it stands: its last lines, or what it wrote since cursor, which an earlier call gave, to follow it as it runs. Use it after process_start to see that it started and where it listens, and to check its errors.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": id,
                    "lines": { "type": "integer", "minimum": 1, "maximum": MOST_LINES, "description": "How many of its last lines; 100 when left out. Ignored with cursor." },
                    "cursor": { "type": "integer", "minimum": 0, "description": "Read only what it wrote after this point: the cursor an earlier process_logs answered with." },
                },
                "required": ["id"],
            },
            "annotations": { "readOnlyHint": true },
        }),
        json!({
            "name": "process_stop",
            "description": "Stops a process started with process_start: SIGTERM to it and everything it started, then SIGKILL to what's left after 5 seconds. Use it when you're done with a server or watcher, or to start it again changed. An agent stops its own thread's processes; a bot any. Its output stays readable with process_logs, and the user can restart it.",
            "inputSchema": { "type": "object", "properties": { "id": id }, "required": ["id"] },
            "annotations": { "destructiveHint": true },
        }),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn process() -> Process {
        serde_json::from_value(json!({
            "id": "p3", "thread": "a", "name": "web", "command": "npm run dev", "folder": "/work/app",
            "status": "running", "started": 100, "url": "http://localhost:3000", "run": 1,
        }))
        .unwrap()
    }

    #[test]
    fn a_commands_result_says_how_it_ended_and_what_it_wrote_since() {
        let ended: Process = serde_json::from_value(json!({
            "id": "p3", "thread": "a", "command": "make test", "folder": "/work", "status": "exited", "exit_code": 2,
            "started": 100, "ended": 280, "run": 1, "wake": { "seen": 7 },
        }))
        .unwrap();
        let log = Path::new("/logs/p3.log");
        assert_eq!(
            result(&ended, &["ok".into(), "failed".into()], false, log),
            "Your command p3 ended: Exited (2), after 3m.\n\n```\nmake test\n```\n\nWhat it wrote since:\n\n```\nok\nfailed\n```"
        );
        assert!(
            result(&ended, &["ok".into()], true, log).ends_with("[Only its last 1 lines. Full output: /logs/p3.log]")
        );
        let stopped = Process { stopped: Some(Stopped::Asked { who: "operator".into() }), ..ended.clone() };
        assert!(result(&stopped, &[], false, log).starts_with("Your command p3 ended: Stopped by the user, after 3m."));
        let quit = Process { stopped: Some(Stopped::AppQuit), ..ended };
        assert!(result(&quit, &[], false, log).ends_with("doesn't run it again by itself.\n\nIt wrote nothing more."));
    }

    #[test]
    fn reads_the_calls() {
        let start = parse(
            "process_start",
            &json!({ "command": " npm run dev ", "name": "web", "env": { "PORT": "3001", "DEBUG": true } }),
        )
        .unwrap();
        let env = vec![("DEBUG".to_owned(), "true".to_owned()), ("PORT".to_owned(), "3001".to_owned())];
        let expected =
            Call::Start { command: "npm run dev".into(), folder: None, name: Some("web".into()), env, wake: false };
        assert_eq!(start, expected);
        let wakes = parse("process_start", &json!({ "command": "make", "wake": true })).unwrap();
        assert!(matches!(wakes, Call::Start { wake: true, .. }));
        assert!(parse("process_start", &json!({ "command": "make", "wake": "yes" })).is_err());
        assert!(parse("process_start", &json!({})).is_err());
        assert!(parse("process_start", &json!({ "command": "x", "env": ["PORT=1"] })).is_err());
        assert_eq!(
            parse("process_logs", &json!({ "id": "p3", "lines": 5000 })).unwrap(),
            Call::Logs { id: "p3".into(), lines: MOST_LINES, cursor: None }
        );
        assert_eq!(parse("process_list", &json!({ "all": true })).unwrap(), Call::List { all: true });
        assert!(parse("process_stop", &json!({})).is_err());
    }

    #[test]
    fn a_start_runs_where_the_caller_works_or_where_it_says() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("web")).unwrap();
        let caller = ar_repo::canonical(dir.path()).unwrap();
        assert_eq!(folder_of(None, &caller).unwrap(), caller);
        assert_eq!(folder_of(Some("web"), &caller).unwrap(), caller.join("web"));
        assert!(folder_of(Some("missing"), &caller).is_err());
        assert_eq!(folder_of(Some(caller.to_str().unwrap()), &PathBuf::from("/elsewhere")).unwrap(), caller);
    }

    #[test]
    fn answers_say_where_each_stands() {
        let running = process();
        let listed = list(std::slice::from_ref(&running), 400, false);
        assert_eq!(
            listed,
            "p3 web: running for 5m, at http://localhost:3000\n  command: npm run dev\n  folder: /work/app"
        );
        let read = ar_pty::log::Read { lines: vec!["ready".into()], cursor: 42, more: false };
        let text = logs(&running, &read, 400);
        assert!(text.starts_with("p3 web: running for 5m, at http://localhost:3000\nCommand: npm run dev\nCursor: 42"));
        assert!(text.ends_with("\n\nready"));
        assert!(list(&[], 0, false).contains("hasn't started any"));
    }
}
