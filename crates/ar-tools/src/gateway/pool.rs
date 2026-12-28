//! The user's MCP servers as the app itself holds them open ([`Pool`]): for
//! the threads of Agent Hub's own agent, and for the scripts of its bots.
//!
//! **Which connection a call takes.** MCP has no reliable way for a server to
//! say it keeps state for its connection, so each thread gets a connection of
//! its own, started in its folder: no thread disturbs another's. Two
//! exceptions share one: a server the user said to share
//! ([`PoolServer::shared`]), and one at a URL that gives out no session id,
//! which has nothing to keep. A call that names no thread ([`Pool::call`])
//! takes the shared one.
//!
//! A connection is made at the first call that needs it and stays until it's
//! left idle ([`Pool::close_idle`]), its thread is done with
//! ([`Pool::close_thread`]) or its server changes ([`Pool::set`], one server
//! at a time). A thread's next answer over a new one says so ([`Connected`]).
//! Programs are started supervised (`ar_agents::supervisor`), so none outlives
//! the app.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use ar_agents::mcp::{Planned, PlannedTransport, expand};

use super::client::{Ask, Client, Failure, Watch};
use super::{CALL, Owner, ToolInfo, locked, reason_of};

/// One server as a [`Pool`] is to reach it.
#[derive(Clone)]
pub struct PoolServer {
    pub planned: Planned,
    /// The values of the variables its transport names.
    pub values: Vec<(String, String)>,
    /// Where a token the server refuses is replaced.
    pub ask: Option<Ask>,
    /// Whether every thread has the one connection to it.
    pub shared: bool,
    /// What it's started with, as one number: another closes its connections.
    pub fingerprint: u64,
}

/// The thread a call is made for.
#[derive(Debug, Clone, Copy)]
pub struct Caller<'a> {
    pub thread: &'a str,
    /// Where a program of its own connection starts, unless it has a folder.
    pub folder: &'a Path,
    /// What a program of its own connection may be told of the thread.
    pub owner: &'a Owner,
}

/// What follows a call while it runs.
pub struct Follow<'a> {
    /// Set to give up on the call: the server is told to stop.
    pub cancel: &'a AtomicBool,
    /// Told what the server says of how far it got.
    pub progress: &'a mut dyn FnMut(String),
}

/// A server's answer to a thread's call.
#[derive(Debug)]
pub struct Answered {
    /// Its own result (`content`, `isError`, `structuredContent`).
    pub result: Value,
    /// When it's the first answer the thread has had over this connection.
    pub connected: Option<Connected>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Connected {
    /// What the server says about using it, if anything.
    pub instructions: Option<String>,
    /// The thread had a connection before: what the server held for it is gone.
    pub again: bool,
}

struct Server {
    given: Mutex<PoolServer>,
    /// It gave out no session id: every caller takes the shared connection.
    stateless: AtomicBool,
    /// Its connections, by thread; none for the shared one.
    links: Mutex<HashMap<Option<String>, Arc<Slot>>>,
    /// The connection each thread last had an answer over.
    told: Mutex<HashMap<String, u64>>,
}

struct Slot {
    /// Held for the length of a call.
    link: Mutex<Option<Open>>,
    used: Mutex<Instant>,
}

struct Open {
    client: Client,
    /// The folder of the thread it was made for.
    folder: Option<PathBuf>,
    /// Tells it from the connections before it.
    number: u64,
}

/// The user's MCP servers held open for calls.
pub struct Pool {
    version: String,
    /// Whom a connection that's no thread's own is for.
    common: Owner,
    servers: Mutex<Vec<(String, Arc<Server>)>>,
    /// How long a tool has to answer.
    limit: Duration,
    opened: AtomicU64,
}

/// Why a call that was stopped has no answer.
const STOPPED: &str = "Stopped";

/// What a call did with the connection it held.
enum Taken {
    Done(Result<Value, Failure>),
    /// It's made beside it, the connection let go.
    Beside(Box<Client>),
}

/// The lock on `mutex`, waited for until `cancel` is set.
fn lock_unless<'a, T>(mutex: &'a Mutex<T>, cancel: &AtomicBool) -> Option<MutexGuard<'a, T>> {
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if cancel.load(Ordering::Relaxed) => return None,
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

impl Pool {
    /// An empty pool, as version `version` of the app, whose shared
    /// connections are for `common`.
    pub fn new(version: &str, common: Owner) -> Self {
        Self { version: version.to_owned(), common, servers: Mutex::default(), limit: CALL, opened: AtomicU64::new(0) }
    }

    /// [`Pool::new`], whose tools have `limit` to answer.
    #[must_use]
    pub fn within(mut self, limit: Duration) -> Self {
        self.limit = limit;
        self
    }

    /// Has the pool reach `servers`, in this order. One that's as it was keeps
    /// its connections (and takes the new values for those made from now on);
    /// one that changed or is gone loses them, once their calls are done.
    pub fn set(&self, servers: Vec<PoolServer>) {
        let mut current = locked(&self.servers);
        let before = std::mem::take(&mut *current);
        for given in servers {
            let name = given.planned.name.clone();
            let same = before.iter().find(|(known, _)| *known == name).map(|(_, server)| server);
            let server = match same {
                Some(server) if locked(&server.given).fingerprint == given.fingerprint => {
                    *locked(&server.given) = given;
                    server.clone()
                }
                old => Arc::new(Server {
                    given: Mutex::new(given),
                    stateless: AtomicBool::new(false),
                    links: Mutex::default(),
                    // Who had a connection is told the next one is new.
                    told: Mutex::new(old.map_or_default(|old| locked(&old.told).clone())),
                }),
            };
            current.push((name, server));
        }
    }

    /// The names of the servers, in the order they were given.
    pub fn names(&self) -> Vec<String> {
        locked(&self.servers).iter().map(|(name, _)| name.clone()).collect()
    }

    fn server(&self, name: &str) -> Result<Arc<Server>, String> {
        let found = locked(&self.servers).iter().find(|(known, _)| known == name).map(|(_, server)| server.clone());
        found.ok_or_else(|| {
            format!("There's no MCP server named {name} here. The servers: {}.", self.names().join(", "))
        })
    }

    /// Calls `tool` of `server` with `arguments` over the shared connection:
    /// the server's own result (its `content`, and `isError` if the tool
    /// failed).
    ///
    /// # Errors
    /// Why there's no answer: no such server, or it isn't available.
    pub fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        let cancel = AtomicBool::new(false);
        let follow = Follow { cancel: &cancel, progress: &mut |_| {} };
        self.answer(server, tool, arguments, None, follow).map(|answered| answered.result)
    }

    /// Calls `tool` of `server` for the thread `caller`, over its connection.
    ///
    /// # Errors
    /// Why there's no answer: no such server, it isn't available, or the call
    /// was stopped or ran out of time.
    pub fn call_for(
        &self,
        caller: Caller<'_>,
        server: &str,
        tool: &str,
        arguments: &Value,
        follow: Follow<'_>,
    ) -> Result<Answered, String> {
        self.answer(server, tool, arguments, Some(caller), follow)
    }

    fn answer(
        &self,
        name: &str,
        tool: &str,
        arguments: &Value,
        caller: Option<Caller<'_>>,
        follow: Follow<'_>,
    ) -> Result<Answered, String> {
        let server = self.server(name)?;
        let Follow { cancel, progress } = follow;
        let mut watch = Watch { cancel, progress };
        let limit = self.limit;
        let (slot, taken) = self.with_open(&server, name, caller, watch.cancel, |link| {
            let open = link.as_mut()?;
            let about = (open.number, open.client.instructions.clone());
            // A connection that holds nothing takes calls side by side.
            if let Some(beside) = open.client.beside() {
                return Some((about, Taken::Beside(Box::new(beside))));
            }
            let answered = open.client.call(tool, arguments, limit, Some(&mut watch));
            if matches!(answered, Err(Failure::Link(_) | Failure::Unauthorized { .. })) {
                // Made again at the next use.
                *link = None;
            }
            Some((about, Taken::Done(answered)))
        })?;
        let Some(((number, instructions), taken)) = taken else { return Err(STOPPED.into()) };
        let answered = match taken {
            Taken::Done(answered) => answered,
            Taken::Beside(mut client) => client.call(tool, arguments, limit, Some(&mut watch)),
        };
        *locked(&slot.used) = Instant::now();
        let result = match answered {
            Ok(result) => result,
            Err(Failure::Answer(message)) => return Err(message),
            Err(Failure::Cancelled) => return Err(STOPPED.into()),
            Err(failure) => return Err(format!("The MCP server {name} failed: {}", reason_of(&failure))),
        };
        let connected = caller.and_then(|caller| {
            let before = locked(&server.told).insert(caller.thread.to_owned(), number);
            let again = before.is_some() && !server.stateless.load(Ordering::Relaxed);
            (before != Some(number)).then_some(Connected { instructions, again })
        });
        Ok(Answered { result, connected })
    }

    /// Does `act` with the connection `caller` takes to `server`, made if it
    /// isn't up and held meanwhile; the connection's place, and what came of it.
    fn with_open<T>(
        &self,
        server: &Server,
        name: &str,
        caller: Option<Caller<'_>>,
        cancel: &AtomicBool,
        act: impl FnOnce(&mut Option<Open>) -> T,
    ) -> Result<(Arc<Slot>, T), String> {
        loop {
            let given = locked(&server.given).clone();
            let own = caller.filter(|_| !given.shared && !server.stateless.load(Ordering::Relaxed));
            let slot = server.slot(own.map(|caller| caller.thread.to_owned()));
            let mut link = lock_unless(&slot.link, cancel).ok_or_else(|| STOPPED.to_owned())?;
            *locked(&slot.used) = Instant::now();
            let folder = own.map(|caller| caller.folder.to_path_buf());
            // A thread whose folder moved has its server started again there.
            if link.as_ref().is_some_and(|open| open.folder != folder) {
                *link = None;
            }
            if link.is_none() {
                let mut transport = given.planned.transport.clone();
                if let PlannedTransport::Stdio { args, cwd, .. } = &mut transport {
                    if cwd.is_none() {
                        cwd.clone_from(&folder);
                    }
                    let owner = own.map_or(&self.common, |caller| caller.owner);
                    for arg in args {
                        *arg = expand(arg, &|variable| owner.variable(variable));
                    }
                }
                let values = given.values;
                let lookup =
                    |variable: &str| values.iter().find(|(known, _)| known == variable).map(|(_, value)| value.clone());
                let client = Client::open(&transport, &lookup, &self.version, given.ask, true)
                    .map_err(|failure| format!("The MCP server {name} isn't available: {}", reason_of(&failure)))?;
                let number = self.opened.fetch_add(1, Ordering::Relaxed);
                *link = Some(Open { client, folder, number });
            }
            // Found to hold nothing: it's the one every caller takes.
            if own.is_some() && link.as_ref().is_some_and(|open| open.client.beside().is_some()) {
                server.stateless.store(true, Ordering::Relaxed);
                // No thread's folder is the shared one's, or it would be made again there.
                let made = link.take().map(|open| Open { folder: None, ..open });
                if let Ok(mut shared) = server.slot(None).link.try_lock()
                    && shared.is_none()
                {
                    *shared = made;
                }
                continue;
            }
            let done = act(&mut link);
            drop(link);
            return Ok((slot, done));
        }
    }

    /// The tools `server` has, starting it if it isn't up.
    ///
    /// # Errors
    /// No such server, or it isn't available.
    pub fn tools(&self, server: &str) -> Result<Vec<ToolInfo>, String> {
        let found = self.server(server)?;
        let cancel = AtomicBool::new(false);
        let (_, listed) = self.with_open(&found, server, None, &cancel, |link| {
            let listed = link.as_mut()?.client.tools();
            if listed.is_err() {
                *link = None;
            }
            Some(listed)
        })?;
        listed
            .ok_or_else(|| STOPPED.to_owned())?
            .map(|tools| tools.into_iter().map(ToolInfo::from).collect())
            .map_err(|failure| format!("The MCP server {server} isn't available: {}", reason_of(&failure)))
    }

    /// Every server with its tools, as `agent-hub call --list` shows them: `{"servers": [...]}`, each
    /// with its `server` name and its `tools`, or why it's `unavailable`. Starts those that aren't up.
    pub fn listing(&self) -> Value {
        let servers: Vec<Value> = self
            .names()
            .into_iter()
            .map(|server| match self.tools(&server) {
                Ok(tools) => {
                    let tools: Vec<Value> = tools
                        .into_iter()
                        .map(|tool| {
                            json!({ "name": tool.name, "description": tool.description, "input_schema": tool.schema })
                        })
                        .collect();
                    json!({ "server": server, "tools": tools })
                }
                Err(reason) => json!({ "server": server, "unavailable": reason }),
            })
            .collect();
        json!({ "servers": servers })
    }

    fn each(&self) -> Vec<Arc<Server>> {
        locked(&self.servers).iter().map(|(_, server)| server.clone()).collect()
    }

    /// Stops the connections that haven't been used for `idle` and aren't in
    /// the middle of a call.
    pub fn close_idle(&self, idle: Duration) {
        for server in self.each() {
            let slots: Vec<Arc<Slot>> = locked(&server.links).values().cloned().collect();
            for slot in slots {
                if locked(&slot.used).elapsed() >= idle
                    && let Ok(mut link) = slot.link.try_lock()
                {
                    *link = None;
                }
            }
        }
    }

    /// Lets go of the connections of the thread `thread`: those in the middle
    /// of a call end with it.
    pub fn close_thread(&self, thread: &str) {
        for server in self.each() {
            locked(&server.links).remove(&Some(thread.to_owned()));
        }
    }

    /// Stops every connection, those in the middle of a call once it's done.
    pub fn close(&self) {
        for server in self.each() {
            locked(&server.links).clear();
        }
    }
}

impl Server {
    fn slot(&self, key: Option<String>) -> Arc<Slot> {
        locked(&self.links)
            .entry(key)
            .or_insert_with(|| Arc::new(Slot { link: Mutex::new(None), used: Mutex::new(Instant::now()) }))
            .clone()
    }
}
