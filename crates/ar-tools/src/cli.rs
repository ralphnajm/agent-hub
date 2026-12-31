//! `agent-hub call` and `agent-hub notify`: what a bot's scripts, and its own shell, use to
//! reach the app without a turn or a tool call.
//!
//! - `agent-hub call <tool> ['<json>']` runs one of the bot's tools and prints its answer
//!   (`--json`: the raw result), exiting non-zero when the tool fails.
//! - `agent-hub call <server>.<tool> ['<json>']` calls a tool of one of the user's MCP servers,
//!   which the app makes (it holds the connections and the sign-ins).
//! - `agent-hub call --list` prints the tools and their input schemas, and the tools of every MCP
//!   server that's on.
//! - `agent-hub notify '<text>'` lands in the bot's next batch of notices, marked as from the
//!   script (`AGENT_HUB_RUN`'s name, or "a script").
//!
//! They read the bot's key from `AGENT_HUB_KEY` and the app's socket from `AGENT_HUB_APP_SOCKET`
//! (see [`crate::keys`]): the key is the identity, so the call runs as that bot. The key is never
//! printed.

use std::io::Write;
use std::path::PathBuf;

use serde_json::Value;

use crate::ipc::App;
use crate::keys::{KEY_VARIABLE, Key, RUN_VARIABLE, SOCKET_VARIABLE};
use crate::mcp::{self, AppHost, Host};
use crate::tasks::ToolRole;
use crate::{bot_delete, cards};

/// The tool failed, or the server or the app couldn't be reached.
pub const FAILED: u8 = 1;
/// The command was used wrongly, or its environment is missing.
pub const USAGE: u8 = 2;
/// The app refused: the bot is paused or over its limit, or the key isn't valid.
pub const REFUSED: u8 = 3;

const HELP: &str = "\
Usage:
  agent-hub call <tool> ['<json arguments>'] [--json]   run one of your tools
  agent-hub call <server>.<tool> ['<json>'] [--json]    call a tool of one of the user's MCP servers
  agent-hub call --list                                 list the tools and their schemas, and the
                                                        tools of every MCP server that's on
  agent-hub notify '<text>'                             leave a note for your next batch of notices

Needs AGENT_HUB_KEY and AGENT_HUB_APP_SOCKET, which Agent Hub gives your sessions and scripts.
Exit codes: 0 done; 1 failed (the tool, the server or the app); 2 used wrongly; 3 refused (your bot is
paused or over its limit, or the key isn't valid).";

/// Runs `agent-hub call` or `agent-hub notify` (`args` are what follows the program's name) against
/// the app the environment names; the exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    run_with(
        args,
        &|name| std::env::var(name).ok(),
        |socket, key| AppHost { app: socket.map(App::Socket), thread: String::new(), key },
        out,
        err,
    )
}

/// [`run`], reading variables with `env` and reaching the app through the host `host` makes of the
/// socket and key.
pub fn run_with<H: Host>(
    args: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    host: impl FnOnce(Option<PathBuf>, Option<Key>) -> H,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let say = |stream: &mut dyn Write, text: &str| {
        let _ = writeln!(stream, "{}", text.trim_end());
    };
    let Some((command, rest)) = args.split_first() else {
        say(err, HELP);
        return USAGE;
    };
    let (mut json, mut list, mut words) = (false, false, Vec::new());
    for arg in rest {
        match arg.as_str() {
            "--json" if command == "call" => json = true,
            "--list" if command == "call" => list = true,
            "--help" | "-h" => {
                say(out, HELP);
                return 0;
            }
            _ => words.push(arg.clone()),
        }
    }
    let non_empty = |name: &str| env(name).filter(|value| !value.trim().is_empty());
    if command == "call" && list {
        // The app refuses a bot's key these.
        let tools = mcp::definitions(ToolRole::Bot);
        for tool in tools
            .as_array()
            .into_iter()
            .flatten()
            .filter(|tool| ![bot_delete::TOOL, cards::TOOL].iter().any(|refused| tool["name"] == *refused))
        {
            say(out, tool["name"].as_str().unwrap_or_default());
            say(out, &format!("  {}", tool["description"].as_str().unwrap_or_default()));
            say(out, &format!("  input: {}", tool["inputSchema"]));
        }
        // The app lists the MCP servers' tools, if it can be asked.
        if let (Some(key), Some(socket)) = (non_empty(KEY_VARIABLE), non_empty(SOCKET_VARIABLE)) {
            let host = host(Some(PathBuf::from(socket)), Some(Key::new(key)));
            match host.mcp_tools() {
                Ok(listed) => list_external(&listed, out),
                Err(problem) => say(err, &format!("agent-hub: the external tools couldn't be listed: {problem:#}")),
            }
        }
        return 0;
    }
    let (Some(key), Some(socket)) = (non_empty(KEY_VARIABLE), non_empty(SOCKET_VARIABLE)) else {
        say(
            err,
            &format!(
                "agent-hub: {KEY_VARIABLE} and {SOCKET_VARIABLE} aren't set: run this from your bot's shell or a script it runs"
            ),
        );
        return USAGE;
    };
    let host = host(Some(PathBuf::from(socket)), Some(Key::new(key)));
    match command.as_str() {
        "call" => {
            let Some((tool, arguments)) = words.split_first() else {
                say(err, "agent-hub: which tool? (agent-hub call --list shows them)");
                return USAGE;
            };
            let arguments = match arguments {
                [] => Value::Object(serde_json::Map::new()),
                [json] => match serde_json::from_str::<Value>(json) {
                    Ok(value) if value.is_object() => value,
                    Ok(_) => {
                        say(err, "agent-hub: the arguments must be a JSON object");
                        return USAGE;
                    }
                    Err(problem) => {
                        say(err, &format!("agent-hub: the arguments aren't JSON: {problem}"));
                        return USAGE;
                    }
                },
                _ => {
                    say(err, "agent-hub: give the arguments as one JSON argument");
                    return USAGE;
                }
            };
            if let Some((server, name)) = tool.split_once('.') {
                if server == mcp::SERVER_NAME {
                    say(
                        err,
                        &format!("agent-hub: {name} is one of your own tools: call it as `agent-hub call {name}`"),
                    );
                    return USAGE;
                }
                return call_external(
                    &host,
                    server,
                    name,
                    arguments,
                    non_empty(RUN_VARIABLE).as_deref(),
                    json,
                    out,
                    err,
                );
            }
            let workspace = std::env::current_dir().unwrap_or_default();
            let outcome = mcp::call(host, workspace, ToolRole::Bot, tool, &arguments);
            let shown = if json { outcome.raw.to_string() } else { outcome.text };
            if outcome.is_error {
                say(err, &shown);
                return if outcome.refused { REFUSED } else { FAILED };
            }
            say(out, &shown);
            0
        }
        "notify" => {
            let text = words.join(" ");
            if text.trim().is_empty() {
                say(err, "agent-hub: what should the note say?");
                return USAGE;
            }
            match host.notify(&text, non_empty(RUN_VARIABLE).as_deref()) {
                Ok(answer) => {
                    say(out, &answer);
                    0
                }
                Err(problem) => {
                    say(err, &format!("agent-hub: {problem:#}"));
                    exit_for(&problem)
                }
            }
        }
        _ => {
            say(err, HELP);
            USAGE
        }
    }
}

/// The exit code for an error: refused, or failed.
fn exit_for(problem: &anyhow::Error) -> u8 {
    if problem.downcast_ref::<crate::ipc::Refused>().is_some() { REFUSED } else { FAILED }
}

/// Calls `tool` of the MCP server `server` through the app, as the bot.
#[allow(clippy::too_many_arguments)]
fn call_external(
    host: &impl Host,
    server: &str,
    tool: &str,
    arguments: Value,
    run: Option<&str>,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    match host.mcp_call(server, tool, arguments, run) {
        Ok(raw) => {
            let text = raw["content"].as_array().map_or_default(|parts| {
                parts.iter().filter_map(|part| part["text"].as_str()).collect::<Vec<_>>().join("\n")
            });
            let shown = if json { raw.to_string() } else { text };
            if raw["isError"].as_bool().unwrap_or(false) {
                let _ = writeln!(err, "{}", shown.trim_end());
                return FAILED;
            }
            let _ = writeln!(out, "{}", shown.trim_end());
            0
        }
        Err(problem) => {
            let _ = writeln!(err, "agent-hub: {problem:#}");
            exit_for(&problem)
        }
    }
}

/// Prints the external tools the app lists (`{"servers": [...]}`).
fn list_external(listed: &Value, out: &mut dyn Write) {
    let servers = listed["servers"].as_array().map_or(&[][..], Vec::as_slice);
    if servers.is_empty() {
        let _ = writeln!(out, "\nExternal tools: no MCP server is on in Settings.");
        return;
    }
    let _ = writeln!(out, "\nExternal tools you can call (agent-hub call <server>.<tool> '<json>'):");
    for server in servers {
        let name = server["server"].as_str().unwrap_or_default();
        if let Some(reason) = server["unavailable"].as_str() {
            let _ = writeln!(out, "{name}: unavailable: {reason}");
            continue;
        }
        for tool in server["tools"].as_array().into_iter().flatten() {
            let _ = writeln!(out, "{name}.{}", tool["name"].as_str().unwrap_or_default());
            let described = tool["description"].as_str().unwrap_or_default().lines().next().unwrap_or_default();
            let _ = writeln!(out, "  {described}");
            let _ = writeln!(out, "  input: {}", tool["input_schema"]);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use anyhow::Result;
    use ar_agents::PlanStep;
    use serde_json::json;

    use super::*;

    type Notes = Rc<RefCell<Vec<(String, Option<String>)>>>;

    /// A host that answers tools with their name, and fails `broken`; it records the notices.
    #[derive(Default)]
    struct Fake {
        notes: Notes,
        key: Option<Key>,
        /// 0: `--list` finds no MCP server on.
        servers: std::cell::Cell<u8>,
    }

    impl Host for Fake {
        fn workspace(&self) -> Option<PathBuf> {
            None
        }
        fn reveal(&self, _: &str, _: Option<u32>) -> Result<()> {
            Ok(())
        }
        fn set_steps(&self, _: Vec<PlanStep>) -> Result<()> {
            Ok(())
        }
        fn task(&self, tool: &str, arguments: Value) -> Result<String> {
            if tool == "task_get" {
                anyhow::bail!("There's no such task");
            }
            if tool == "task_list" && arguments["status"] == "paused" {
                return Err(crate::ipc::Refused("Your bot is paused".into()).into());
            }
            Ok(format!("{tool} {arguments}"))
        }
        fn usage(&self) -> Vec<ar_agents::usage::UsageStatus> {
            Vec::new()
        }
        fn mcp_call(&self, server: &str, tool: &str, arguments: Value, from: Option<&str>) -> Result<Value> {
            assert!(self.key.is_some());
            match (server, tool) {
                ("notes", "add_note") => Ok(json!({
                    "content": [{"type": "text", "text": format!("Noted {arguments} from {}", from.unwrap_or("-"))}]
                })),
                ("notes", "fail") => Ok(json!({"content": [{"type": "text", "text": "No room"}], "isError": true})),
                ("gone", _) => anyhow::bail!("The MCP server gone isn't available: Couldn't start it"),
                _ => Err(crate::ipc::Refused(format!("Your bot is over its limit: {server}.{tool}")).into()),
            }
        }
        fn mcp_tools(&self) -> Result<Value> {
            if self.servers.get() == 0 {
                return Ok(json!({"servers": []}));
            }
            Ok(json!({"servers": [
                {"server": "notes", "tools": [{"name": "add_note", "description": "Adds a note.\nMore.", "input_schema": {"type": "object"}}]},
                {"server": "gone", "unavailable": "Couldn't start it"},
            ]}))
        }
        fn notify(&self, text: &str, from: Option<&str>) -> Result<String> {
            assert!(self.key.is_some());
            self.notes.borrow_mut().push((text.to_owned(), from.map(str::to_owned)));
            Ok("noted".into())
        }
    }

    /// Runs the command with the bot's environment (plus `extra`): its exit code, stdout and stderr.
    fn exec(args: &[&str], extra: &[(&str, &str)], notes: &Notes) -> (u8, String, String) {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let env = |name: &str| {
            let base = [(KEY_VARIABLE, "secret-key"), (SOCKET_VARIABLE, "/tmp/app.sock")];
            base.iter().chain(extra).find(|(variable, _)| *variable == name).map(|(_, value)| (*value).to_owned())
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let notes = notes.clone();
        let code = run_with(&args, &env, move |_, key| Fake { notes, key, servers: 1.into() }, &mut out, &mut err);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    #[test]
    fn a_tool_prints_its_answer_and_exits_zero() {
        let notes = Rc::default();
        let (code, out, err) = exec(&["call", "task_list", r#"{"status":"todo"}"#], &[], &notes);
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(out, "task_list {\"status\":\"todo\"}\n");
        // No arguments means none.
        assert_eq!(exec(&["call", "task_list"], &[], &notes).1, "task_list {}\n");
    }

    #[test]
    fn json_prints_the_raw_result() {
        let notes = Rc::default();
        let (code, out, _) = exec(&["call", "--json", "task_list", "{}"], &[], &notes);
        assert_eq!(code, 0);
        let raw: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(raw["content"][0]["text"], "task_list {}");
    }

    #[test]
    fn a_tool_error_exits_one_with_the_message_on_stderr() {
        let notes = Rc::default();
        let (code, out, err) = exec(&["call", "task_get", "{}"], &[], &notes);
        assert_eq!((code, out.as_str()), (FAILED, ""));
        assert!(err.contains("There's no such task"));
        let (code, _, err) = exec(&["call", "no_such_tool"], &[], &notes);
        assert_eq!(code, FAILED);
        assert!(err.contains("Unknown tool no_such_tool"));
    }

    #[test]
    fn wrong_use_exits_two_and_never_prints_the_key() {
        let notes = Rc::default();
        for args in [
            &[][..],
            &["call"],
            &["call", "task_list", "not json"],
            &["call", "task_list", "[1]"],
            &["call", "task_list", "{}", "{}"],
            &["notify"],
            &["nope"],
        ] {
            let (code, out, err) = exec(args, &[], &notes);
            assert_eq!(code, USAGE, "{args:?}");
            assert!(!format!("{out}{err}").contains("secret-key"));
        }
        // Without the environment, there's no one to call as.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let args = ["call".to_owned(), "task_list".to_owned()];
        let code =
            run_with(&args, &|_| None, |_, key| Fake { key, servers: 1.into(), ..Fake::default() }, &mut out, &mut err);
        assert_eq!(code, USAGE);
        assert!(String::from_utf8(err).unwrap().contains(KEY_VARIABLE));
    }

    #[test]
    fn list_shows_the_tools_with_their_schemas_without_the_app() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let args = ["call".to_owned(), "--list".to_owned()];
        let code =
            run_with(&args, &|_| None, |_, key| Fake { key, servers: 1.into(), ..Fake::default() }, &mut out, &mut err);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(code, 0);
        assert!(out.contains("task_list\n") && out.contains("input: {\"") && out.contains("workspace_info"), "{out}");
        assert!(out.contains("\nbot_create\n") && !out.contains("\nbot_delete\n"), "{out}");
        assert!(!out.contains("\nshow_cards\n"), "{out}");
    }

    #[test]
    fn notify_names_the_script_by_its_run_or_says_none() {
        let notes = Rc::default();
        let (code, out, _) = exec(&["notify", "disk", "is", "full"], &[("AGENT_HUB_RUN", "scripts/disk.sh")], &notes);
        assert_eq!((code, out.as_str()), (0, "noted\n"));
        assert_eq!(exec(&["notify", "hi"], &[], &notes).0, 0);
        assert_eq!(
            *notes.borrow(),
            [("disk is full".to_owned(), Some("scripts/disk.sh".to_owned())), ("hi".to_owned(), None)]
        );
    }

    #[test]
    fn a_server_dot_tool_calls_the_users_mcp_server_as_the_bot() {
        let notes = Rc::default();
        let (code, out, err) =
            exec(&["call", "notes.add_note", r#"{"text":"x"}"#], &[("AGENT_HUB_RUN", "scripts/a.sh")], &notes);
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(out, "Noted {\"text\":\"x\"} from scripts/a.sh\n");
        let (_, raw, _) = exec(&["call", "--json", "notes.add_note"], &[], &notes);
        assert_eq!(serde_json::from_str::<Value>(&raw).unwrap()["content"][0]["type"], "text");
        // A tool that fails exits 1 with its message on stderr.
        let (code, out, err) = exec(&["call", "notes.fail"], &[], &notes);
        assert_eq!((code, out.as_str(), err.as_str()), (FAILED, "", "No room\n"));
        // A server that can't be reached exits 1 too, saying why.
        let (code, out, err) = exec(&["call", "gone.anything"], &[], &notes);
        assert_eq!((code, out.as_str()), (FAILED, ""));
        assert!(err.contains("isn't available"), "{err}");
        // What the app refuses exits 3, whichever the key.
        let (code, out, err) = exec(&["call", "notes.delete_all"], &[], &notes);
        assert_eq!((code, out.as_str()), (REFUSED, ""));
        assert!(err.contains("over its limit") && !err.contains("secret-key"), "{err}");
        // Our own tools aren't reached through the server syntax.
        // A refusal of one of the bot's own tools is 3 as well.
        let (code, _, err) = exec(&["call", "task_list", r#"{"status":"paused"}"#], &[], &notes);
        assert_eq!((code, err.as_str()), (REFUSED, "Your bot is paused\n"));
        let (code, _, err) = exec(&["call", "agent-hub.task_list"], &[], &notes);
        assert_eq!(code, USAGE);
        assert!(err.contains("agent-hub call task_list"), "{err}");
    }

    #[test]
    fn list_adds_the_tools_of_the_servers_that_are_on() {
        let list = |servers: u8| {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let args = ["call".to_owned(), "--list".to_owned()];
            let env = |name: &str| Some(name.to_owned());
            let host = move |_, key| Fake { key, servers: servers.into(), ..Fake::default() };
            let code = run_with(&args, &env, host, &mut out, &mut err);
            (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
        };
        let (code, out, err) = list(1);
        assert_eq!((code, err.as_str()), (0, ""));
        assert!(
            out.contains("workspace_info")
                && out.contains("\nnotes.add_note\n  Adds a note.\n  input: {\"type\":\"object\"}"),
            "{out}"
        );
        assert!(out.contains("gone: unavailable: Couldn't start it"), "{out}");
        let (_, out, _) = list(0);
        assert!(out.contains("External tools: no MCP server is on"), "{out}");
    }
}
