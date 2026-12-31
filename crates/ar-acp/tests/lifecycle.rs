//! Sessions over ACP with a scripted agent in a process of its own: how they
//! start, stop, crash and go on.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ar_acp::Acp;
use ar_agents::delivery::{Delivery, Origin, Queued, Step};
use ar_agents::mcp::{Secret, Server, Transport};
use ar_agents::{AgentKind, DetectedAgent, Event, PermissionMode, Protocol as _, Session, StartOptions};
use serde_json::{Value, json};

const FINISHED: Event = Event::TurnFinished { error: None };
const SESSION: &str = "df30c50e-7de4-42c1-ac01-947957d471e3";

struct FakeAgent(tempfile::TempDir);

impl FakeAgent {
    /// An agent whose every process follows `steps`, which answer the app's
    /// requests in the order it numbers them.
    fn new(steps: &[Value]) -> Self {
        let agent = Self(tempfile::tempdir().unwrap());
        agent.write_script(steps);
        agent
    }

    fn write_script(&self, steps: &[Value]) {
        let mut file = std::fs::File::create(self.0.path().join("fake-agent.jsonl")).unwrap();
        for step in steps {
            writeln!(file, "{step}").unwrap();
        }
    }

    fn start(&self, options: &StartOptions) -> Session {
        let agent = DetectedAgent { kind: AgentKind::Codex, path: "/usr/bin/codex".into(), version: None };
        let adapters = PathBuf::from(env!("CARGO_BIN_EXE_ar-acp-fake-agent"));
        ar_acp::launch(&agent, &adapters, self.0.path(), options).unwrap()
    }

    fn resume(&self) -> Session {
        self.start(&StartOptions { resume: Some(SESSION.into()), ..StartOptions::default() })
    }
}

fn wait(matching: &Value) -> Value {
    json!({"step": "wait", "matching": matching})
}

fn emit(line: &Value) -> Value {
    json!({"step": "emit", "line": line})
}

fn result(id: u64, result: &Value) -> Value {
    emit(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn error(id: u64, code: i32, message: &str) -> Value {
    emit(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
}

fn initialized() -> [Value; 2] {
    let info = json!({"name": "fake", "version": "1"});
    let answer = json!({"protocolVersion": 2, "info": info, "capabilities": {"session": {}}, "authMethods": []});
    [wait(&json!({"id": 1, "method": "initialize", "params": {"protocolVersion": 2}})), result(1, &answer)]
}

/// The start of a new session: the app's first two requests.
fn opened() -> Vec<Value> {
    let answer = json!({"sessionId": SESSION, "configOptions": []});
    [initialized().as_slice(), &[wait(&json!({"id": 2, "method": "session/new"})), result(2, &answer)]].concat()
}

fn resuming(id: u64) -> Value {
    wait(&json!({"id": id, "method": "session/resume", "params": {"sessionId": SESSION}}))
}

/// The message `text` as the app's request `id`, taken in at once.
fn prompt(id: u64, text: &str) -> [Value; 3] {
    let content = json!({"sessionId": SESSION, "prompt": [{"type": "text", "text": text}]});
    [
        wait(&json!({"id": id, "method": "session/prompt", "params": content})),
        update(&json!({"sessionUpdate": "state_update", "state": "running", "background": []})),
        result(id, &json!({"messageId": format!("message-{id}")})),
    ]
}

/// The first message of a new session, after the title that keeps Codex's adapter from asking a model for one.
fn first(text: &str) -> Vec<Value> {
    let title = json!({"sessionId": SESSION, "title": text});
    let titled = [wait(&json!({"id": 3, "method": "session/set_title", "params": title})), result(3, &json!({}))];
    [titled.as_slice(), &prompt(4, text)].concat()
}

fn update(update: &Value) -> Value {
    let params = json!({"sessionId": SESSION, "update": update});
    emit(&json!({"jsonrpc": "2.0", "method": "session/update", "params": params}))
}

fn text(text: &str) -> Value {
    let content = json!({"type": "text", "text": text});
    update(&json!({"sessionUpdate": "agent_message_chunk", "messageId": "reply", "content": content}))
}

fn idle(reason: &str) -> Value {
    update(&json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": reason, "background": []}))
}

/// The next event of a turn, or the session's end: not what a session says of itself as it opens.
#[track_caller]
fn next(session: &Session) -> Event {
    let events = session.events();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match events.try_recv() {
            Ok(Event::Models(_) | Event::Settings { .. } | Event::Capabilities(_)) => {}
            Ok(event) => return event,
            Err(error) => {
                assert!(error.is_empty() && Instant::now() < deadline, "waiting for a session event: {error}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[track_caller]
fn starts(session: &Session) -> String {
    match next(session) {
        Event::Started { id, .. } => id,
        event => panic!("expected a session, got {event:?}"),
    }
}

#[track_caller]
fn says(session: &Session, text: &str) {
    assert_eq!((next(session), next(session)), (Event::TextStarted, Event::TextDelta(text.into())));
}

fn script(parts: &[&[Value]]) -> Vec<Value> {
    parts.concat()
}

#[test]
fn a_message_waits_for_the_session_and_runs_a_turn() {
    let agent = FakeAgent::new(&script(&[
        &opened(),
        &first("reply"),
        &[text("one"), idle("end_turn"), json!({"step": "wait_eof"})],
    ]));
    let session = agent.start(&StartOptions::default());
    // Before the agent has even answered: it goes once the session is open.
    session.send("reply", &[]).unwrap();
    assert_eq!(starts(&session), SESSION);
    says(&session, "one");
    assert_eq!(next(&session), FINISHED);
    let events = session.events();
    session.shutdown(Duration::from_secs(2));
    assert_eq!(events.recv_blocking(), Ok(Event::Exited { error: None }));
}

#[test]
fn a_running_turn_stops_and_another_goes() {
    let agent = FakeAgent::new(&script(&[
        &opened(),
        &first("begin"),
        &[text("in progress"), wait(&json!({"method": "session/cancel", "params": {"sessionId": SESSION}}))],
        &[idle("cancelled")],
        &prompt(5, "next"),
        &[text("still here"), idle("end_turn")],
    ]));
    let session = agent.start(&StartOptions::default());
    session.send("begin", &[]).unwrap();
    starts(&session);
    says(&session, "in progress");
    session.interrupt().unwrap();
    assert_eq!(next(&session), Event::TurnFinished { error: Some("Interrupted".into()) });
    session.send("next", &[]).unwrap();
    says(&session, "still here");
    assert_eq!(next(&session), FINISHED);
}

#[test]
fn what_the_agent_asks_is_called_off_with_the_turn() {
    let call = json!({"toolCallId": "call", "title": "rm notes.txt", "kind": "execute",
        "rawInput": {"command": "rm notes.txt"}});
    let options = json!([{"optionId": "yes", "name": "Yes", "kind": "allow_once"}]);
    let params = json!({"sessionId": SESSION, "title": "Run command?", "options": options,
        "subject": {"type": "tool_call", "toolCall": call}});
    let agent = FakeAgent::new(&script(&[
        &opened(),
        &first("ask"),
        &[
            emit(&json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": params})),
            wait(&json!({"method": "session/cancel"})),
            wait(&json!({"id": 7, "result": {"outcome": {"outcome": "cancelled"}}})),
            idle("cancelled"),
        ],
        // The answer that came too late isn't sent: this is the next line.
        &prompt(5, "next"),
        &[idle("end_turn")],
    ]));
    let session = agent.start(&StartOptions::default());
    session.send("ask", &[]).unwrap();
    starts(&session);
    assert!(matches!(next(&session), Event::ToolCall(call) if call.name == "Shell"));
    let Event::PermissionRequest(request) = next(&session) else { panic!("expected a request") };
    session.interrupt().unwrap();
    session.answer(&request, true).unwrap();
    assert_eq!(next(&session), Event::TurnFinished { error: Some("Interrupted".into()) });
    session.send("next", &[]).unwrap();
    assert_eq!(next(&session), FINISHED);
}

fn message(text: &str) -> Queued {
    Queued {
        id: text.into(),
        text: text.into(),
        attachments: Vec::new(),
        images: Vec::new(),
        origin: Origin::User,
        cards: Vec::new(),
        pauses: Vec::new(),
    }
}

#[test]
fn a_crash_says_why_and_the_next_message_resumes() {
    let agent = FakeAgent::new(&script(&[
        &opened(),
        &first("crash"),
        &[text("partial"), json!({"step": "crash", "code": 17, "stderr": "the adapter broke"})],
    ]));
    let mut delivery = Delivery::default();
    assert_eq!(delivery.deliver(message("crash")), [Step::Start, Step::Send(message("crash"))]);
    let session = agent.start(&StartOptions::default());
    session.send("crash", &[]).unwrap();
    let id = starts(&session);
    says(&session, "partial");
    let exited = next(&session);
    let Event::Exited { error: Some(why) } = &exited else { panic!("expected a crash, got {exited:?}") };
    assert!(why.contains("the adapter broke"), "{why}");
    assert_eq!(delivery.observe(&exited), []);
    drop(session);

    agent.write_script(&script(&[
        &initialized(),
        &[resuming(2), result(2, &json!({"configOptions": []}))],
        &prompt(3, "continue"),
        &[text("resumed"), idle("end_turn")],
    ]));
    assert_eq!(delivery.release(), []);
    assert_eq!(delivery.deliver(message("continue")), [Step::Start, Step::Send(message("continue"))]);
    let session = agent.resume();
    session.send("continue", &[]).unwrap();
    assert_eq!(starts(&session), id);
    says(&session, "resumed");
    assert_eq!(next(&session), FINISHED);
}

#[test]
fn a_session_another_process_has_is_asked_for_again_with_the_next_message() {
    let agent = FakeAgent::new(&script(&[
        &initialized(),
        &[resuming(2), error(2, -32600, "The session is in use by another process")],
        &[resuming(3), result(3, &json!({"configOptions": []}))],
        &prompt(4, "again"),
        &[text("here"), idle("end_turn")],
    ]));
    let session = agent.resume();
    session.send("hello", &[]).unwrap();
    let refused = Event::TurnFinished { error: Some("The session is in use by another process".into()) };
    assert_eq!(next(&session), refused);
    session.send("again", &[]).unwrap();
    starts(&session);
    says(&session, "here");
    assert_eq!(next(&session), FINISHED);
}

/// The client by itself, for what depends on which comes first: the message or the agent's answer.
fn client() -> Acp {
    let agent = DetectedAgent { kind: AgentKind::Codex, path: "/usr/bin/codex".into(), version: None };
    let mut acp = Acp::new(&agent, Path::new("/home/user/demo"), &StartOptions::default());
    assert_eq!(acp.handshake().len(), 1);
    acp
}

#[test]
fn an_agent_with_only_version_1_is_an_error_that_says_so() {
    let mut acp = client();
    assert_eq!(acp.user_message("hello", &[]), [] as [String; 0]);
    let answer = json!({"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []});
    let decoded = acp.decode(&json!({"jsonrpc": "2.0", "id": 1, "result": answer}).to_string());
    let why = "Codex speaks version 1 of the Agent Client Protocol. Agent Hub needs version 2.";
    assert_eq!(decoded.events, [Event::TurnFinished { error: Some(why.into()) }]);
}

#[test]
fn a_session_that_fails_before_its_first_message_is_said_once_with_the_message() {
    let failed = |id: u64| json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": "No"}}).to_string();
    let mut acp = client();
    assert_eq!(acp.decode(&failed(1)).events, []);
    // The message tries again.
    assert_eq!(acp.user_message("hello", &[]).len(), 1);
    assert_eq!(acp.decode(&failed(2)).events, [Event::TurnFinished { error: Some("No".into()) }]);
}

#[test]
fn a_message_stopped_before_the_session_is_open_doesnt_go() {
    let steps = opened();
    let agent = FakeAgent::new(&script(&[
        &steps[..3],
        &[json!({"step": "sleep", "ms": 300})],
        &steps[3..],
        // The first message the agent sees is the second one.
        &first("second"),
        &[text("yes"), idle("end_turn")],
    ]));
    let session = agent.start(&StartOptions::default());
    session.send("first", &[]).unwrap();
    session.interrupt().unwrap();
    starts(&session);
    assert_eq!(next(&session), Event::TurnFinished { error: Some("Interrupted".into()) });
    session.send("second", &[]).unwrap();
    says(&session, "yes");
    assert_eq!(next(&session), FINISHED);
}

#[test]
fn a_message_sent_into_a_turn_whose_session_still_opens_goes_after_the_turns_own() {
    let agent = FakeAgent::new(&[]);
    let claude = DetectedAgent { kind: AgentKind::Claude, path: "/usr/bin/claude".into(), version: None };
    let mut acp = Acp::new(&claude, agent.0.path(), &StartOptions::default());
    acp.handshake();
    assert_eq!(acp.steer("early", "before any", &[]), None);
    acp.user_message("one", &[]);
    assert_eq!(acp.steer("m2", "two", &[]), Some(Vec::new()));
    assert_eq!(acp.steer("m3", "three", &[]), Some(Vec::new()));
    // Asked back before it went.
    assert_eq!(acp.recall("m3"), Some(Vec::new()));
    let info = json!({"name": "fake", "version": "1"});
    let answer = json!({"protocolVersion": 2, "info": info, "capabilities": {"session": {}}, "authMethods": []});
    acp.decode(&json!({"jsonrpc": "2.0", "id": 1, "result": answer}).to_string());
    let opened = json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": SESSION, "configOptions": []}});
    let decoded = acp.decode(&opened.to_string());
    let sent: Vec<Value> = decoded.replies.iter().map(|line| serde_json::from_str(line).unwrap()).collect();
    let texts: Vec<_> = sent.iter().map(|line| &line["params"]["prompt"][0]["text"]).collect();
    assert_eq!(texts, ["one", "two"]);
    assert_eq!(decoded.events.last(), Some(&Event::Steered { id: "m3".into(), taken: false }));
}

#[test]
fn a_trace_and_the_arguments_hold_no_secret() {
    let launcher = if cfg!(windows) { "C:/bin/agent-hub.exe" } else { "/usr/bin/agent-hub" };
    let env = vec![("TOKEN".to_owned(), Secret::new("s-1"))];
    let headers = vec![("Authorization".to_owned(), Secret::new("Bearer s-2"))];
    let stdio = |command: &str| Transport::Stdio {
        command: command.into(),
        args: vec!["--serve".into()],
        env: env.clone(),
        cwd: Some("/work".into()),
    };
    let remote = |kind| Transport::Remote { kind, url: "https://example.com/mcp".into(), headers: headers.clone() };
    let server = |name: &str, transport| Server { name: name.into(), transport, trusted: false };
    let options = StartOptions {
        mcp_servers: vec![
            server("docs", stdio("docs-mcp")),
            server("search", remote(ar_agents::mcp::RemoteKind::Http)),
            server("old", remote(ar_agents::mcp::RemoteKind::Sse)),
        ],
        mcp_launcher: Some(launcher.into()),
        permission_mode: Some(PermissionMode::Auto),
        ..StartOptions::default()
    };
    let agent = DetectedAgent { kind: AgentKind::Claude, path: "/usr/bin/claude".into(), version: None };
    let mut acp = Acp::new(&agent, "/work".as_ref(), &options);
    acp.handshake();
    let answer = json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 2,
        "info": {"name": "fake", "version": "1"}, "capabilities": {}, "authMethods": []}});
    let sent = acp.decode(&answer.to_string()).replies.remove(0);
    let servers = &serde_json::from_str::<Value>(&sent).unwrap()["params"]["mcpServers"];
    // The app's launcher takes a server to its folder; one that ACP can't reach is left out.
    assert_eq!(
        *servers,
        json!([
            {"type": "stdio", "name": "docs", "command": launcher,
                "args": ["--mcp-env", "--cwd", "/work", "--", "docs-mcp", "--serve"],
                "env": [{"name": "TOKEN", "value": "s-1"}]},
            {"type": "http", "name": "search", "url": "https://example.com/mcp",
                "headers": [{"name": "Authorization", "value": "Bearer s-2"}]},
        ])
    );
    let traced = acp.traced(&sent);
    assert!(!traced.contains("s-1") && !traced.contains("s-2"), "{traced}");
    assert!(traced.contains("TOKEN") && traced.contains("docs-mcp"), "{traced}");
    assert_eq!(acp.args(&options), ["claude"]);
    let program: Vec<_> =
        acp.env(&options).into_iter().map(|(name, value)| (name, value.expose().to_owned())).collect();
    assert_eq!(program[0], ("CLAUDE_CODE_EXECUTABLE".to_owned(), "/usr/bin/claude".to_owned()));
}
