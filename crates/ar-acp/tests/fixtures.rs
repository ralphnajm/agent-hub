//! Plays recorded sessions (see `fixtures/README.md`) through the client: it
//! has to write what the recording wrote to the agent, and make of what the
//! agent wrote what the app shows.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use ar_acp::{Acp, is_checkpoint};
use ar_agents::mcp::{Secret, Server, Transport};
use ar_agents::transcript::{Item, Rewind, Transcript};
use ar_agents::{
    AgentKind, Answer, Attachment, DetectedAgent, Event, Image, PermissionMode, PermissionRequest, Prompt,
    PromptAnswer, Protocol as _, StartOptions,
};
use serde_json::{Value, json};

const CLAUDE: &str = "claude-agent-acp-0.120.1";
const CODEX: &str = "codex-acp-2.18.0";
const FOLDER: &str = "/home/user/demo";

/// A recorded session, played a process at a time.
struct Player {
    kind: AgentKind,
    lines: VecDeque<Value>,
}

fn recorded(adapter: &str, session: &str) -> Player {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/fixtures/{adapter}/{session}.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let kind = if adapter == CLAUDE { AgentKind::Claude } else { AgentKind::Codex };
    Player { kind, lines: text.lines().map(|line| serde_json::from_str(line).unwrap()).collect() }
}

/// What the app does to have the client write the recorded `line`.
fn act(acp: &mut Acp, line: &Value, busy: bool, asked: &HashMap<String, PermissionRequest>) -> Option<Vec<String>> {
    let params = &line["params"];
    let text = |params: &Value| params["prompt"][0]["text"].as_str().unwrap_or_default().to_owned();
    Some(match line["method"].as_str() {
        Some("session/prompt") => {
            let image = params["prompt"].get(1).map(|image| {
                use base64::Engine as _;
                let data = base64::engine::general_purpose::STANDARD.decode(image["data"].as_str().unwrap()).unwrap();
                Attachment::Image(Image { media_type: "image/png", data })
            });
            let attachments: Vec<_> = image.into_iter().collect();
            if busy {
                acp.steer(&text(params), &text(params), &attachments).expect("it takes a message during a turn")
            } else {
                acp.user_message(&text(params), &attachments)
            }
        }
        Some("session/cancel") => acp.interrupt(),
        Some("$/cancel_request") => acp.recall("not this").expect("it gives a message back"),
        Some("session/set_config_option") => match (params["configId"].as_str()?, params["value"].as_str()?) {
            ("model", model) => acp.set_model(model),
            ("effort" | "reasoning_effort", effort) => acp.set_effort(effort),
            ("mode", "auto" | "agent") => acp.set_permission_mode(PermissionMode::Auto)?,
            ("mode", "bypassPermissions" | "agent-full-access") => {
                acp.set_permission_mode(PermissionMode::FullAccess)?
            }
            // A mode the app has no word for, which the recording needed.
            _ => return None,
        },
        None => {
            let request = &asked[&line["id"].to_string()];
            if line["result"].get("action").is_some() {
                // What the recording answered the two questions with.
                let sizes = Answer { picked: vec!["S".into()], typed: "XL".into() };
                acp.answer_prompt(request, &PromptAnswer::Answers(vec![Answer::picked(["Blue"]), sizes]))
            } else {
                let option = line["result"]["outcome"]["optionId"].as_str().unwrap();
                acp.answer(request, option.starts_with("allow"))
            }
        }
        method => panic!("the client didn't write the recorded {method:?}: {line}"),
    })
}

impl Player {
    /// Plays one process of the recording, started with `options`: its events.
    #[track_caller]
    fn play(&mut self, options: &StartOptions) -> Vec<Event> {
        let agent = DetectedAgent { kind: self.kind, path: "/usr/bin/agent".into(), version: None };
        let mut acp = Acp::new(&agent, Path::new(FOLDER), options);
        let mut wrote: VecDeque<Value> = VecDeque::new();
        let add = |wrote: &mut VecDeque<Value>, lines: Vec<String>| {
            let lines = lines.iter().map(|line| serde_json::from_str::<Value>(line).unwrap());
            // Recorded before the client titled Codex's sessions.
            wrote.extend(lines.filter(|line| line["method"] != "session/set_title"));
        };
        add(&mut wrote, acp.handshake());
        let (mut ids, mut skipped, mut asked) = (HashMap::new(), HashSet::new(), HashMap::new());
        let (mut events, mut busy) = (Vec::new(), false);
        while let Some(line) = self.lines.pop_front() {
            if line.get("restart").is_some() {
                break;
            }
            if let Some(to) = line.get("to") {
                if wrote.is_empty() {
                    let Some(lines) = act(&mut acp, to, busy, &asked) else {
                        skipped.insert(to["id"].to_string());
                        continue;
                    };
                    add(&mut wrote, lines);
                }
                let mut wrote = wrote.pop_front().unwrap_or_else(|| panic!("the client wrote nothing for {to}"));
                let mut to = to.clone();
                if to.get("method").is_some() && to.get("id").is_some() {
                    ids.insert(to["id"].to_string(), wrote["id"].clone());
                    to["id"] = wrote["id"].clone();
                }
                match to["method"].as_str() {
                    Some("initialize") => wrote["params"]["info"]["version"] = json!("0"),
                    Some("$/cancel_request") => {
                        to["params"]["requestId"] = ids[&to["params"]["requestId"].to_string()].clone();
                    }
                    Some("session/prompt") => busy = true,
                    _ => {}
                }
                assert_eq!(wrote, to);
                continue;
            }
            let mut from = line["from"].clone();
            if from.get("method").is_none() {
                if skipped.contains(&from["id"].to_string()) {
                    continue;
                }
                from["id"] = ids[&from["id"].to_string()].clone();
            }
            let update = &from["params"]["update"];
            if update["state"] == "idle" && update.get("stopReason").is_some() {
                busy = false;
            }
            let decoded = acp.decode(&from.to_string());
            add(&mut wrote, decoded.replies);
            for event in &decoded.events {
                if let Event::PermissionRequest(request) = event {
                    // Known by the session's own word before the agent's id.
                    let id = request.id.rsplit_once('-').unwrap().1.to_owned();
                    asked.insert(id, request.clone());
                }
            }
            events.extend(decoded.events);
        }
        assert_eq!(wrote, [] as [Value; 0], "written, and not in the recording");
        events
    }
}

/// `event` in a line, for those a turn is made of.
fn brief(event: &Event) -> Option<String> {
    Some(match event {
        Event::TextStarted => "text".into(),
        Event::TextDelta(text) => format!("+{text}"),
        Event::ThinkingStarted => "thinking".into(),
        Event::ThinkingDelta(text) => format!("~{text}"),
        Event::Dropped => "dropped".into(),
        Event::ToolCall(call) => format!("call {} {:?}: {}", call.name, call.kind, call.summary),
        Event::ToolResult { output, is_error, .. } => {
            format!("{} {}", if *is_error { "failed" } else { "result" }, output.lines().next().unwrap_or_default())
        }
        Event::PermissionRequest(request) => format!("asks {}: {}", request.tool, request.summary),
        Event::TurnFinished { error: None } => "finished".into(),
        Event::TurnFinished { error: Some(error) } => format!("finished: {error}"),
        Event::Steered { id, taken } => format!("{} {id}", if *taken { "took" } else { "gave back" }),
        Event::BackgroundWork { running } => format!("{running} in the background"),
        Event::Compacted(compaction) => format!("compacted, manual: {}", compaction.manual),
        Event::Subagent { event, .. } => format!("  {}", brief(event)?),
        Event::SubagentStarted { subagent, .. } => format!("started {}", subagent.as_deref()?),
        Event::SubagentFinished { error, .. } => format!("ended {error:?}"),
        _ => return None,
    })
}

fn turns(events: &[Event]) -> Vec<String> {
    events.iter().filter_map(brief).collect()
}

fn only<T>(events: &[Event], pick: impl Fn(&Event) -> Option<T>) -> Vec<T> {
    events.iter().filter_map(pick).collect()
}

/// The app's own server, as the recordings had it.
fn servers() -> Vec<Server> {
    let transport = Transport::Stdio {
        command: "/usr/bin/python3".into(),
        args: vec!["/home/user/bin/echo_mcp.py".into()],
        env: vec![("DEMO_TOKEN".into(), Secret::new("demo-secret"))],
        cwd: None,
    };
    vec![Server { name: "agent-hub".into(), transport, trusted: true }]
}

fn plain() -> StartOptions {
    StartOptions::default()
}

#[test]
#[cfg_attr(windows, ignore = "recorded with a Linux path to the MCP server")]
fn a_session_opens_with_its_settings_and_changes_them() {
    for (adapter, first, second, full) in [
        (CLAUDE, "sonnet", "opus", vec!["low", "medium", "high", "xhigh", "max"]),
        (CODEX, "gpt-6.2-sol", "gpt-6.3-astra", vec!["low", "medium", "high", "xhigh", "max", "ultra"]),
    ] {
        let events = recorded(adapter, "turn").play(&StartOptions {
            model: Some(first.into()),
            effort: Some("high".into()),
            permission_mode: Some(PermissionMode::FullAccess),
            system_prompt: Some("You are a demo.".into()),
            extra_dirs: vec!["/home/user/pad".into()],
            mcp_servers: servers(),
            ..plain()
        });
        let Event::Started { id, model, folder } = &events[0] else { panic!("{:?}", events[0]) };
        assert_ne!(id, "");
        assert_eq!((model.as_deref(), folder.as_deref()), (Some(first), Some(Path::new(FOLDER))));
        let Event::Models(models) = &events[1] else { panic!("{:?}", events[1]) };
        let model = models.iter().find(|model| model.id == first).unwrap();
        assert_eq!(model.efforts, full, "{adapter}");
        // What it opened with, then each change as it was made. Codex says each twice.
        let mut settings = only(&events, |event| match event {
            Event::Settings { model, effort } => Some((model.clone().unwrap(), effort.clone().unwrap())),
            _ => None,
        });
        settings.dedup();
        let set = |model: &str, effort: &str| (model.to_owned(), effort.to_owned());
        assert_eq!(settings, [set(first, "high"), set(second, "high"), set(second, "medium")]);
        let mut permissions =
            only(&events, |event| if let Event::PermissionMode(mode) = event { Some(*mode) } else { None });
        permissions.dedup();
        assert_eq!(permissions, [PermissionMode::FullAccess, PermissionMode::Auto]);
        let offers = only(&events, |event| match event {
            Event::Capabilities(offers) => Some(offers.commands.iter().any(|command| command.name == "compact")),
            _ => None,
        });
        assert!(offers.contains(&true), "{adapter}");

        let turn = |text: &str| ["text", "+Reply to ", &format!("+[{text}]"), "finished"].map(str::to_owned);
        // Claude Code sends a thought and its reply under one id.
        let pieces = if adapter == CLAUDE { vec!["~Let me see."] } else { vec!["~Let me ", "~see."] };
        let thought: Vec<_> = ["thinking"].into_iter().chain(pieces).map(str::to_owned).collect();
        let expected = [turn("hello").as_slice(), &thought, &turn("DO-THINK"), &turn("again")].concat();
        assert_eq!(turns(&events), expected, "{adapter}");
    }
}

#[test]
fn a_turn_says_what_it_took() {
    for (adapter, max) in [(CLAUDE, 1_000_000), (CODEX, 475_000)] {
        let events = recorded(adapter, "image").play(&plain());
        let context = only(&events, |event| match event {
            Event::ContextUsage(usage) => Some((usage.used, usage.max)),
            _ => None,
        });
        assert_eq!(context.last(), Some(&(1009, max)), "{adapter}");
        let mut work = ar_agents::WorkUsage::default();
        for usage in only(&events, |event| if let Event::WorkUsage(usage) = event { Some(*usage) } else { None }) {
            work.add(usage);
        }
        // Only Claude Code says what it cost, and which model it was.
        let claude = adapter == CLAUDE;
        assert_eq!((work.tokens, work.cost_usd_nanos), (Some(1009), claude.then_some(4_180_000)));
        let used = events.contains(&Event::ModelsUsed(vec!["claude-opus-5-6".into()]));
        assert_eq!(used, claude);
    }
    // A session's cost goes on from before it was resumed, which isn't this turn's.
    let mut resumed = recorded(CLAUDE, "resume");
    let id = started(&resumed.play(&plain()));
    let events = resumed.play(&StartOptions { resume: Some(id), ..plain() });
    assert!(!events.iter().any(|event| matches!(event, Event::WorkUsage(usage) if usage.cost_usd_nanos.is_some())));
}

fn started(events: &[Event]) -> String {
    only(events, |event| if let Event::Started { id, .. } = event { Some(id.clone()) } else { None }).remove(0)
}

#[test]
#[cfg_attr(windows, ignore = "recorded with a Linux path to the MCP server")]
fn a_command_and_a_tool_of_the_apps_are_asked_about_by_name() {
    let options = StartOptions { mcp_servers: servers(), ..plain() };
    let command = "echo hi > /tmp/ar-acp-probe.txt; echo done";
    // Claude Code goes on after a refusal; Codex stops there, which is no error.
    for (adapter, shell, refused) in [
        (CLAUDE, "Bash", &["failed User refused permission to run tool", "text", "+Reply to ", "+[DO-BASH again]"][..]),
        (CODEX, "Shell", &["failed "][..]),
    ] {
        let events = recorded(adapter, "tools").play(&options);
        let (call, asks) = (format!("call {shell} Run: {command}"), format!("asks {shell}: {command}"));
        let mut expected = vec![call.as_str(), &asks, "result done", "text", "+Reply to ", "+[DO-BASH]", "finished"];
        expected.extend([
            r#"call mcp__agent-hub__echo Other: {"text":"hello"}"#,
            r#"asks mcp__agent-hub__echo: {"text":"hello"}"#,
            "result echo: hello",
            "text",
            "+Reply to ",
            "+[DO-MCP]",
            "finished",
        ]);
        expected.extend([call.as_str(), &asks]);
        expected.extend(refused);
        expected.push("finished");
        assert_eq!(turns(&events), expected, "{adapter}");

        let asked = only(&events, |event| match event {
            Event::PermissionRequest(request) => Some(request.clone()),
            _ => None,
        });
        let calls = only(&events, |event| if let Event::ToolCall(call) = event { Some(call.clone()) } else { None });
        for (request, call) in asked.iter().zip(&calls) {
            assert_eq!((request.tool_call_id.as_ref(), &request.input), (Some(&call.id), &call.input));
        }
        assert_eq!((calls[1].label.as_str(), calls[1].server.as_deref()), ("echo", Some("agent-hub")));
        // "Always allow" is the tool for an MCP server's; a command's start, as far as the agent suggests one.
        let rule = |request: &PermissionRequest| request.always.as_ref().map(|rule| rule.content.clone());
        assert_eq!(rule(&asked[1]), Some(None));
        assert_eq!(rule(&asked[0]), (adapter == CODEX).then(|| Some(command.to_owned())));
    }
}

#[test]
#[cfg_attr(windows, ignore = "recorded with a Linux path to the MCP server")]
fn the_apps_own_tools_are_allowed_without_asking() {
    let allowed_tools = vec!["mcp__agent-hub__echo".to_owned()];
    for adapter in [CLAUDE, CODEX] {
        let options = StartOptions { mcp_servers: servers(), allowed_tools: allowed_tools.clone(), ..plain() };
        let events = recorded(adapter, "tools").play(&options);
        let asked = only(&events, |event| match event {
            Event::PermissionRequest(request) => Some(request.tool.clone()),
            _ => None,
        });
        assert_eq!(asked.len(), 2, "{adapter}: {asked:?}");
        assert!(turns(&events).contains(&"result echo: hello".to_owned()));
    }
}

#[test]
fn an_edit_is_a_card_with_its_changes() {
    let full = StartOptions { permission_mode: Some(PermissionMode::FullAccess), ..plain() };
    let input = |events: &[Event]| -> Value {
        let calls = only(events, |event| match event {
            Event::ToolCall(call) if call.name == "Edit" => Some(call.input.clone()),
            _ => None,
        });
        assert_eq!(calls.len(), 1);
        serde_json::from_str(&calls[0]).unwrap()
    };

    let events = recorded(CLAUDE, "edit").play(&full);
    let edit = input(&events);
    assert_eq!((&edit["old_string"], &edit["new_string"]), (&json!("two"), &json!("2")));
    let shown = turns(&events);
    assert!(shown.contains(&"call Read Read: /home/user/demo/notes.txt".to_owned()), "{shown:?}");
    assert!(shown.contains(&"call Edit Edit: /home/user/demo/notes.txt".to_owned()), "{shown:?}");

    // Codex sends no input, only a Git patch a file: it's put as Codex's own protocol has it,
    // which is what the app reads an edit's changes from.
    let events = recorded(CODEX, "edit").play(&full);
    assert_eq!(
        input(&events),
        json!({"changes": [
            {"path": "/home/user/demo/added.txt", "kind": {"type": "add"}, "diff": "new\n"},
            {"path": "/home/user/demo/notes.txt", "kind": {"type": "update"},
                "diff": "@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n"},
        ]})
    );
    assert_eq!(
        turns(&events),
        [
            "call Edit Edit: /home/user/demo/added.txt, /home/user/demo/notes.txt",
            "result ",
            "text",
            "+Reply to ",
            "+[DO-EDIT]",
            "finished"
        ]
    );

    let events = recorded(CODEX, "edit-asks").play(&plain());
    let path = "/var/tmp/ar-acp-outside.txt";
    let expected =
        [format!("call Edit Edit: {path}"), format!("asks Edit: {path}"), "failed ".into(), "finished".into()];
    assert_eq!(turns(&events), expected);
}

#[test]
fn a_command_that_fails_is_an_error_with_its_output() {
    let events = recorded(CODEX, "failed-command").play(&plain());
    assert_eq!(turns(&events)[..2], ["call Shell Run: echo broken; exit 3", "failed broken"]);
    // A file that's read shows as the tool gave it.
    let events = recorded(CLAUDE, "read").play(&plain());
    assert_eq!(turns(&events)[..2], ["call Read Read: /home/user/demo/notes.txt", "result 1\tone"]);
}

#[test]
fn the_agents_plan_is_the_threads() {
    let steps = |adapter: &str, options: &StartOptions| {
        let events = recorded(adapter, "plan").play(options);
        only(&events, |event| match event {
            Event::Plan(steps) => {
                Some(steps.iter().map(|step| format!("{} {:?}", step.text, step.status)).collect::<Vec<_>>())
            }
            _ => None,
        })
    };
    assert_eq!(steps(CLAUDE, &plain()), [["Look Done", "Fixing InProgress"]]);
    let options = StartOptions { model: Some("gpt-5.5".into()), ..plain() };
    assert_eq!(steps(CODEX, &options), [["Look Done", "Fix InProgress", "Check Pending"]]);
}

#[test]
fn questions_are_shown_and_answered() {
    let events = recorded(CLAUDE, "question").play(&plain());
    let asked = only(&events, |event| match event {
        Event::PermissionRequest(PermissionRequest { prompt, tool, .. }) => Some((prompt.clone(), tool.clone())),
        _ => None,
    });
    let [(Some(Prompt::Questions { questions }), tool)] = asked.as_slice() else { panic!("{asked:?}") };
    assert_eq!(tool, "AskUserQuestion");
    let [color, sizes] = questions.as_slice() else { panic!("{questions:?}") };
    assert_eq!((color.question.as_str(), color.header.as_str(), color.multiple), ("Which color?", "Color", false));
    assert_eq!((color.options[1].label.as_str(), color.options[1].description.as_str()), ("Blue", "Cold"));
    assert_eq!((sizes.question.as_str(), sizes.multiple, sizes.options.len()), ("Which sizes?", true, 2));
    // The answers reached it as they were given.
    let answered = turns(&events).into_iter().find(|line| line.starts_with("result")).unwrap();
    assert!(answered.contains(r#""Which color?"="Blue", "Which sizes?"="S, XL""#), "{answered}");
}

#[test]
fn a_failed_turn_says_why_once_and_a_used_up_limit_until_when() {
    const RESET: i64 = 1_798_700_000;
    for (adapter, refused, limit) in [
        (CLAUDE, "API Error: 400 The request was refused", "You've hit your 5-hour limit"),
        (CODEX, "The request was refused", "You’ve hit your usage limit."),
    ] {
        let events = recorded(adapter, "errors").play(&plain());
        let shown = turns(&events);
        assert!(shown.contains(&format!("finished: {refused}")), "{shown:?}");
        assert!(shown.iter().any(|line| line.starts_with(&format!("finished: {limit}"))), "{shown:?}");
        // The app keeps the plan's usage from what's said, piece by piece.
        let provider = AgentKind::plan(if adapter == CLAUDE { AgentKind::Claude } else { AgentKind::Codex }, None);
        let mut status = ar_agents::usage::UsageStatus::new(provider.unwrap());
        let now = RESET - 3600;
        let mut limited = false;
        for event in &events {
            if let Event::Usage(update) = event {
                status.apply(update.clone(), now);
                if status.is_limited(now) {
                    limited = true;
                    assert_eq!(status.limited_until(now), Some(RESET), "{adapter}");
                }
            }
        }
        assert!(limited, "{adapter}");
        let window = status.tightest(now).unwrap();
        assert_eq!((window.label.as_str(), window.used_percent), ("5-hour", 42.0));
        assert!(window.is_plans());

        // Codex writes the error as a message too: the conversation has it once.
        let mut transcript = Transcript::default();
        transcript.push_user("DO-FAIL".into(), Vec::new(), Vec::new(), ar_agents::delivery::Origin::User, Vec::new());
        for event in events {
            transcript.apply(event);
        }
        let said = |item: &&Item| match item {
            Item::Agent { text, .. } | Item::Error { text, .. } => {
                text.contains("refused") || text.contains("hit your")
            }
            _ => false,
        };
        let said: Vec<_> = transcript.items.iter().filter(said).collect();
        assert_eq!(said.len(), 2, "{adapter}: {said:?}");
    }
}

#[test]
fn a_stopped_turn_ends_and_the_next_one_goes() {
    for adapter in [CLAUDE, CODEX] {
        let events = recorded(adapter, "interrupt").play(&plain());
        let shown = turns(&events);
        let expected = ["text", "+w0 ", "finished: Interrupted", "text", "+Reply to ", "+[after]", "finished"];
        assert_eq!(shown, expected, "{adapter}");
    }
}

#[test]
fn a_message_joins_the_running_turn_or_comes_back() {
    let shown = turns(&recorded(CLAUDE, "steer").play(&plain()));
    let expected = ["call Bash Run: sleep 4; echo woke", "gave back not this", "result woke", "took also this", "text"];
    assert_eq!(shown[..5], expected);
    assert_eq!(shown.iter().filter(|line| line.starts_with("finished")).count(), 1);
    // Codex takes it while the command runs.
    let shown = turns(&recorded(CODEX, "steer").play(&plain()));
    assert_eq!(shown[..3], ["call Shell Run: sleep 4; echo woke", "took also this", "text"]);
}

#[test]
fn a_command_in_the_background_wakes_claude_code_for_a_turn_of_its_own() {
    let shown = turns(&recorded(CLAUDE, "background").play(&plain()));
    let shown: Vec<_> = shown.iter().map(|line| line.split(" with ID").next().unwrap()).collect();
    assert_eq!(
        shown,
        [
            "call Bash Run: sleep 2; echo ended",
            "result Command running in background",
            "1 in the background",
            "text",
            "+Reply to ",
            "+[DO-BACKGROUND]",
            "finished",
            // The command ends: the agent says it's idle again, which ends nothing, and goes on.
            "0 in the background",
            "text",
            "+Reply to ",
            "+[DO-BACKGROUND]",
            "finished",
        ]
    );
    // Codex doesn't go on when it ends, so it isn't waited for; the card still gets the output.
    let shown = turns(&recorded(CODEX, "background").play(&plain()));
    let expected =
        ["call Shell Run: sleep 3; echo ended", "text", "+Reply to ", "+[DO-BACKGROUND]", "finished", "result ended"];
    assert_eq!(shown, expected);
}

#[test]
fn a_subagents_work_is_under_the_call_that_started_it() {
    let events = recorded(CLAUDE, "subagent").play(&plain());
    let shown = turns(&events);
    let lines = |wanted: &str| shown.iter().filter(|line| line.contains(wanted)).count();
    assert_eq!((lines("asks Agent: Count lines"), lines("call Agent Delegate: Count lines")), (1, 1), "{shown:?}");
    assert_eq!((lines("started general-purpose"), lines("ended None")), (1, 1), "{shown:?}");
    assert!(shown.contains(&"  call Read Read: /home/user/demo/notes.txt".to_owned()), "{shown:?}");
    // What it writes isn't the agent's own text, only its answer.
    assert!(!shown.iter().any(|line| line.starts_with('+') && line.contains("CHILD")), "{shown:?}");

    let mut transcript = Transcript::default();
    for event in events {
        transcript.apply(event);
    }
    let agents: Vec<_> = transcript
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Tool(tool) if tool.name == "Agent" => Some(tool),
            _ => None,
        })
        .collect();
    let [agent] = agents.as_slice() else { panic!("{agents:?}") };
    assert_eq!(agent.subagent.as_ref().map(|run| (run.finished, run.calls.len())), Some((true, 1)));
    assert!(agent.output.as_ref().is_some_and(|output| output.starts_with("Reply to")), "{agent:?}");
}

#[test]
fn a_resumed_session_goes_on_without_its_past() {
    for adapter in [CLAUDE, CODEX] {
        let mut player = recorded(adapter, "resume");
        let id = started(&player.play(&plain()));
        let events = player.play(&StartOptions { resume: Some(id.clone()), ..plain() });
        assert_eq!(started(&events), id);
        assert_eq!(turns(&events), ["text", "+Reply to ", "+[two]", "finished"], "{adapter}");
    }
}

/// The conversation goes back to before its second message, in a new process
/// as the app does it: what's kept is the first message with its reply.
#[test]
fn a_message_taken_back_drops_its_turn_and_no_other() {
    for adapter in [CLAUDE, CODEX] {
        let mut player = recorded(adapter, "rewind");
        let mut transcript = Transcript::default();
        let mut messages = ["one", "two", "three"].into_iter();
        let mut send = |transcript: &mut Transcript| {
            if let Some(text) = messages.next() {
                let origin = ar_agents::delivery::Origin::User;
                transcript.push_user(text.into(), Vec::new(), Vec::new(), origin, Vec::new());
            }
        };
        send(&mut transcript);
        for event in player.play(&plain()) {
            let finished = matches!(event, Event::TurnFinished { .. });
            transcript.apply(event);
            if finished {
                send(&mut transcript);
            }
        }
        let is_two = |item: &Item| matches!(item, Item::User { text, .. } if text == "two");
        let two = transcript.items.iter().position(is_two).unwrap();
        let Some(Rewind::After(checkpoint)) = transcript.rewind(two) else { panic!("nowhere to go back to") };
        assert!(is_checkpoint(&checkpoint) && !is_checkpoint("5f2c-one-of-claude-codes-own"));
        // The recording rewinds to the cursor before "two", and the player checks the client did.
        let options = StartOptions { resume: transcript.session_id.clone(), resume_at: Some(checkpoint), ..plain() };
        let events = player.play(&options);
        // Nothing of the replay shows.
        assert_eq!(turns(&events), ["text", "+Reply to ", "+[two again]", "finished"], "{adapter}");
    }
}

#[test]
fn a_checkpoint_the_session_doesnt_have_is_said_and_sends_nothing() {
    let mut player = recorded(CLAUDE, "rewind");
    let id = started(&player.play(&plain()));
    let agent = DetectedAgent { kind: AgentKind::Claude, path: PathBuf::new(), version: None };
    let options = StartOptions { resume: Some(id), resume_at: Some("acp:unknown".into()), ..plain() };
    let mut acp = Acp::new(&agent, Path::new(FOLDER), &options);
    acp.handshake();
    assert_eq!(acp.user_message("two again", &[]), [] as [String; 0]);
    let mut events = Vec::new();
    let mut replies = Vec::new();
    for (index, line) in player.lines.iter().filter_map(|line| line.get("from")).enumerate() {
        let mut line = line.clone();
        if let Some(id) = line.get_mut("id") {
            *id = json!(replies.len() + 1);
        }
        let decoded = acp.decode(&line.to_string());
        replies.extend(decoded.replies);
        events.extend(decoded.events);
        if index > 0 && line.get("result").is_some() {
            break;
        }
    }
    let not = Event::NotRewound { why: "Claude Code can't go back to before that message.".into() };
    assert_eq!((turns(&events), events.last()), (Vec::new(), Some(&not)));
    assert!(replies.iter().all(|line| !line.contains("session/prompt")), "{replies:?}");
}

#[test]
fn compacting_the_conversation_is_said_once() {
    for adapter in [CLAUDE, CODEX] {
        let events = recorded(adapter, "compact").play(&plain());
        let shown = turns(&events);
        let compacted: Vec<_> = shown.iter().filter(|line| line.starts_with("compacted")).collect();
        assert_eq!(compacted, ["compacted, manual: true"], "{adapter}");
        assert_eq!(shown.iter().filter(|line| *line == "finished").count(), 4, "{adapter}: {shown:?}");
    }
}
