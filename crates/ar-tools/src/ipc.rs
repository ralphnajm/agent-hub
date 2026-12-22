//! How the agents' tool server reaches the running app: a local socket the
//! app listens on (a Unix socket, or a named pipe on Windows), one JSON
//! request and one JSON answer per connection.
//!
//! The tool server asks which folder a thread works in now, asks the app to
//! show a file to the user or set the plan, and passes on the task tools'
//! calls, which only the app can answer.

use std::io::{BufRead as _, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::keys::Key;

/// An access token on its way between the app and the gateway: its `Debug`
/// output hides it, so no log line can carry it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Token(pub String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(…)")
    }
}

/// What the tool server asks the app, about the thread `thread`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// The folder the thread works in now.
    Workspace { thread: String },
    /// Show `path` (relative to the thread's folder) in the thread's file viewer.
    Reveal { thread: String, path: String, line: Option<u32> },
    /// The thread's plan, whole, as the agent set it.
    Plan { thread: String, steps: Vec<ar_agents::PlanStep> },
    /// A call of a task tool (see [`crate::tasks`]), by the agent of `thread`.
    Task { thread: String, tool: String, arguments: serde_json::Value },
    /// The gateway's server `server` refused its token `rejected` (none if it had none): the token to use now.
    McpToken { server: String, rejected: Option<Token> },
    /// Another launch of the app: come to the front, opening `repo` if it names one.
    Activate { repo: Option<PathBuf> },
    /// A script's note to its bot (`agent-hub notify`), from the script `from` if it says which.
    Notify { thread: String, text: String, from: Option<String> },
    /// A call of the tool `tool` of the user's MCP server `server` (`agent-hub call <server>.<tool>`)
    /// by a bot's script (`from` names it), which the app makes.
    McpCall { thread: String, server: String, tool: String, arguments: serde_json::Value, from: Option<String> },
    /// The tools of the MCP servers that are on, for a bot's scripts (`agent-hub call --list`).
    McpTools { thread: String },
}

impl Request {
    /// The thread the request is about, if it names one.
    pub fn thread(&self) -> Option<&str> {
        match self {
            Self::Workspace { thread }
            | Self::Reveal { thread, .. }
            | Self::Plan { thread, .. }
            | Self::Task { thread, .. }
            | Self::Notify { thread, .. }
            | Self::McpCall { thread, .. }
            | Self::McpTools { thread } => Some(thread),
            Self::McpToken { .. } | Self::Activate { .. } => None,
        }
    }

    /// The same request, about `to` instead.
    #[must_use]
    pub fn with_thread(mut self, to: String) -> Self {
        if let Self::Workspace { thread }
        | Self::Reveal { thread, .. }
        | Self::Plan { thread, .. }
        | Self::Task { thread, .. }
        | Self::Notify { thread, .. }
        | Self::McpCall { thread, .. }
        | Self::McpTools { thread } = &mut self
        {
            *thread = to;
        }
        self
    }
}

/// A request as it travels: with the key of the bot whose script sends it, if
/// any (see [`crate::keys`]). Without one it's the same JSON as a bare request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Key>,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Workspace {
        folder: PathBuf,
    },
    Done,
    /// A server's token, from the sign-in the user made in the app.
    Token {
        token: Token,
    },
    /// There is no sign-in to refresh: the user signs in again.
    NeedsSignIn,
    /// What a tool answers.
    Text {
        text: String,
    },
    Error {
        message: String,
    },
    /// The app won't do it: the key isn't valid, the bot is paused or over its limit, or what it
    /// asks isn't allowed to it. (Unlike `Error`, which is a failure of what was asked.)
    Refused {
        message: String,
    },
}

/// The app refused a request (see [`Response::Refused`]): `agent-hub` exits with a code of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Where this app process listens: a socket in the runtime folder, or on
/// Windows a named pipe.
pub fn socket_path() -> PathBuf {
    socket_path_of(std::process::id())
}

/// Where the app process `pid` listens.
pub fn socket_path_of(pid: u32) -> PathBuf {
    if cfg!(windows) {
        return PathBuf::from(format!(r"\\.\pipe\agent-hub-{pid}"));
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(std::env::temp_dir);
    dir.join(format!("agent-hub-{pid}.sock"))
}

/// A request the app received, with where its answer goes.
pub type Incoming = (Envelope, async_channel::Sender<Response>);

/// How the running app is reached.
#[derive(Debug, Clone)]
pub enum App {
    /// Another process's way: the app listens there.
    Socket(PathBuf),
    /// The app's own: its requests, as those of the socket arrive.
    Itself(async_channel::Sender<Incoming>),
}

impl App {
    /// Asks the app, as the bot `key` belongs to when there's one. Blocks until it
    /// answers, so within the app never call it on the UI thread, which answers.
    pub fn ask(&self, key: Option<&Key>, request: &Request) -> Result<Response> {
        match self {
            Self::Socket(path) => ask_as(path, key, request),
            Self::Itself(requests) => {
                let (answer, answered) = async_channel::bounded(1);
                requests.send_blocking((Envelope { key: key.cloned(), request: request.clone() }, answer))?;
                Ok(answered.recv_blocking()?)
            }
        }
    }
}

/// Listens on `path` until dropped, removing the socket then.
pub struct Listener {
    path: PathBuf,
}

impl Drop for Listener {
    fn drop(&mut self) {
        // A named pipe goes with the process; a socket file stays unless removed.
        if cfg!(unix) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Answers one connection: reads its request, hands it to the app through
/// `sender`, and writes back the app's answer.
fn answer<S: Read + Write>(stream: S, sender: &async_channel::Sender<Incoming>) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let response = match serde_json::from_str::<Envelope>(&line) {
        Ok(envelope) => {
            let (answer, answered) = async_channel::bounded(1);
            if sender.send_blocking((envelope, answer)).is_err() {
                return;
            }
            answered.recv_blocking().unwrap_or(Response::Error { message: "The app didn't answer".into() })
        }
        Err(err) => Response::Error { message: format!("Bad request: {err}") },
    };
    let _ = writeln!(reader.get_mut(), "{}", serde_json::to_string(&response).unwrap_or_default());
}

/// Sends `request` over `stream` and reads the answer.
fn exchange<S: Read + Write>(mut stream: S, request: &Envelope) -> Result<Response> {
    writeln!(stream, "{}", serde_json::to_string(request)?)?;
    stream.flush()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

/// How long the tool server waits for the app's answer on a Unix socket.
#[cfg(unix)]
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Starts listening on `path`; requests are sent on through `sender`.
#[cfg(unix)]
pub fn listen(path: &Path, sender: async_channel::Sender<Incoming>) -> Result<Listener> {
    use std::os::unix::net::UnixListener;

    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::thread::Builder::new().name("app-socket".into()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let sender = sender.clone();
            std::thread::spawn(move || answer(stream, &sender));
        }
    })?;
    Ok(Listener { path: path.to_path_buf() })
}

/// Starts listening on the named pipe `path`; requests are sent on through `sender`.
#[cfg(windows)]
pub fn listen(path: &Path, sender: async_channel::Sender<Incoming>) -> Result<Listener> {
    use interprocess::local_socket::prelude::*;
    use interprocess::local_socket::{GenericFilePath, ListenerOptions};

    let name = path.as_os_str().to_fs_name::<GenericFilePath>()?;
    let listener = ListenerOptions::new().name(name).create_sync()?;
    std::thread::Builder::new().name("app-pipe".into()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let sender = sender.clone();
            std::thread::spawn(move || answer(stream, &sender));
        }
    })?;
    Ok(Listener { path: path.to_path_buf() })
}

#[cfg(not(any(unix, windows)))]
pub fn listen(_path: &Path, _sender: async_channel::Sender<Incoming>) -> Result<Listener> {
    anyhow::bail!("The agents' tools can't reach the app on this system")
}

#[cfg(unix)]
fn send(path: &Path, request: &Envelope) -> Result<Response> {
    let stream = std::os::unix::net::UnixStream::connect(path)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    exchange(stream, request)
}

#[cfg(windows)]
fn send(path: &Path, request: &Envelope) -> Result<Response> {
    use interprocess::local_socket::GenericFilePath;
    use interprocess::local_socket::prelude::*;

    let stream = LocalSocketStream::connect(path.as_os_str().to_fs_name::<GenericFilePath>()?)?;
    // Interprocess's synchronous Windows pipes reject socket I/O timeouts.
    exchange(stream, request)
}

#[cfg(not(any(unix, windows)))]
fn send(_path: &Path, _request: &Envelope) -> Result<Response> {
    anyhow::bail!("The app can't be reached on this system")
}

/// Asks the app listening on `path`.
pub fn ask(path: &Path, request: &Request) -> Result<Response> {
    send(path, &Envelope { key: None, request: request.clone() })
}

/// Asks the app listening on `path`, as the bot `key` belongs to when there's one.
pub fn ask_as(path: &Path, key: Option<&Key>, request: &Request) -> Result<Response> {
    send(path, &Envelope { key: key.cloned(), request: request.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_and_answers_over_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = if cfg!(windows) {
            PathBuf::from(format!(r"\\.\pipe\agent-hub-test-{}", std::process::id()))
        } else {
            dir.path().join("app.sock")
        };
        let (sender, requests) = async_channel::unbounded();
        let listener = listen(&path, sender.clone()).unwrap();
        std::thread::spawn(move || {
            while let Ok((Envelope { key, request }, answer)) = requests.recv_blocking() {
                let response = match request {
                    Request::Workspace { thread } => {
                        Response::Workspace { folder: PathBuf::from(format!("/w/{thread}")) }
                    }
                    Request::Reveal { .. } | Request::Plan { .. } | Request::Activate { .. } => Response::Done,
                    Request::Notify { text, .. } => Response::Text { text: format!("{text} {}", key.is_some()) },
                    Request::McpToken { server, .. } => Response::Token { token: Token(server) },
                    Request::Task { tool, .. } | Request::McpCall { tool, .. } => Response::Text { text: tool },
                    Request::McpTools { .. } => Response::Refused { message: "no".into() },
                };
                answer.send_blocking(response).unwrap();
            }
        });
        let workspace = ask(&path, &Request::Workspace { thread: "t1".into() }).unwrap();
        assert_eq!(workspace, Response::Workspace { folder: "/w/t1".into() });
        let reveal = Request::Reveal { thread: "t1".into(), path: "a.rs".into(), line: Some(3) };
        assert_eq!(ask(&path, &reveal).unwrap(), Response::Done);
        let task = Request::Task { thread: "t1".into(), tool: "task_get".into(), arguments: serde_json::json!({}) };
        assert_eq!(ask(&path, &task).unwrap(), Response::Text { text: "task_get".into() });
        let activate = Request::Activate { repo: Some("/p".into()) };
        assert_eq!(ask(&path, &activate).unwrap(), Response::Done);
        // A key travels beside the request; without one the JSON is a bare request.
        let notify = Request::Notify { thread: "t1".into(), text: "hi".into(), from: None };
        assert_eq!(ask(&path, &notify).unwrap(), Response::Text { text: "hi false".into() });
        let key = Key::new("k");
        assert_eq!(ask_as(&path, Some(&key), &notify).unwrap(), Response::Text { text: "hi true".into() });
        assert!(!serde_json::to_string(&Envelope { key: None, request: notify.clone() }).unwrap().contains("key"));
        assert!(serde_json::from_str::<Envelope>(r#"{"op":"workspace","thread":"t"}"#).unwrap().key.is_none());
        // The app's own way gets the same answers, without the socket.
        let app = App::Itself(sender);
        assert_eq!(app.ask(None, &task).unwrap(), Response::Text { text: "task_get".into() });
        assert_eq!(app.ask(Some(&key), &notify).unwrap(), Response::Text { text: "hi true".into() });
        drop(listener);
        // A socket goes with its listener; a named pipe with the process.
        if cfg!(unix) {
            assert!(!path.exists());
            assert!(ask(&path, &reveal).is_err());
        }
    }
}
