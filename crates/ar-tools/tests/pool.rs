//! The app's pool of the user's MCP servers against `scripts/fake-mcp.py`, a server that keeps notes.
#![cfg(unix)]

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ar_agents::mcp::{Planned, PlannedTransport, RemoteKind};
use ar_agents::supervisor;
use ar_tools::gateway::{Answered, Caller, Follow, Owner, Pool, PoolServer, browser};
use serde_json::{Value, json};

fn script() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/fake-mcp.py").display().to_string()
}

fn server(name: &str, transport: PlannedTransport) -> PoolServer {
    PoolServer {
        planned: Planned { name: name.into(), trusted: false, transport },
        values: Vec::new(),
        ask: None,
        shared: false,
        fingerprint: 1,
    }
}

fn stdio(command: &str, args: Vec<String>) -> PlannedTransport {
    PlannedTransport::Stdio { command: command.into(), args, env: Vec::new(), cwd: None }
}

fn program(name: &str, log: &Path) -> PoolServer {
    let args = [&script(), "--name", name, "--actions", "--log"].map(str::to_owned);
    server(name, stdio("python3", args.into_iter().chain([log.display().to_string()]).collect()))
}

fn pool(servers: Vec<PoolServer>) -> Pool {
    let pool = Pool::new("1.2.3", owner("Agent Hub"));
    pool.set(servers);
    pool
}

fn owner(name: &str) -> Owner {
    Owner { name: name.to_owned(), scratch: "/nowhere".into() }
}

/// Folders for two threads.
struct Threads {
    root: tempfile::TempDir,
}

impl Threads {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for thread in ["one", "two"] {
            std::fs::create_dir(root.path().join(thread)).unwrap();
        }
        Self { root }
    }

    fn log(&self) -> PathBuf {
        self.root.path().join("log")
    }

    fn folder(&self, thread: &str) -> PathBuf {
        self.root.path().join(thread)
    }

    fn call(&self, pool: &Pool, thread: &str, server: &str, tool: &str, arguments: &Value) -> Result<Answered, String> {
        let folder = self.folder(thread);
        let owner = owner(thread);
        let cancel = AtomicBool::new(false);
        let follow = Follow { cancel: &cancel, progress: &mut |_| {} };
        pool.call_for(Caller { thread, folder: &folder, owner: &owner }, server, tool, arguments, follow)
    }

    fn said(&self, pool: &Pool, thread: &str, server: &str, tool: &str, arguments: &Value) -> String {
        text(&self.call(pool, thread, server, tool, arguments).unwrap().result)
    }
}

fn text(result: &Value) -> String {
    result["content"][0]["text"].as_str().unwrap().to_owned()
}

fn pid(said: &str) -> u32 {
    said.split_whitespace().nth(1).unwrap().parse().unwrap()
}

fn running(pid: u32) -> bool {
    Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().unwrap().success()
}

fn gone(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while running(pid) {
        assert!(Instant::now() < deadline, "process {pid} is still there");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn each_thread_has_a_server_of_its_own_in_its_folder_which_stays_between_calls() {
    let threads = Threads::new();
    let pool = pool(vec![program("notes", &threads.log())]);
    let first = threads.call(&pool, "one", "notes", "add_note", &json!({"text": "milk"})).unwrap();
    let connected = first.connected.unwrap();
    assert!(!connected.again && connected.instructions.unwrap().starts_with("notes keeps"));
    assert_eq!(threads.said(&pool, "two", "notes", "list_notes", &json!({})), "No notes.");
    let again = threads.call(&pool, "one", "notes", "list_notes", &json!({})).unwrap();
    assert_eq!((text(&again.result).as_str(), again.connected), ("milk", None));
    let one = threads.said(&pool, "one", "notes", "whoami", &json!({}));
    let two = threads.said(&pool, "two", "notes", "whoami", &json!({}));
    assert!(one.ends_with(" in one") && two.ends_with(" in two") && pid(&one) != pid(&two), "{one}, {two}");

    // Left idle, it's stopped, and the next answer says the server is a new one.
    pool.close_idle(Duration::from_mins(10));
    assert!(running(pid(&one)));
    pool.close_idle(Duration::ZERO);
    gone(pid(&one));
    gone(pid(&two));
    let new = threads.call(&pool, "one", "notes", "list_notes", &json!({})).unwrap();
    assert_eq!(text(&new.result), "No notes.");
    assert!(new.connected.unwrap().again);

    // A thread that's done with lets go of its own only.
    let one = threads.said(&pool, "one", "notes", "whoami", &json!({}));
    let two = threads.said(&pool, "two", "notes", "whoami", &json!({}));
    pool.close_thread("one");
    gone(pid(&one));
    assert!(running(pid(&two)));
    pool.close();
    gone(pid(&two));
}

#[test]
fn a_shared_server_is_one_for_every_thread_and_the_bots_scripts() {
    let threads = Threads::new();
    let pool = pool(vec![PoolServer { shared: true, ..program("notes", &threads.log()) }]);
    pool.call("notes", "add_note", &json!({"text": "from a script"})).unwrap();
    assert_eq!(threads.said(&pool, "one", "notes", "list_notes", &json!({})), "from a script");
    assert_eq!(threads.said(&pool, "two", "notes", "list_notes", &json!({})), "from a script");
    assert_eq!(pool.tools("notes").unwrap().len(), 6);
    pool.close();
}

#[test]
fn a_change_to_one_server_leaves_the_others_connections() {
    let threads = Threads::new();
    let log = threads.log();
    let pool = pool(vec![program("notes", &log), program("tasks", &log)]);
    let notes = pid(&threads.said(&pool, "one", "notes", "whoami", &json!({})));
    let tasks = pid(&threads.said(&pool, "one", "tasks", "whoami", &json!({})));
    pool.set(vec![program("notes", &log), PoolServer { fingerprint: 2, ..program("tasks", &log) }]);
    gone(tasks);
    assert_eq!(pid(&threads.said(&pool, "one", "notes", "whoami", &json!({}))), notes);
    assert!(threads.call(&pool, "one", "tasks", "list_notes", &json!({})).unwrap().connected.unwrap().again);
    pool.set(vec![program("notes", &log)]);
    assert_eq!(pool.names(), ["notes"]);
    assert!(threads.call(&pool, "one", "tasks", "list_notes", &json!({})).unwrap_err().contains("no MCP server"));
    assert_eq!(pid(&threads.said(&pool, "one", "notes", "whoami", &json!({}))), notes);
    pool.close();
}

#[test]
fn the_browser_is_each_threads_own_and_says_how_its_used() {
    let threads = Threads::new();
    let scratch = tempfile::tempdir().unwrap();
    let args = [script(), "--playwright".to_owned()].into_iter().chain(browser::command().1).collect();
    let pool = Pool::new("1", Owner { name: "Agent Hub".into(), scratch: scratch.path().join("app") });
    pool.set(vec![server("browser", stdio("python3", args))]);
    let tabs = |name: &str| {
        let owner = Owner { name: name.to_owned(), scratch: scratch.path().join(name) };
        let folder = threads.folder("one");
        let cancel = AtomicBool::new(false);
        let follow = Follow { cancel: &cancel, progress: &mut |_| {} };
        let caller = Caller { thread: name, folder: &folder, owner: &owner };
        pool.call_for(caller, "browser", "browser_tabs", &json!({}), follow).unwrap()
    };
    for name in ["AH-7", "Genie"] {
        let answered = tabs(name);
        assert_eq!(text(&answered.result), format!("Tabs of {name}. Token: None. Init page: there."));
        // Playwright's server says nothing about its use: the app does, once a connection.
        assert!(answered.connected.unwrap().instructions.unwrap().contains("browser_run_code_unsafe"));
        assert!(tabs(name).connected.is_none());
    }
    // A bot's script has the app's own.
    let shared = pool.call("browser", "browser_tabs", &json!({})).unwrap();
    assert_eq!(text(&shared), "Tabs of Agent Hub. Token: None. Init page: there.");
    pool.close();
}

#[test]
fn an_image_and_a_tools_failure_come_back_as_they_are() {
    let threads = Threads::new();
    let pool = pool(vec![program("notes", &threads.log())]);
    let picture = threads.call(&pool, "one", "notes", "picture", &json!({})).unwrap().result;
    let image = &picture["content"][1];
    assert_eq!((&image["type"], &image["mimeType"]), (&json!("image"), &json!("image/png")));
    let broken = threads.call(&pool, "one", "notes", "broken", &json!({})).unwrap().result;
    assert_eq!((broken["isError"].as_bool(), text(&broken).as_str()), (Some(true), "It broke."));
    pool.close();
}

/// Progress, a stop and the time limit of `server`'s slow tool.
fn follows_a_slow_call(threads: &Threads, server: PoolServer) {
    let name = server.planned.name.clone();
    let pool = pool(vec![server]).within(Duration::from_secs(3));
    let folder = threads.folder("one");
    let owner = owner("one");
    let caller = Caller { thread: "one", folder: &folder, owner: &owner };
    let cancel = AtomicBool::new(false);
    let mut heard = Vec::new();
    let follow = Follow { cancel: &cancel, progress: &mut |said| heard.push(said) };
    let done = pool.call_for(caller, &name, "slow", &json!({"seconds": 0.6}), follow).unwrap();
    assert_eq!(text(&done.result), "Waited 0.6 s.");
    assert_eq!(heard, ["Step 1 of 3", "Step 2 of 3", "Step 3 of 3"]);

    // Stopped at its first word, the call ends at once and the server is told.
    let cancelled = || std::fs::read_to_string(threads.log()).unwrap_or_default().matches("cancelled").count();
    let before = cancelled();
    let started = Instant::now();
    let follow = Follow { cancel: &cancel, progress: &mut |_| cancel.store(true, Ordering::Relaxed) };
    let stopped = pool.call_for(caller, &name, "slow", &json!({"seconds": 20}), follow);
    assert_eq!(stopped.unwrap_err(), "Stopped");
    assert!(started.elapsed() < Duration::from_secs(3));
    let deadline = Instant::now() + Duration::from_secs(5);
    while cancelled() == before {
        assert!(Instant::now() < deadline, "the server wasn't told");
        std::thread::sleep(Duration::from_millis(50));
    }

    let started = Instant::now();
    let late = threads.call(&pool, "one", &name, "slow", &json!({"seconds": 20})).unwrap_err();
    assert!(late.contains("didn't answer within 3 s") && started.elapsed() < Duration::from_secs(10), "{late}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while cancelled() == before + 1 {
        assert!(Instant::now() < deadline, "the server wasn't told it ran out of time");
        std::thread::sleep(Duration::from_millis(50));
    }
    // The server is there for the next call.
    assert_eq!(threads.said(&pool, "one", &name, "list_notes", &json!({})), "No notes.");
    pool.close();
}

#[test]
fn a_programs_call_says_how_far_it_got_stops_and_runs_out_of_time() {
    let threads = Threads::new();
    follows_a_slow_call(&threads, program("notes", &threads.log()));
}

/// `scripts/fake-mcp.py` at a URL.
struct Remote {
    child: Child,
    url: String,
}

impl Remote {
    fn start(arguments: &[&str]) -> Self {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let child = Command::new("python3")
            .arg(script())
            .args(["--http", &port.to_string(), "--events", "--actions"])
            .args(arguments)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        // Until it answers: a connection alone can meet the socket the port came from, which another
        // test's process holds for a moment while it starts, or itself.
        let answers = || -> std::io::Result<bool> {
            let mut stream = TcpStream::connect(("127.0.0.1", port))?;
            stream.set_read_timeout(Some(Duration::from_secs(1)))?;
            stream.write_all(b"OPTIONS / HTTP/1.0\r\n\r\n")?;
            let mut start = [0; 5];
            stream.read_exact(&mut start)?;
            Ok(&start == b"HTTP/")
        };
        while !answers().unwrap_or(false) {
            assert!(Instant::now() < deadline, "the server didn't start");
            std::thread::sleep(Duration::from_millis(50));
        }
        Self { child, url: format!("http://127.0.0.1:{port}/mcp") }
    }

    fn server(&self) -> PoolServer {
        let transport = PlannedTransport::Remote { kind: RemoteKind::Http, url: self.url.clone(), headers: Vec::new() };
        server("web", transport)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_url_that_gives_out_a_session_is_a_connection_a_thread() {
    let threads = Threads::new();
    let remote = Remote::start(&["--log", threads.log().to_str().unwrap()]);
    follows_a_slow_call(&threads, remote.server());
    let pool = pool(vec![remote.server()]);
    assert!(threads.call(&pool, "one", "web", "list_notes", &json!({})).unwrap().connected.is_some());
    assert!(threads.call(&pool, "two", "web", "list_notes", &json!({})).unwrap().connected.is_some());
    pool.close();
}

#[test]
fn a_url_that_gives_out_none_is_shared_and_takes_calls_side_by_side() {
    let threads = Threads::new();
    let remote = Remote::start(&["--stateless"]);
    let pool = pool(vec![remote.server()]);
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| threads.said(&pool, "one", "web", "slow", &json!({"seconds": 4})));
        std::thread::sleep(Duration::from_millis(500));
        let started = Instant::now();
        assert_eq!(threads.said(&pool, "two", "web", "list_notes", &json!({})), "No notes.");
        assert!(started.elapsed() < Duration::from_secs(3), "it waited on the other thread's call");
        assert_eq!(slow.join().unwrap(), "Waited 4 s.");
    });
    // Nothing is held for a thread, so none is told of a new one.
    pool.close_idle(Duration::ZERO);
    let new = threads.call(&pool, "two", "web", "list_notes", &json!({})).unwrap();
    assert!(!new.connected.unwrap().again);
    pool.close();
}

#[test]
fn a_local_server_is_on_the_record_the_next_start_reaps_from() {
    let threads = Threads::new();
    let record = threads.root.path().join("agents.json");
    supervisor::record_in(record.clone());
    // One that doesn't end when its input does: only the record would stop it after a crash.
    let file = threads.root.path().join("stubborn.sh");
    let answer = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{}}}"#;
    let listed = r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#;
    let text = format!("read -r a; echo '{answer}'\nread -r b\nread -r c; echo '{listed}'\nexec sleep 60\n");
    std::fs::write(&file, text).unwrap();
    let pool = pool(vec![server("stubborn", stdio("sh", vec![file.display().to_string()]))]);
    pool.tools("stubborn").unwrap();
    let recorded = || -> Vec<Value> {
        let record: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        record["agents"].as_array().unwrap().clone()
    };
    let left = recorded().into_iter().find(|agent| agent["program"] == "sh").expect("it's recorded");
    let pid = u32::try_from(left["pid"].as_u64().unwrap()).unwrap();
    assert!(running(pid));
    // Closed as it should be, it's gone, and off the record.
    pool.close();
    gone(pid);
    assert!(!recorded().iter().any(|agent| agent["pid"] == pid));
}
