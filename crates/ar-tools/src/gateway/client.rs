//! The gateway's link to one server behind it, as an MCP client: a program
//! it starts and talks to over stdio, or a server at a URL (streamable HTTP,
//! or the older server-sent events), reached through `curl` as the app's
//! other requests are. Header values go to `curl` in its configuration on
//! standard input, never in its arguments.
//!
//! Only what the gateway and the pool need: `initialize`, `tools/list` and
//! `tools/call`, with its progress and cancelling it.
//! A server's own requests (sampling, roots, elicitation) are refused, apart
//! from `ping`.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use ar_agents::mcp::{GATEWAY_VARIABLE_PREFIX, PlannedTransport, RemoteKind};
use ar_agents::supervisor::Supervised;

use super::browser;

/// How long a server has to start and say what it has.
pub(crate) const CONNECT: Duration = Duration::from_secs(30);
/// The protocol version the gateway asks for.
const PROTOCOL: &str = "2025-06-18";

/// Why a request to a server failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The server answered with an error; the link stands.
    Answer(String),
    /// The link is gone, or never was: the server is started again at its next use.
    Link(String),
    /// Given up on because it was stopped; the link stands.
    Cancelled,
    /// The server wants a sign-in the app can't give it (none, or one that ran out).
    /// `metadata` is the `resource_metadata` URL it named, if it did.
    Unauthorized { message: String, metadata: Option<String> },
}

impl Failure {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Answer(message) | Self::Link(message) | Self::Unauthorized { message, .. } => message,
            Self::Cancelled => "Stopped",
        }
    }
}

/// Asks where a server's token is now, given the `Authorization` value it
/// just refused (none if it was sent none): the value to send instead.
pub type Ask = Arc<dyn Fn(Option<&str>) -> Option<String> + Send + Sync>;

/// What follows a call while it runs: whether to give up on it, and what the
/// server says of how far it got.
pub(crate) struct Watch<'a> {
    pub cancel: &'a AtomicBool,
    pub progress: &'a mut dyn FnMut(String),
}

impl Watch<'_> {
    fn stopped(watch: Option<&Self>) -> bool {
        watch.is_some_and(|watch| watch.cancel.load(Ordering::Relaxed))
    }
}

/// How often a wait looks whether it was stopped.
const LOOK: Duration = Duration::from_millis(100);
/// How long telling a server at a URL that a call is cancelled may take.
const TELL: Duration = Duration::from_secs(5);

/// A tool as its server lists it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

/// A server, started and greeted.
pub(crate) struct Client {
    link: Link,
    next: u64,
    /// What the server says about using it, if anything.
    pub instructions: Option<String>,
}

enum Link {
    Stdio(Process),
    Http(Http),
    Sse(Stream),
}

/// What comes in over a link that stays open.
enum Incoming {
    Message(Value),
    /// Where the older remote kind takes the client's messages.
    Endpoint(String),
}

impl Client {
    /// Starts (or reaches) the server and greets it. `lookup` gives the
    /// values of the variables its environment or headers name.
    pub(crate) fn connect(
        transport: &PlannedTransport,
        lookup: &dyn Fn(&str) -> Option<String>,
        version: &str,
        ask: Option<Ask>,
    ) -> Result<Self, Failure> {
        Self::open(transport, lookup, version, ask, false)
    }

    /// [`Client::connect`], with a program it starts `supervised` as agents
    /// are (`ar_agents::supervisor`), for one the app itself holds open.
    pub(crate) fn open(
        transport: &PlannedTransport,
        lookup: &dyn Fn(&str) -> Option<String>,
        version: &str,
        ask: Option<Ask>,
        supervised: bool,
    ) -> Result<Self, Failure> {
        let valued = |pairs: &[(String, String)]| -> Vec<(String, String)> {
            pairs.iter().filter_map(|(name, variable)| Some((name.clone(), lookup(variable)?))).collect()
        };
        let link = match transport {
            PlannedTransport::Stdio { command, args, env, cwd } => {
                Link::Stdio(Process::start(command, args, &valued(env), cwd.as_deref(), supervised)?)
            }
            PlannedTransport::Remote { kind: RemoteKind::Http, url, headers } => {
                Link::Http(Http { url: url.clone(), headers: valued(headers), session: None, protocol: None, ask })
            }
            PlannedTransport::Remote { kind: RemoteKind::Sse, url, headers } => {
                let headers = valued(headers);
                let opened = Stream::open(url, headers.clone()).map_err(unauthorized_if_refused);
                match (opened, &ask) {
                    // A token that ran out is replaced once, as a streamable server's is.
                    (Err(Failure::Unauthorized { .. }), Some(ask)) => {
                        let rejected = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("authorization"));
                        let new = ask(rejected.map(|(_, value)| value.as_str()))
                            .filter(|new| rejected.is_none_or(|(_, value)| value != new));
                        let Some(new) = new else {
                            return Err(Failure::Unauthorized {
                                message: "The server asks for a sign-in".into(),
                                metadata: None,
                            });
                        };
                        let mut headers = headers;
                        headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
                        headers.push(("Authorization".to_owned(), new));
                        Link::Sse(Stream::open(url, headers).map_err(unauthorized_if_refused)?)
                    }
                    (opened, _) => Link::Sse(opened?),
                }
            }
        };
        let mut client = Self { link, next: 0, instructions: None };
        let greeting = json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": "agent-hub", "version": version },
        });
        let hello = client.request("initialize", &greeting, CONNECT, None)?;
        if let (Link::Http(http), Some(protocol)) = (&mut client.link, hello["protocolVersion"].as_str()) {
            http.protocol = Some(protocol.to_owned());
        }
        client.instructions =
            hello["instructions"].as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
        if client.instructions.is_none()
            && let PlannedTransport::Stdio { args, .. } = transport
            && browser::is(args)
        {
            client.instructions = Some(browser::INSTRUCTIONS.to_owned());
        }
        client.notify("notifications/initialized")?;
        Ok(client)
    }

    /// Every tool the server has.
    pub(crate) fn tools(&mut self) -> Result<Vec<Tool>, Failure> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        // A server that pages without end isn't followed forever.
        for _ in 0..50 {
            let params = cursor.as_ref().map_or_else(|| json!({}), |cursor| json!({ "cursor": cursor }));
            let page = self.request("tools/list", &params, CONNECT, None)?;
            for tool in page["tools"].as_array().into_iter().flatten() {
                let Some(name) = tool["name"].as_str() else { continue };
                tools.push(Tool {
                    name: name.to_owned(),
                    description: tool["description"].as_str().unwrap_or_default().trim().to_owned(),
                    schema: tool.get("inputSchema").cloned().unwrap_or_else(|| json!({ "type": "object" })),
                });
            }
            cursor = page["nextCursor"].as_str().filter(|cursor| !cursor.is_empty()).map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    /// A link to the same server that another call can use beside this one:
    /// only for a server at a URL that gave out no session, so holds nothing
    /// for the connection.
    pub(crate) fn beside(&self) -> Option<Self> {
        let Link::Http(http) = &self.link else { return None };
        if http.session.is_some() {
            return None;
        }
        Some(Self { link: Link::Http(http.clone()), next: self.next, instructions: self.instructions.clone() })
    }

    /// Calls the tool `name` with `arguments`: the server's answer, as it gave
    /// it. With a `watch`, the server is asked to say how far it got, and told
    /// to stop if the call is.
    pub(crate) fn call(
        &mut self,
        name: &str,
        arguments: &Value,
        within: Duration,
        watch: Option<&mut Watch<'_>>,
    ) -> Result<Value, Failure> {
        let mut params = json!({ "name": name, "arguments": arguments });
        if watch.is_some() {
            // The request's own id names its progress.
            params["_meta"] = json!({ "progressToken": self.next + 1 });
        }
        self.request("tools/call", &params, within, watch)
    }

    fn request(
        &mut self,
        method: &str,
        params: &Value,
        within: Duration,
        mut watch: Option<&mut Watch<'_>>,
    ) -> Result<Value, Failure> {
        if Watch::stopped(watch.as_deref()) {
            return Err(Failure::Cancelled);
        }
        self.next += 1;
        let id = self.next;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answered = match &mut self.link {
            Link::Stdio(process) => {
                process.send(&message)?;
                let Process { incoming, stdin, .. } = process;
                awaited(incoming, id, within, &mut |reply| drop(write_line(stdin, &reply)), watch)
            }
            Link::Http(http) => http.post(&message, Some(id), within, watch).and_then(|answer| {
                answer.map_or_else(|| Err(Failure::Link("The server didn't answer.".into())), |answer| settled(&answer))
            }),
            Link::Sse(stream) => {
                stream.post(&message, within)?;
                // What the server asks of the client isn't answered over this kind.
                awaited(&stream.incoming, id, within, &mut |_| {}, watch.take())
            }
        };
        // A call given up on is one the server can stop working on.
        let late = matches!(&answered, Err(Failure::Link(message)) if message.starts_with(LATE));
        if late || matches!(answered, Err(Failure::Cancelled)) {
            self.cancel(id);
        }
        answered
    }

    fn cancel(&mut self, id: u64) {
        let message = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": id } });
        // Not waited on for long: the server may be the one that hangs.
        let _ = match &mut self.link {
            Link::Http(http) => http.post(&message, None, TELL, None).map(|_| ()),
            Link::Sse(stream) => stream.post(&message, TELL),
            Link::Stdio(process) => process.send(&message),
        };
    }

    fn notify(&mut self, method: &str) -> Result<(), Failure> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method }))
    }

    /// Sends a message that gets no answer.
    fn send(&mut self, message: &Value) -> Result<(), Failure> {
        match &mut self.link {
            Link::Stdio(process) => process.send(message),
            Link::Http(http) => http.post(message, None, CONNECT, None).map(|_| ()),
            Link::Sse(stream) => stream.post(message, CONNECT),
        }
    }
}

/// The result in the answer `message`, or the error it holds.
fn settled(message: &Value) -> Result<Value, Failure> {
    match message.get("error") {
        Some(error) => {
            let text = error["message"].as_str().map_or_else(|| error.to_string(), str::to_owned);
            Err(Failure::Answer(text))
        }
        None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
    }
}

/// How a request that ran out of time starts to say so.
const LATE: &str = "The server didn't answer within";

/// What a `notifications/progress` for the request `id` says, if `message` is one.
fn progress_of(message: &Value, id: u64) -> Option<String> {
    let params = &message["params"];
    if message["method"] != "notifications/progress" || params["progressToken"].as_u64() != Some(id) {
        return None;
    }
    if let Some(text) = params["message"].as_str().filter(|text| !text.is_empty()) {
        return Some(text.to_owned());
    }
    let done = params["progress"].as_f64()?;
    Some(params["total"].as_f64().map_or_else(|| done.to_string(), |total| format!("{done}/{total}")))
}

/// Waits for the answer to the request `id` among what comes in, giving
/// `reply` the answers to what the server asks meanwhile.
fn awaited(
    incoming: &Receiver<Incoming>,
    id: u64,
    within: Duration,
    reply: &mut dyn FnMut(Value),
    mut watch: Option<&mut Watch<'_>>,
) -> Result<Value, Failure> {
    let deadline = Instant::now() + within;
    loop {
        if Watch::stopped(watch.as_deref()) {
            return Err(Failure::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let message = match incoming.recv_timeout(if watch.is_some() { left.min(LOOK) } else { left }) {
            Ok(Incoming::Message(message)) => message,
            Ok(Incoming::Endpoint(_)) => continue,
            Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(RecvTimeoutError::Timeout) => {
                return Err(Failure::Link(format!("{LATE} {} s.", within.as_secs())));
            }
            Err(RecvTimeoutError::Disconnected) => return Err(Failure::Link("The server stopped.".into())),
        };
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            // A request of the server's own: only a ping is answered.
            if let Some(asked) = message.get("id") {
                reply(if method == "ping" {
                    json!({ "jsonrpc": "2.0", "id": asked, "result": {} })
                } else {
                    json!({ "jsonrpc": "2.0", "id": asked, "error": { "code": -32601, "message": "Not supported" } })
                });
            } else if let Some(watch) = watch.as_deref_mut()
                && let Some(said) = progress_of(&message, id)
            {
                (watch.progress)(said);
            }
            continue;
        }
        if message.get("id").and_then(Value::as_u64) == Some(id) {
            return settled(&message);
        }
    }
}

/// A server the gateway started, talked to over its standard input and output.
struct Process {
    child: Child,
    /// Shared with what closes it as the app quits.
    stdin: Input,
    incoming: Receiver<Incoming>,
    /// What follows it, for one the app itself started.
    supervised: Option<Supervised>,
}

type Input = Arc<Mutex<Option<ChildStdin>>>;

fn write_line(stdin: &Input, message: &Value) -> std::io::Result<()> {
    let mut stdin = stdin.lock().unwrap_or_else(PoisonError::into_inner);
    let stdin = stdin.as_mut().ok_or_else(|| std::io::Error::other("closed"))?;
    writeln!(stdin, "{message}").and_then(|()| stdin.flush())
}

impl Process {
    fn start(
        command: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: Option<&std::path::Path>,
        supervised: bool,
    ) -> Result<Self, Failure> {
        let mut spawned = Command::new(command);
        spawned.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        // The variables that hold every server's values aren't this server's to see.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with(GATEWAY_VARIABLE_PREFIX) {
                spawned.env_remove(name);
            }
        }
        spawned.envs(env.iter().map(|(name, value)| (name, value)));
        if let Some(cwd) = cwd {
            spawned.current_dir(cwd);
        }
        #[cfg(unix)]
        if supervised {
            std::os::unix::process::CommandExt::process_group(&mut spawned, 0);
        }
        let mut child = spawned.spawn().map_err(|err| Failure::Link(format!("Couldn't start {command}: {err}")))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(Failure::Link(format!("Couldn't talk to {command}.")));
        };
        let stdin: Input = Arc::new(Mutex::new(Some(stdin)));
        let supervised = supervised.then(|| {
            let input = stdin.clone();
            let close = move || {
                if let Ok(mut input) = input.try_lock() {
                    input.take();
                }
            };
            Supervised::new(child.id(), std::path::Path::new(command), Box::new(close))
        });
        let exited = supervised.as_ref().map(Supervised::exited);
        let (sender, incoming) = mpsc::channel();
        let reader = std::thread::Builder::new().name("gateway-server".into()).spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                // What isn't a message (a server logging to its output) is passed over.
                if let Ok(message) = serde_json::from_str(&line)
                    && sender.send(Incoming::Message(message)).is_err()
                {
                    return;
                }
            }
            if let Some(exited) = exited {
                exited.store(true, Ordering::Release);
            }
        });
        if let Err(err) = reader {
            let _ = child.kill();
            return Err(Failure::Link(format!("Couldn't listen to {command}: {err}")));
        }
        Ok(Self { child, stdin, incoming, supervised })
    }

    fn send(&mut self, message: &Value) -> Result<(), Failure> {
        write_line(&self.stdin, message).map_err(|_| Failure::Link("The server stopped.".into()))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Its group, while its id is still its own.
        self.supervised = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `text` as a quoted string of curl's configuration takes it.
fn config_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Starts `curl` with `args`, given `headers` (and a `body`, if any) in its
/// configuration, on its standard input.
fn curl(args: &[&str], headers: &[(String, String)], body: Option<&str>) -> Result<Child, Failure> {
    let mut child = Command::new("curl")
        .args(["--silent", "--show-error", "--no-buffer", "--config", "-"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| Failure::Link(format!("A server at a URL needs curl ({err}).")))?;
    let mut config = String::new();
    for (name, value) in headers {
        let _ = writeln!(config, "header = \"{}\"", config_escape(&format!("{name}: {value}")));
    }
    if let Some(body) = body {
        let _ = writeln!(config, "data-binary = \"{}\"", config_escape(body));
    }
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }
    Ok(child)
}

/// Why `curl` gave up, from what it wrote, once it has ended.
fn curl_error(mut child: Child) -> String {
    let _ = child.kill();
    let mut said = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut said);
    }
    let _ = child.wait();
    let reason = said.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("no answer").trim();
    reason.trim_start_matches("curl: ").to_owned()
}

/// The whole seconds `curl` is given for a request.
fn seconds(within: Duration) -> String {
    within.as_secs().max(1).to_string()
}

/// The start of an HTTP response: its status and the headers the client reads.
#[derive(Debug, Default, PartialEq, Eq)]
struct Head {
    status: u16,
    content_type: String,
    session: Option<String>,
    /// The `resource_metadata` of a `WWW-Authenticate` challenge.
    resource_metadata: Option<String>,
}

/// Reads a response's status line and headers from `reader`, which is left
/// at the body. Interim responses (`100 Continue`) are passed over.
fn read_head(reader: &mut impl BufRead) -> Option<Head> {
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let mut head = Head { status: line.split_whitespace().nth(1)?.parse().ok()?, ..Head::default() };
        loop {
            line.clear();
            if reader.read_line(&mut line).ok()? == 0 || line.trim().is_empty() {
                break;
            }
            let Some((name, value)) = line.split_once(':') else { continue };
            match name.trim().to_ascii_lowercase().as_str() {
                "content-type" => head.content_type = value.trim().to_ascii_lowercase(),
                "mcp-session-id" => head.session = Some(value.trim().to_owned()),
                "www-authenticate" => head.resource_metadata = resource_metadata(value),
                _ => {}
            }
        }
        if head.status >= 200 {
            return Some(head);
        }
    }
}

/// A stream that `curl --fail` couldn't open because the server answered 401 or 403 is a refused sign-in.
fn unauthorized_if_refused(failure: Failure) -> Failure {
    match failure {
        Failure::Link(message) if message.contains("error: 401") || message.contains("error: 403") => {
            Failure::Unauthorized { message: "The server asks for a sign-in".into(), metadata: None }
        }
        other => other,
    }
}

/// The `resource_metadata` URL in a `WWW-Authenticate` challenge's parameters.
fn resource_metadata(challenge: &str) -> Option<String> {
    let rest = &challenge[challenge.find("resource_metadata=")? + "resource_metadata=".len()..];
    let value = match rest.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next()?,
        None => rest.split([',', ' ']).next()?,
    };
    Some(value.trim().to_owned()).filter(|value| !value.is_empty())
}

/// The events of a `text/event-stream` body: each one's name (`message`
/// when it has none) and data.
struct Events<R> {
    reader: R,
}

impl<R: BufRead> Iterator for Events<R> {
    type Item = (String, String);

    fn next(&mut self) -> Option<Self::Item> {
        let (mut event, mut data, mut any) = (String::new(), String::new(), false);
        let mut line = String::new();
        loop {
            line.clear();
            if self.reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let text = line.trim_end_matches(['\r', '\n']);
            if text.is_empty() {
                if any {
                    return Some((if event.is_empty() { "message".into() } else { event }, data));
                }
                continue;
            }
            let (field, value) = text.split_once(':').unwrap_or((text, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => value.clone_into(&mut event),
                "data" => {
                    if any {
                        data.push('\n');
                    }
                    data.push_str(value);
                    any = true;
                }
                _ => {}
            }
        }
    }
}

/// A server at a URL that takes each message as a POST (streamable HTTP).
#[derive(Clone)]
struct Http {
    url: String,
    headers: Vec<(String, String)>,
    /// The session the server opened, sent back with each request.
    session: Option<String>,
    /// The protocol version agreed on, sent with each request after the first.
    protocol: Option<String>,
    /// Where a token that was refused is replaced.
    ask: Option<Ask>,
}

impl Http {
    /// Sends `message`; the answer to the request `id`, if it's one. A server
    /// that refuses the token is asked once more with the app's newer one.
    fn post(
        &mut self,
        message: &Value,
        id: Option<u64>,
        within: Duration,
        mut watch: Option<&mut Watch<'_>>,
    ) -> Result<Option<Value>, Failure> {
        match self.post_once(message, id, within, watch.as_deref_mut()) {
            Err(Failure::Unauthorized { message: refused, metadata }) => {
                let Some(ask) = self.ask.clone() else {
                    return Err(Failure::Unauthorized { message: refused, metadata });
                };
                let rejected = self
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                    .map(|(_, value)| value.clone());
                let Some(new) = ask(rejected.as_deref()).filter(|new| rejected.as_ref() != Some(new)) else {
                    return Err(Failure::Unauthorized { message: refused, metadata });
                };
                self.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
                self.headers.push(("Authorization".to_owned(), new));
                self.post_once(message, id, within, watch)
            }
            other => other,
        }
    }

    fn post_once(
        &mut self,
        message: &Value,
        id: Option<u64>,
        within: Duration,
        watch: Option<&mut Watch<'_>>,
    ) -> Result<Option<Value>, Failure> {
        let mut headers = vec![
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("Accept".to_owned(), "application/json, text/event-stream".to_owned()),
        ];
        headers.extend(self.session.iter().map(|session| ("Mcp-Session-Id".to_owned(), session.clone())));
        headers.extend(self.protocol.iter().map(|protocol| ("MCP-Protocol-Version".to_owned(), protocol.clone())));
        headers.extend(self.headers.iter().cloned());
        let limit = seconds(within);
        let args = ["--include", "--request", "POST", "--max-time", &limit, &self.url];
        let mut child = curl(&args, &headers, Some(&message.to_string()))?;
        let Some(stdout) = child.stdout.take() else { return Err(Failure::Link(curl_error(child))) };
        // Read beside the wait, which a stop can then cut short by ending curl.
        let (sender, incoming) = mpsc::channel();
        let reader = std::thread::Builder::new().name("gateway-post".into()).spawn(move || {
            let mut reader = BufReader::new(stdout);
            let Some(head) = read_head(&mut reader) else { return };
            let stream = head.content_type.starts_with("text/event-stream");
            let ok = (200..300).contains(&head.status);
            if sender.send(Posted::Head(head)).is_err() {
                return;
            }
            if ok && stream {
                for (_, data) in (Events { reader }) {
                    let Ok(message) = serde_json::from_str::<Value>(&data) else { continue };
                    if sender.send(Posted::Event(message)).is_err() {
                        return;
                    }
                }
            } else {
                let mut body = String::new();
                let _ = reader.take(if ok { u64::MAX } else { 400 }).read_to_string(&mut body);
                let _ = sender.send(Posted::Body(body));
            }
        });
        if reader.is_err() {
            return Err(Failure::Link(curl_error(child)));
        }
        let answer = Self::answer_of(&incoming, id, &mut self.session, within, watch);
        match answer {
            Ok(Answer::Is(answer)) => {
                // A stream the server keeps open after its answer isn't waited on.
                let _ = child.kill();
                let _ = child.wait();
                Ok(answer)
            }
            Ok(Answer::None) => Err(Failure::Link(curl_error(child))),
            Err(failure) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(failure)
            }
        }
    }

    /// The answer to the request `id` in what comes back of a POST.
    fn answer_of(
        incoming: &Receiver<Posted>,
        id: Option<u64>,
        session: &mut Option<String>,
        within: Duration,
        mut watch: Option<&mut Watch<'_>>,
    ) -> Result<Answer, Failure> {
        let mut status = None;
        let deadline = Instant::now() + within;
        loop {
            if Watch::stopped(watch.as_deref()) {
                return Err(Failure::Cancelled);
            }
            let posted = match incoming.recv_timeout(LOOK) {
                Ok(posted) => posted,
                // curl has the same limit, in whole seconds: either ends it.
                Err(_) if Instant::now() >= deadline => {
                    return Err(Failure::Link(format!("{LATE} {} s.", within.as_secs())));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Ok(Answer::None),
            };
            match posted {
                Posted::Head(head) => {
                    if let Some(new) = head.session {
                        *session = Some(new);
                    }
                    if matches!(head.status, 401 | 403) {
                        return Err(Failure::Unauthorized {
                            message: format!("The server asks for a sign-in (HTTP {})", head.status),
                            metadata: head.resource_metadata,
                        });
                    }
                    let ok = (200..300).contains(&head.status);
                    if ok && id.is_none() {
                        return Ok(Answer::Is(None));
                    }
                    status = Some(head.status);
                }
                Posted::Event(message) => {
                    if message.get("method").is_none() && message["id"].as_u64() == id {
                        return Ok(Answer::Is(Some(message)));
                    }
                    if let (Some(watch), Some(id)) = (watch.as_deref_mut(), id)
                        && let Some(said) = progress_of(&message, id)
                    {
                        (watch.progress)(said);
                    }
                }
                Posted::Body(body) => {
                    if let Some(status) = status.filter(|status| !(200..300).contains(status)) {
                        return Err(Failure::Link(format!("HTTP {status} {}", body.trim()).trim().to_owned()));
                    }
                    let message: Value = serde_json::from_str(&body).map_err(|_| {
                        Failure::Link("The server's answer isn't JSON: is the URL an MCP server's?".into())
                    })?;
                    // One answer, or (before 2025-06-18) a batch of them.
                    let found = match message {
                        Value::Array(batch) => batch.into_iter().find(|message| message["id"].as_u64() == id),
                        single => Some(single),
                    };
                    return Ok(Answer::Is(found));
                }
            }
        }
    }
}

/// What comes back of a POST, as it's read.
enum Posted {
    Head(Head),
    Event(Value),
    Body(String),
}

enum Answer {
    Is(Option<Value>),
    /// The response ended without one: curl says why.
    None,
}

/// A server at a URL of the older kind: one stream of server-sent events
/// that stays open, which says where the client's messages are posted.
struct Stream {
    child: Child,
    incoming: Receiver<Incoming>,
    endpoint: String,
    headers: Vec<(String, String)>,
}

impl Stream {
    fn open(url: &str, headers: Vec<(String, String)>) -> Result<Self, Failure> {
        let mut accepting = vec![("Accept".to_owned(), "text/event-stream".to_owned())];
        accepting.extend(headers.iter().cloned());
        let mut child = curl(&["--fail", url], &accepting, None)?;
        let Some(stdout) = child.stdout.take() else { return Err(Failure::Link(curl_error(child))) };
        let (sender, incoming) = mpsc::channel();
        let reader = std::thread::Builder::new().name("gateway-events".into()).spawn(move || {
            for (event, data) in (Events { reader: BufReader::new(stdout) }) {
                let incoming = match event.as_str() {
                    "endpoint" => Incoming::Endpoint(data),
                    _ => match serde_json::from_str(&data) {
                        Ok(message) => Incoming::Message(message),
                        Err(_) => continue,
                    },
                };
                if sender.send(incoming).is_err() {
                    break;
                }
            }
        });
        if reader.is_err() {
            return Err(Failure::Link(curl_error(child)));
        }
        let deadline = Instant::now() + CONNECT;
        let endpoint = loop {
            match incoming.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Incoming::Endpoint(endpoint)) => break resolve(url, &endpoint),
                Ok(Incoming::Message(_)) => {}
                Err(_) => return Err(Failure::Link(curl_error(child))),
            }
        };
        Ok(Self { child, incoming, endpoint, headers })
    }

    fn post(&self, message: &Value, within: Duration) -> Result<(), Failure> {
        let mut headers = vec![("Content-Type".to_owned(), "application/json".to_owned())];
        headers.extend(self.headers.iter().cloned());
        let limit = seconds(within);
        let args = ["--fail", "--request", "POST", "--max-time", &limit, &self.endpoint];
        let mut child = curl(&args, &headers, Some(&message.to_string()))?;
        // What it answers with comes over the stream; this only says it was taken.
        if let Some(mut stdout) = child.stdout.take() {
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
        }
        match child.wait() {
            Ok(status) if status.success() => Ok(()),
            _ => Err(Failure::Link(curl_error(child))),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The URL `endpoint` names, as a server at `base` gave it: whole, from the
/// server's root, or beside `base`.
fn resolve(base: &str, endpoint: &str) -> String {
    if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        return endpoint.to_owned();
    }
    let after_scheme = base.find("://").map_or(0, |at| at + 3);
    let path_at = base[after_scheme..].find('/').map_or(base.len(), |at| after_scheme + at);
    if endpoint.starts_with('/') {
        return format!("{}{endpoint}", &base[..path_at]);
    }
    let path = base[path_at..].split(['?', '#']).next().unwrap_or_default();
    let folder = path.rfind('/').map_or("", |at| &path[..at]);
    format!("{}{folder}/{endpoint}", &base[..path_at])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_response_starts_with_its_status_and_the_headers_read() {
        let raw = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: Text/Event-Stream; charset=utf-8\r\n\
                   Mcp-Session-Id: s-1\r\nX-Other: 1\r\n\r\nevent: message\r\ndata: {\"id\":1}\r\n\r\n";
        let mut reader = raw.as_bytes();
        let head = read_head(&mut reader).unwrap();
        assert_eq!(
            head,
            Head {
                status: 200,
                content_type: "text/event-stream; charset=utf-8".into(),
                session: Some("s-1".into()),
                resource_metadata: None,
            }
        );
        // The body is what's left.
        assert_eq!(Events { reader }.collect::<Vec<_>>(), [("message".to_owned(), "{\"id\":1}".to_owned())]);
        assert_eq!(read_head(&mut "HTTP/2 404 \r\n\r\n".as_bytes()).unwrap().status, 404);
        assert_eq!(read_head(&mut "".as_bytes()), None);
    }

    #[test]
    fn events_have_a_name_and_data_over_several_lines() {
        let raw = ": a comment\n\nevent: endpoint\ndata: /messages?id=4\n\ndata: {\"a\":\ndata: 1}\nid: 7\n\ndata: cut";
        let events: Vec<_> = Events { reader: raw.as_bytes() }.collect();
        assert_eq!(
            events,
            [("endpoint".to_owned(), "/messages?id=4".to_owned()), ("message".to_owned(), "{\"a\":\n1}".to_owned())]
        );
    }

    #[test]
    fn an_endpoint_is_whole_from_the_root_or_beside_the_stream() {
        let base = "https://mcp.example.com/v1/sse?x=1";
        assert_eq!(resolve(base, "https://other.example.com/m"), "https://other.example.com/m");
        assert_eq!(resolve(base, "/messages?id=4"), "https://mcp.example.com/messages?id=4");
        assert_eq!(resolve(base, "messages?id=4"), "https://mcp.example.com/v1/messages?id=4");
        assert_eq!(resolve("http://localhost:9000", "/m"), "http://localhost:9000/m");
    }

    #[test]
    fn an_answer_is_its_result_or_its_error() {
        assert_eq!(settled(&json!({"id": 1, "result": {"ok": true}})), Ok(json!({"ok": true})));
        assert_eq!(
            settled(&json!({"id": 1, "error": {"code": -32602, "message": "Unknown tool"}})),
            Err(Failure::Answer("Unknown tool".into()))
        );
    }

    #[test]
    fn waiting_for_an_answer_passes_over_notices_and_answers_a_ping() {
        let (sender, incoming) = mpsc::channel();
        for message in [
            json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 9, "method": "ping"}),
            json!({"jsonrpc": "2.0", "id": 10, "method": "sampling/createMessage"}),
            json!({"jsonrpc": "2.0", "id": 1, "result": "an older one"}),
            json!({"jsonrpc": "2.0", "id": 2, "result": "this one"}),
        ] {
            sender.send(Incoming::Message(message)).unwrap();
        }
        let mut replies = Vec::new();
        let answer = awaited(&incoming, 2, Duration::from_secs(1), &mut |reply| replies.push(reply), None);
        assert_eq!(answer, Ok(json!("this one")));
        assert_eq!(replies[0], json!({"jsonrpc": "2.0", "id": 9, "result": {}}));
        assert_eq!(replies[1]["error"]["code"], -32601);
        // Nothing more comes: the server is taken for stopped.
        drop(sender);
        let gone = awaited(&incoming, 3, Duration::from_secs(1), &mut |_| {}, None);
        assert_eq!(gone, Err(Failure::Link("The server stopped.".into())));
    }

    #[test]
    fn curls_configuration_quotes_what_it_holds() {
        assert_eq!(config_escape("a \"b\"\\\n"), "a \\\"b\\\"\\\\\\n");
    }

    #[test]
    fn a_challenge_names_where_the_servers_sign_in_is_described() {
        let quoted = r#"Bearer realm="mcp", resource_metadata="https://mcp.test/.well-known/oauth-protected-resource""#;
        assert_eq!(resource_metadata(quoted).as_deref(), Some("https://mcp.test/.well-known/oauth-protected-resource"));
        assert_eq!(
            resource_metadata("Bearer resource_metadata=https://a.test/m, error=x").as_deref(),
            Some("https://a.test/m")
        );
        assert_eq!(resource_metadata("Bearer realm=\"mcp\""), None);
        let raw =
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer resource_metadata=\"https://a.test/m\"\r\n\r\n";
        assert_eq!(read_head(&mut raw.as_bytes()).unwrap().resource_metadata.as_deref(), Some("https://a.test/m"));
    }

    /// A server at `127.0.0.1` that answers as an MCP server does with the bearer
    /// `good` and with 401 to any other; each request's `Authorization` is pushed to the returned list.
    fn stub_server(good: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
        use std::io::Read as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut raw = Vec::new();
                let mut buffer = [0u8; 4096];
                let (head, body) = loop {
                    let Ok(read) = stream.read(&mut buffer) else { break (String::new(), String::new()) };
                    raw.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let wanted = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|n| n.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if body.len() >= wanted {
                            break (head.to_owned(), body.to_owned());
                        }
                    }
                    if read == 0 {
                        break (String::new(), String::new());
                    }
                };
                let auth = head
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("authorization: ").or_else(|| line.strip_prefix("Authorization: "))
                    })
                    .unwrap_or_default()
                    .to_owned();
                log.lock().unwrap().push(auth.clone());
                let message: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let answer = if auth != good {
                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer resource_metadata=\"https://mcp.test/meta\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                } else if message.get("id").is_none() {
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                } else {
                    let result = match message["method"].as_str() {
                        Some("tools/list") => json!({ "tools": [{ "name": "a" }, { "name": "b" }] }),
                        _ => json!({ "protocolVersion": PROTOCOL }),
                    };
                    let body = json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        (url, seen)
    }

    fn remote(url: &str) -> PlannedTransport {
        PlannedTransport::Remote {
            kind: RemoteKind::Http,
            url: url.to_owned(),
            headers: vec![("Authorization".into(), "TOKEN".into())],
        }
    }

    fn lookup(token: &'static str) -> impl Fn(&str) -> Option<String> {
        move |name| (name == "TOKEN").then(|| token.to_owned())
    }

    #[test]
    fn a_refused_token_is_replaced_with_the_apps_and_the_request_sent_again() {
        let (url, seen) = stub_server("Bearer new");
        let asked = Arc::new(Mutex::new(Vec::new()));
        let record = asked.clone();
        let ask: Ask = Arc::new(move |rejected| {
            record.lock().unwrap().push(rejected.map(str::to_owned));
            Some("Bearer new".to_owned())
        });
        let mut client = Client::connect(&remote(&url), &lookup("Bearer old"), "1", Some(ask)).unwrap();
        assert_eq!(client.tools().unwrap().len(), 2);
        // Refused once with the old token, then everything with the new one.
        assert_eq!(*asked.lock().unwrap(), [Some("Bearer old".to_owned())]);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0], "Bearer old");
        assert!(seen[1..].iter().all(|auth| auth == "Bearer new"), "{seen:?}");
        assert!(seen.len() >= 4, "{seen:?}");
    }

    #[test]
    fn a_server_that_keeps_refusing_needs_a_sign_in_and_says_where_its_described() {
        let (url, _) = stub_server("Bearer good");
        // The app has nothing newer to give.
        let none: Ask = Arc::new(|_| None);
        let failure = Client::connect(&remote(&url), &lookup("Bearer old"), "1", Some(none)).err().unwrap();
        assert_eq!(
            failure,
            Failure::Unauthorized {
                message: "The server asks for a sign-in (HTTP 401)".into(),
                metadata: Some("https://mcp.test/meta".into())
            }
        );
        // Or only the token it just refused.
        let same: Ask = Arc::new(|_| Some("Bearer old".to_owned()));
        assert!(matches!(
            Client::connect(&remote(&url), &lookup("Bearer old"), "1", Some(same)),
            Err(Failure::Unauthorized { .. })
        ));
        // Without the app to ask, the same.
        assert!(matches!(
            Client::connect(&remote(&url), &lookup("Bearer old"), "1", None),
            Err(Failure::Unauthorized { .. })
        ));
    }
}
