//! The Claude Agent SDK in the app (`ar_claude_sdk`): downloaded in the background while Claude Code is
//! installed, and waited for by whoever starts an agent on it. How it stands is in the data layer
//! ([`Pending`]), for the views.

use std::cell::Cell;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant, SystemTime};

use ar_agents::AgentKind;
use ar_claude_sdk::{Pin, Problem, Sdk, Store};
use ar_data::sync::{Connector, ConnectorStatus, Context, Outcome, Schedule, SyncError};
use ar_data::{Action, Actor, Effect, Entity, Error, Hub, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};

use crate::connectors::SharedAgent;

const CONNECTOR: &str = "claude-sdk";
const ID: &str = "claude";
/// Set (in debug builds) to a file to take the pin from, for the UI checks, which must never reach npm.
const TEST_PIN: &str = "AR_TEST_CLAUDE_SDK_PIN";
/// How often it looks whether the SDK is still there, and whether an old one can go.
const LOOK: Duration = Duration::from_hours(1);
/// How soon a download is tried again by itself without a connection: at first, and at most.
const OFFLINE: (Duration, Duration) =
    if cfg!(test) { (LOOKS_OFTEN, LOOKS_OFTEN) } else { (Duration::from_secs(5), Duration::from_secs(30)) };
const LOOKS_OFTEN: Duration = Duration::from_millis(100);
/// ... and when it failed in another way, which another try right away wouldn't change.
const FAILED: (Duration, Duration) = (Duration::from_mins(1), LOOK);

/// The SDK while it isn't there: gone once it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// Why it couldn't be downloaded, until it's asked for again or is there; none while it's downloaded.
    pub failed: Option<String>,
}

impl Entity for Pending {
    const KIND: &'static str = "claude_sdk_pending";
    fn id(&self) -> String {
        ID.to_owned()
    }
}

/// What the SDK waits for, if it isn't there.
pub fn pending(read: &Reader<'_>) -> Result<Option<Pending>, Error> {
    read.get(ID)
}

struct Record(Option<Pending>);

impl Action for Record {
    fn name(&self) -> &'static str {
        "claude_sdk.record"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let before = pending(&tx.read()).map_err(|err| Refused::Invalid(err.to_string()))?;
        match &self.0 {
            Some(now) if before.as_ref() != Some(now) => tx.put(now),
            None if before.is_some() => tx.delete::<Pending>(ID),
            _ => {}
        }
        Ok(())
    }
}

/// Who the SDK is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    /// Nobody yet.
    Background,
    /// An agent about to start.
    Agent,
    /// One that found it damaged, having started at `since`.
    Whole { since: SystemTime },
}

/// Where the SDK is kept, with one download at a time.
struct Downloads {
    store: Store,
    downloading: Mutex<()>,
}

static DOWNLOADS: LazyLock<Arc<Downloads>> = LazyLock::new(|| {
    let test = if cfg!(debug_assertions) { std::env::var_os(TEST_PIN) } else { None };
    let test = test.and_then(|path| Pin::parse(&std::fs::read_to_string(path).ok()?).ok());
    #[cfg(not(test))]
    let data = ar_store::settings::data_dir();
    #[cfg(test)]
    let data = fetched::data();
    let dir = data.join("claude-agent-sdk");
    Arc::new(Downloads::new(Store::new(dir, test.unwrap_or_else(Pin::built_in), ar_http::Http::system())))
});

impl Downloads {
    fn new(store: Store) -> Self {
        Self { store, downloading: Mutex::new(()) }
    }

    /// Whether the folder was written after `since`.
    fn written_since(&self, since: SystemTime) -> bool {
        let folder = self.store.installed().and_then(|sdk| sdk.folder.metadata().ok()?.modified().ok());
        folder.is_some_and(|written| written > since)
    }

    /// The SDK, downloaded first if it isn't there, or for one found damaged isn't newer than that.
    /// By itself, a try leaves a failure said until it works.
    fn get(&self, hub: &Hub, actor: &Actor, want: Want, stop: &dyn Fn() -> bool) -> Result<Sdk, Problem> {
        let asked = want != Want::Background;
        let there = || match want {
            Want::Whole { since } if !self.written_since(since) => None,
            _ => self.store.installed(),
        };
        let record = |pending: Option<Pending>| {
            if let Err(err) = hub.apply(actor, &Record(pending)) {
                tracing::error!("Could not save how the Claude Agent SDK stands: {err}");
            }
        };
        if asked {
            if let Some(sdk) = there() {
                return Ok(sdk);
            }
            record(Some(Pending { failed: None }));
        }
        // Another download may be under way, which is this one's too.
        let Some(_downloading) = self.lock(stop) else { return Err(Problem::Stopped) };
        if let Some(sdk) = there() {
            record(None);
            self.store.remove_old();
            return Ok(sdk);
        }
        let failed = hub.read(pending).ok().flatten().is_some_and(|pending| pending.failed.is_some());
        if asked || !failed {
            record(Some(Pending { failed: None }));
        }
        let version = &self.store.pin().version;
        match self.store.install(stop) {
            Ok(sdk) => {
                tracing::info!(version, "Downloaded the Claude Agent SDK");
                record(None);
                self.store.remove_old();
                Ok(sdk)
            }
            Err(Problem::Stopped) => {
                if asked || !failed {
                    record(None);
                }
                Err(Problem::Stopped)
            }
            Err(problem) => {
                tracing::warn!(version, ?problem, "Could not download the Claude Agent SDK");
                record(Some(Pending { failed: Some(problem.to_string()) }));
                Err(problem)
            }
        }
    }

    fn lock(&self, stop: &dyn Fn() -> bool) -> Option<MutexGuard<'_, ()>> {
        loop {
            match self.downloading.try_lock() {
                Ok(guard) => return Some(guard),
                Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) if stop() => return None,
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// [`Self::get`] on a thread of its own; dropping the future ends the download it made.
    async fn ready(self: Arc<Self>, hub: Arc<Hub>, want: Want) -> Result<Sdk, Problem> {
        let (done, got) = async_channel::bounded(1);
        let started = std::thread::Builder::new().name("claude-sdk".into()).spawn(move || {
            let sdk = self.get(&hub, &Actor::App, want, &|| done.is_closed());
            let _ = done.try_send(sdk);
        });
        if let Err(err) = started {
            return Err(Problem::Disk(err.to_string()));
        }
        got.recv().await.unwrap_or(Err(Problem::Stopped))
    }
}

/// The SDK for an agent about to start on Claude Code: at once when it's there, else once it's
/// downloaded. After a failure, calling it again tries again. Keep the [`Sdk`] while the agent runs.
pub async fn ready(hub: Arc<Hub>) -> Result<Sdk, Problem> {
    DOWNLOADS.clone().ready(hub, Want::Agent).await
}

/// [`ready`] where it's there already. Looks at the disk, and never downloads.
pub fn installed() -> Option<Sdk> {
    #[cfg(test)]
    fetched::fetch();
    DOWNLOADS.store.installed()
}

/// The SDK downloaded again, for an agent that started at `since` and found it damaged.
pub async fn repaired(hub: Arc<Hub>, since: SystemTime) -> Result<Sdk, Problem> {
    DOWNLOADS.clone().ready(hub, Want::Whole { since }).await
}

/// What the user is told when the download failed, for the `reason` in [`Pending`] or a [`Problem`].
pub fn failure(reason: &str) -> String {
    format!("Couldn't download it from Anthropic, through npm: {reason}")
}

/// Downloads the SDK while Claude Code is installed, and again by itself until it's there.
pub struct SdkConnector {
    hub: Arc<Hub>,
    downloads: Arc<Downloads>,
    /// When it looks again.
    due: Cell<Instant>,
    /// Its own tries that failed since one worked.
    failures: Cell<u32>,
}

impl SdkConnector {
    /// None without Claude Code among `agents`, those installed: then nothing is downloaded.
    pub fn of(agents: &[SharedAgent], hub: Arc<Hub>) -> Option<Self> {
        Self::with(agents, hub, || DOWNLOADS.clone())
    }

    fn with(agents: &[SharedAgent], hub: Arc<Hub>, downloads: impl FnOnce() -> Arc<Downloads>) -> Option<Self> {
        let claude = agents.iter().any(|agent| crate::connectors::detected(agent).kind == AgentKind::Claude);
        claude.then(|| Self { hub, downloads: downloads(), due: Cell::new(Instant::now()), failures: Cell::new(0) })
    }
}

/// How long to wait after the `failures`th failure in a row.
fn retry_after(problem: &Problem, failures: u32) -> Duration {
    let (first, most) = if *problem == Problem::Offline { OFFLINE } else { FAILED };
    first.saturating_mul(1 << failures.saturating_sub(1).min(16)).min(most)
}

impl Connector for SdkConnector {
    fn name(&self) -> &str {
        CONNECTOR
    }

    fn schedule(&self) -> Schedule {
        Schedule::default()
    }

    /// Whether npm can be reached shows as it's asked.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn next_pull(&self, ctx: &Context<'_>) -> Option<Instant> {
        // One that someone waited for failed since: it's tried again from here on.
        let soon = Instant::now() + OFFLINE.0;
        if self.failures.get() == 0 && self.due.get() > soon {
            let pending = ctx.read(pending).ok().flatten();
            if pending.is_some_and(|pending| pending.failed.is_some()) {
                self.due.set(soon);
            }
        }
        Some(self.due.get())
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let actor = Actor::Connector { name: CONNECTOR.to_owned() };
        let wait = match self.downloads.get(&self.hub, &actor, Want::Background, &|| ctx.is_stopping()) {
            Ok(_) => {
                self.failures.set(0);
                LOOK
            }
            Err(problem) => {
                self.failures.set(self.failures.get().saturating_add(1));
                retry_after(&problem, self.failures.get())
            }
        };
        self.due.set(Instant::now() + wait);
        Ok(Vec::new())
    }

    fn push(&self, effect: &Effect, _: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Rejected { message: format!("The Claude Agent SDK does not handle {}", effect.kind) })
    }
}

/// The SDK in the app's tests.
#[cfg(test)]
mod fetched {
    use std::path::{Path, PathBuf};

    use ar_claude_sdk::Pin;

    pub fn data() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/adapters/tests")
    }

    /// Has the real SDK in the tests' own data folder, for sessions with the stand-in for Claude Code.
    pub fn fetch() {
        static FETCHED: std::sync::Once = std::sync::Once::new();
        FETCHED.call_once(|| {
            let dir = data().join("claude-agent-sdk");
            let folder = dir.join(Pin::built_in().version);
            if folder.exists() {
                return;
            }
            std::fs::create_dir_all(&dir).unwrap();
            let next = tempfile::tempdir_in(&dir).unwrap();
            let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("adapters/fetch-sdk.sh");
            let fetched = std::process::Command::new(script).arg(next.path().join("sdk")).status().unwrap();
            assert!(fetched.success(), "adapters/fetch-sdk.sh failed");
            // Another run of the tests may have been first.
            let _ = std::fs::rename(next.path().join("sdk"), &folder);
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::{SocketAddr, TcpListener};
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Poll, Wake, Waker};

    use ar_agents::DetectedAgent;
    use ar_data::sync::Engine;

    use super::*;

    fn agents(kinds: &[AgentKind]) -> Vec<SharedAgent> {
        let agent = |kind: &AgentKind| DetectedAgent { kind: *kind, path: "agent".into(), version: None };
        kinds.iter().map(|kind| Arc::new(Mutex::new(agent(kind)))).collect()
    }

    /// An SDK as npm has it.
    fn archive(dir: &Path) -> Vec<u8> {
        let package = dir.join("package");
        std::fs::create_dir(&package).unwrap();
        std::fs::write(package.join("package.json"), r#"{"name":"sdk","version":"1.0.0"}"#).unwrap();
        std::fs::write(package.join("sdk.mjs"), "").unwrap();
        let archive = dir.join("sdk.tgz");
        assert!(
            Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(dir).arg("package").status().unwrap().success()
        );
        std::fs::read(archive).unwrap()
    }

    /// npm at `at`, which sends `archive` once `open` is let go; how often it was asked.
    fn npm(at: SocketAddr, archive: Vec<u8>, open: Arc<Mutex<()>>) -> Arc<AtomicUsize> {
        let listener = TcpListener::bind(at).unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                lines.map_while(Result::ok).find(String::is_empty);
                count.fetch_add(1, Ordering::SeqCst);
                drop(open.lock().unwrap());
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", archive.len());
                let _ = stream.write_all(&archive);
            }
        });
        asked
    }

    struct World {
        dir: tempfile::TempDir,
        hub: Arc<Hub>,
        downloads: Arc<Downloads>,
        at: SocketAddr,
        archive: Vec<u8>,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path());
        let at = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let pin = Pin {
            package: "sdk".into(),
            version: "1.0.0".into(),
            url: format!("http://{at}/sdk.tgz"),
            integrity: ar_claude_sdk::integrity(&archive),
        };
        let store = Store::new(dir.path().join("sdks"), pin, ar_http::Http::with_curl("curl"));
        World { dir, hub: Arc::new(Hub::in_memory().unwrap()), downloads: Arc::new(Downloads::new(store)), at, archive }
    }

    impl World {
        fn engine(&self) -> Engine {
            let connector =
                SdkConnector::with(&agents(&[AgentKind::Claude]), self.hub.clone(), || self.downloads.clone());
            Engine::start(&self.hub, vec![Box::new(connector.unwrap())]).unwrap()
        }

        fn pending(&self) -> Option<Pending> {
            self.hub.read(pending).unwrap()
        }

        /// A chat that starts on Claude Code.
        fn chat(&self) -> std::thread::JoinHandle<Result<Sdk, Problem>> {
            let ready = self.downloads.clone().ready(self.hub.clone(), Want::Agent);
            std::thread::spawn(|| block_on(ready))
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut future = std::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut std::task::Context::from_waker(&waker)) {
                Poll::Ready(value) => return value,
                Poll::Pending => std::thread::park(),
            }
        }
    }

    fn until(what: &str, mut is: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !is() {
            assert!(Instant::now() < deadline, "never {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn nothing_is_downloaded_without_claude_code() {
        let hub = || Arc::new(Hub::in_memory().unwrap());
        let never = || -> Arc<Downloads> { panic!("it looked for the SDK") };
        assert!(SdkConnector::with(&agents(&[]), hub(), never).is_none());
        assert!(SdkConnector::with(&agents(&[AgentKind::Codex, AgentKind::Hub]), hub(), never).is_none());
    }

    #[test]
    fn chats_wait_for_the_one_download_and_go_on() {
        let world = world();
        // What another version of the app left.
        let old = world.dir.path().join("sdks/0.9.0");
        std::fs::create_dir_all(&old).unwrap();
        let open = Arc::new(Mutex::new(()));
        let held = open.lock().unwrap();
        let asked = npm(world.at, world.archive.clone(), open.clone());
        let _engine = world.engine();
        until("downloading", || asked.load(Ordering::SeqCst) == 1);
        let chats = [world.chat(), world.chat()];
        std::thread::sleep(Duration::from_millis(100));
        assert!(chats.iter().all(|chat| !chat.is_finished()));
        assert_eq!(world.pending(), Some(Pending { failed: None }));
        drop(held);
        for chat in chats {
            assert_eq!(chat.join().unwrap().unwrap().folder, world.dir.path().join("sdks/1.0.0"));
        }
        until("done", || world.pending().is_none() && !old.exists());
        // The next one has it at once.
        world.chat().join().unwrap().unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failure_is_said_until_the_connection_is_back() {
        let world = world();
        let _engine = world.engine();
        let failed = || world.pending().is_some_and(|pending| pending.failed.is_some());
        until("failed", failed);
        // A chat is told, and its own try leaves it said.
        assert_eq!(world.chat().join().unwrap().unwrap_err(), Problem::Offline);
        until("said", failed);
        // Tries by itself don't take it back before one works.
        for _ in 0..50 {
            assert!(failed());
            std::thread::sleep(Duration::from_millis(5));
        }
        npm(world.at, world.archive.clone(), Arc::default());
        until("there by itself", || world.pending().is_none());
        assert!(world.downloads.store.installed().is_some());
    }

    #[test]
    fn a_failure_is_tried_again_when_a_chat_asks() {
        let world = world();
        assert_eq!(world.chat().join().unwrap().unwrap_err(), Problem::Offline);
        assert_eq!(world.pending(), Some(Pending { failed: Some("no connection".into()) }));
        npm(world.at, world.archive.clone(), Arc::default());
        world.chat().join().unwrap().unwrap();
        assert_eq!(world.pending(), None);
    }

    #[test]
    fn a_damaged_one_is_downloaded_again_once_for_all_that_found_it() {
        let world = world();
        let asked = npm(world.at, world.archive.clone(), Arc::default());
        world.chat().join().unwrap().unwrap();
        let program = world.dir.path().join("sdks/1.0.0/sdk.mjs");
        std::fs::write(&program, "damaged").unwrap();
        let since = SystemTime::now();
        std::thread::sleep(Duration::from_millis(20));
        for _ in 0..2 {
            block_on(world.downloads.clone().ready(world.hub.clone(), Want::Whole { since })).unwrap();
        }
        assert_eq!(std::fs::read_to_string(program).unwrap(), "");
        assert_eq!((asked.load(Ordering::SeqCst), world.pending()), (2, None));
    }

    #[test]
    fn a_chat_that_no_longer_waits_ends_its_download() {
        let world = world();
        let open = Arc::new(Mutex::new(()));
        let _held = open.lock().unwrap();
        let asked = npm(world.at, world.archive.clone(), open.clone());
        let mut ready = Box::pin(world.downloads.clone().ready(world.hub.clone(), Want::Agent));
        assert!(ready.as_mut().poll(&mut std::task::Context::from_waker(Waker::noop())).is_pending());
        until("downloading", || asked.load(Ordering::SeqCst) == 1);
        drop(ready);
        until("stopped", || world.downloads.downloading.try_lock().is_ok() && world.pending().is_none());
        assert!(world.downloads.store.installed().is_none());
    }

    #[test]
    fn it_waits_longer_after_each_failure() {
        let failed = |failures| retry_after(&Problem::WrongFile, failures);
        assert_eq!([failed(1), failed(2), failed(3)], [1, 2, 4].map(Duration::from_mins));
        assert_eq!(failed(100), LOOK);
        assert_eq!(retry_after(&Problem::Offline, 100), OFFLINE.1);
    }
}
