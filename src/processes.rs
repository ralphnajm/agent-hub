//! The processes agents and bots start through the app, and the apps the user runs, carried out: the
//! `processes` connector on the sync engine starts and stops them
//! (`ar_pty::run`) as the actions written first ask (`ar_store::processes`),
//! and records what each did; the app stops them all as it quits, and at its
//! start marks those a run that ended without quitting left, and forgets
//! the processes and logs older than a week.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use ar_agents::{background, supervisor};
use ar_data::sync::{Connector, ConnectorStatus, Context, Outcome, Schedule, SyncError};
use ar_data::{Action, Actor, Effect, Hub};
use ar_pty::plain::Ended;
use ar_repo::git::Repo;
use ar_repo::worktree;
use ar_store::apps::{self, AppAction, AppFolder};
use ar_store::automations;
use ar_store::processes::{self, AppRun, CONNECTOR, CopyOf, GRACE, Process, ProcessAction, Status};
use ar_tasks::code::{self, CopyAction, WorkCopy};

use crate::clock::now;

/// How long processes have to end as the app quits before they're killed.
const QUIT_GRACE: Duration = Duration::from_secs(3);

/// The processes, as the sync engine's connector: it carries out the starts
/// and stops queued for it, and records what happens to each process as it
/// happens, from the threads that follow it.
pub struct ProcessConnector {
    hub: Arc<Hub>,
    /// The folder of the processes' logs.
    logs: PathBuf,
}

impl ProcessConnector {
    pub fn new(hub: Arc<Hub>) -> Self {
        Self { hub, logs: processes::logs_dir() }
    }

    fn start(&self, process: &Process, ctx: &Context<'_>) -> Result<(), SyncError> {
        let (id, run) = (process.id.clone(), process.run);
        let mut env = process.env.clone();
        if let Some(script) = &process.script {
            // A bot's script: the file must really be in its scripts/, and it gets the bot's key (here,
            // as it starts, so no key is ever stored).
            let ready = automations::resolve_script(&process.folder, &script.script).and_then(|_| {
                crate::bot_keys::script_env(&script.bot).ok_or_else(|| "The bot has no key (any more)".to_owned())
            });
            match ready {
                Ok(more) => env.extend(more),
                Err(message) => {
                    tracing::warn!(process = id, "Couldn't start a script: {message}");
                    ctx.apply(&ProcessAction::Failed { id, run, message })?;
                    return Ok(());
                }
            }
        }
        let shell = process.wake.as_ref().map_or_default(|wake| wake.shell.clone());
        if process.wake.is_some() {
            // As the agent's own shell runs commands, and with a bot's key, here too never stored.
            env.push(("PAGER".to_owned(), "cat".to_owned()));
            if let Some(bot) = process.by.strip_prefix("bot:") {
                env.extend(crate::bot_keys::script_env(bot).unwrap_or_default());
            }
        }
        let log = self.logs.join(format!("{id}.log"));
        // An app's own command, or the one to run first in its folder.
        let mut command = process.command.clone();
        let mut folder = process.folder.clone();
        let mut sets_up = false;
        if let Some(app) = &process.app {
            let ready = match ready_code(app, ctx)? {
                Ok(()) => ready_folder(app, &self.logs, ctx)?,
                Err(why) => Err(why),
            };
            match ready {
                Ok(kept) => {
                    env.push(("PORT".to_owned(), kept.port.to_string()));
                    env.push(app_mark(&log));
                    if let Some(first) = app.first.as_ref().filter(|first| kept.ready.as_ref() != Some(first)) {
                        (command, folder, sets_up) = (first.clone(), app.folder.clone(), true);
                    }
                }
                Err(message) => {
                    ctx.apply(&ProcessAction::Failed { id, run, message })?;
                    return Ok(());
                }
            }
        }
        let spec = ar_pty::Spec {
            shell: background::shell(shell),
            id: process.id.clone(),
            run: process.run,
            heading: process.app.is_some().then(|| format!("$ {command}")),
            command,
            folder,
            env,
            log: log.clone(),
        };
        let (hub, sink_id, is_app) = (self.hub.clone(), id.clone(), process.app.is_some());
        let started = ar_pty::run::start(spec, move |event| {
            let id = sink_id.clone();
            let action = match event {
                // The first command's isn't the app's.
                ar_pty::Event::Url(_) if sets_up => return,
                ar_pty::Event::Url(url) => ProcessAction::Url { id, run, url },
                ar_pty::Event::Exited { code, signal } => {
                    if is_app {
                        // Before its end is recorded: another may wait for its ports.
                        supervisor::end_marked(&[mark_of(&log)], GRACE);
                    }
                    tracing::info!(process = id, code, signal, "A process ended");
                    // The last lines it wrote, for a script's run to show.
                    let tail = ar_pty::log::tail(&log, SCRIPT_TAIL).map_or_default(|read| read.lines);
                    if sets_up && code == Some(0) {
                        ProcessAction::SetUp { id, run }
                    } else {
                        ProcessAction::Exited { id, run, code, signal, tail }
                    }
                }
            };
            record(&hub, &action);
        });
        match started {
            Ok(pid) => {
                tracing::info!(process = process.id, pid, command = process.command, "Started a process");
                ctx.apply(&ProcessAction::Started { id: process.id.clone(), run, pid })?;
                // Stopped while it was being started.
                let now = ctx.read(|read| processes::get(read, &process.id))?;
                if now.is_none_or(|now| now.run == run && !now.status.is_live()) {
                    ar_pty::run::stop(&process.id, GRACE);
                }
                if let Some(script) = &process.script {
                    time_out(
                        self.hub.clone(),
                        process.id.clone(),
                        run,
                        Duration::from_secs(u64::from(script.timeout_minutes) * 60),
                    );
                }
            }
            Err(err) => {
                tracing::warn!(process = process.id, "Couldn't start a process: {err:#}");
                ctx.apply(&ProcessAction::Failed { id: id.clone(), run, message: format!("{err:#}") })?;
            }
        }
        Ok(())
    }
}

/// Makes sure that what `app` runs is the user's own code or code they agreed to, as git has it now whatever the views
/// showed, and has it checked out where the folder is made for it. Or why it can't run. Nothing of it ran before this,
/// its checkout and its command to run first included.
fn ready_code(app: &AppRun, ctx: &Context<'_>) -> Result<Result<(), String>, SyncError> {
    let Some(copy) = &app.copy else {
        // Outside a repository, or before its first commit, there's nobody else's.
        let Ok(repo) = Repo::discover(&app.folder) else { return Ok(Ok(())) };
        let Some(head) = repo.head() else { return Ok(Ok(())) };
        return Ok(ctx.read(|read| code::check(read, &repo.makers(&head), None))?);
    };
    let Ok(repo) = Repo::discover(&app.repo) else {
        return Ok(Err(format!("There's no repository at {}", app.repo.display())));
    };
    let makers = repo.makers(&copy.commit);
    if let Err(why) = ctx.read(|read| code::check(read, &makers, Some(&copy.review)))? {
        return Ok(Err(why));
    }
    check_out(app, copy, ctx)
}

/// Has the folder of `app` be at the commit of `copy`. It's known from before it's there, to be removed later whatever
/// happens to the app meanwhile.
fn check_out(app: &AppRun, copy: &CopyOf, ctx: &Context<'_>) -> Result<Result<(), String>, SyncError> {
    let Ok(review) = copy.review.parse() else { return Ok(Err(format!("There's no pull request {}", copy.review))) };
    let at = WorkCopy { review, folder: app.folder.clone(), commit: copy.commit.clone() };
    if ctx.read(|read| read.get::<WorkCopy>(&copy.review))?.is_none() {
        ctx.apply(&CopyAction::Made { copy: at.clone(), moved: false })?;
    }
    match worktree::check_out(&app.repo, &app.folder, &copy.commit) {
        Ok(moved) => {
            ctx.apply(&CopyAction::Made { copy: at, moved })?;
            Ok(Ok(()))
        }
        Err(err) => Ok(Err(format!("{err:#}"))),
    }
}

/// The folder of `app`, with its ports: picked at the first start there, and kept from then on.
/// Or why it has none.
fn ready_folder(app: &AppRun, logs: &Path, ctx: &Context<'_>) -> Result<Result<AppFolder, String>, SyncError> {
    let Ok(meta) = std::fs::metadata(&app.folder) else {
        return Ok(Err(format!("There's no folder {}", app.folder.display())));
    };
    let since = |at: SystemTime| at.duration_since(SystemTime::UNIX_EPOCH).ok();
    let made = meta.created().ok().and_then(since).and_then(|since| i64::try_from(since.as_millis()).ok());
    let kept = ctx.read(apps::folders)?;
    let folder = match kept.iter().find(|kept| kept.folder == app.folder) {
        Some(known) if known.made == made => return Ok(Ok(known.clone())),
        // Another folder at the same path: nothing ran in it yet.
        Some(known) => AppFolder { made, ready: None, ..known.clone() },
        None => {
            let there: Vec<AppFolder> = kept.iter().filter(|kept| kept.folder.exists()).cloned().collect();
            // Another Agent Hub on this computer, such as one being worked on, starts elsewhere.
            let mut hasher = std::hash::DefaultHasher::new();
            std::hash::Hash::hash(logs, &mut hasher);
            let from = (std::hash::Hasher::finish(&hasher) % 1000).try_into().unwrap_or(0);
            let free = |port| std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok();
            let Some(port) = apps::pick_ports(&there, from, free) else {
                return Ok(Err("There are no ports left for it".to_owned()));
            };
            AppFolder { folder: app.folder.clone(), made, port, ready: None }
        }
    };
    let gone = kept.into_iter().map(|kept| kept.folder).filter(|folder| !folder.exists()).collect();
    ctx.apply(&AppAction::Take { folder: folder.clone(), gone })?;
    Ok(Ok(folder))
}

/// What everything an app starts has in its environment, to be found by when it stops, wherever it
/// went: the log of its process, which no other has.
fn app_mark(log: &Path) -> (String, String) {
    ("AGENT_HUB_APP".to_owned(), log.display().to_string())
}

/// [`app_mark`], as the environment has it.
fn mark_of(log: &Path) -> String {
    let (name, value) = app_mark(log);
    format!("{name}={value}")
}

/// The marks of the apps that run, as the store has it.
fn live_marks(hub: &Hub) -> Vec<String> {
    let all = hub.read(processes::all).unwrap_or_default();
    all.iter()
        .filter(|one| one.app.is_some() && one.status.is_live())
        .map(|one| mark_of(&processes::log_file(&one.id)))
        .collect()
}

/// How many of its last lines a script's run keeps (it shows the last few).
const SCRIPT_TAIL: usize = 8;

/// Says a script's run is over its time once `limit` has passed while it still runs: on a thread of
/// its own, which ends as the run does. Only that run: one that ended early, or was started again
/// since, is left alone.
fn time_out(hub: Arc<Hub>, id: String, run: u32, limit: Duration) {
    let watching = std::thread::Builder::new().name(format!("process-{id}-timeout")).spawn(move || {
        let deadline = std::time::Instant::now() + limit;
        while ar_pty::run::running(&id) == Some(run) {
            if std::time::Instant::now() >= deadline {
                tracing::warn!(process = id, "A script ran past its timeout");
                record(&hub, &ProcessAction::TimedOut { id, run });
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    if let Err(err) = watching {
        tracing::error!("Couldn't watch a script's time: {err}");
    }
}

/// The file the process groups of the commands run without a terminal are
/// recorded in, so none outlives a crash: made with the first.
static COMMANDS: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Starts `command`, one a bot's turn waits on, recorded for the supervisor; its process id.
pub fn run_command(
    mut command: ar_pty::plain::Command,
    ended: impl FnOnce(Ended) + Send + 'static,
) -> Result<u32, String> {
    let mut commands = COMMANDS.lock().unwrap_or_else(PoisonError::into_inner);
    if commands.is_none() {
        let made = supervisor::commands_file().map_err(|err| format!("Couldn't record the command: {err}"))?;
        *commands = Some(made);
    }
    let file = commands.clone().unwrap_or_default();
    command.env.push((supervisor::COMMANDS_ENV.to_owned(), file.display().to_string()));
    command.shell = background::shell(command.shell);
    let pid = ar_pty::plain::start(command, ended).map_err(|err| format!("{err:#}"))?;
    let recorded = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut file| std::io::Write::write_all(&mut file, format!("{pid}\n").as_bytes()));
    if let Err(err) = recorded {
        tracing::error!("Couldn't record a command: {err}");
    }
    Ok(pid)
}

/// Ends what commands of [`run_command`] left running in their `groups`, off this thread.
pub fn end_left(groups: Vec<u32>) {
    let file = COMMANDS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let Some(file) = file.filter(|_| !groups.is_empty()) else { return };
    let ending = std::thread::Builder::new()
        .name("commands-end".into())
        .spawn(move || supervisor::end_some_commands(&file, &groups));
    if let Err(err) = ending {
        tracing::error!("Couldn't end what a turn's commands left running: {err}");
    }
}

/// Records how a command of [`run_command`] ended, if it's recorded.
pub fn command_ended(hub: &Hub, id: &str, ended: Ended) {
    if ended.timed_out {
        record(hub, &ProcessAction::TimedOut { id: id.to_owned(), run: 1 });
    }
    let code = Some(ended.code);
    record(hub, &ProcessAction::Exited { id: id.to_owned(), run: 1, code, signal: None, tail: Vec::new() });
}

/// Records `action` as the connector, from a process's own threads.
fn record(hub: &Hub, action: &ProcessAction) {
    if let Err(err) = hub.apply(&Actor::Connector { name: CONNECTOR.into() }, action) {
        tracing::error!("Could not record {}: {err}", action.name());
    }
}

/// What a start or stop effect names.
#[derive(serde::Deserialize)]
struct Asked {
    id: String,
    run: u32,
}

impl Connector for ProcessConnector {
    fn name(&self) -> &str {
        CONNECTOR
    }

    /// It only carries out what's queued for it.
    fn schedule(&self) -> Schedule {
        Schedule::default()
    }

    /// The processes are the app's own: always there.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, _ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        Ok(Vec::new())
    }

    /// Starts or stops a process, if it's still asked: a start only while
    /// that run of it is starting, a stop only of the run that runs.
    fn push(&self, effect: &Effect, ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        let asked: Asked = serde_json::from_value(effect.payload.clone())
            .map_err(|err| SyncError::Failed(format!("Unreadable process request: {err}")))?;
        let process = ctx.read(|read| processes::get(read, &asked.id))?.filter(|process| process.run == asked.run);
        let Some(process) = process else { return Ok(Outcome::Done) };
        match effect.kind.as_str() {
            processes::START => {
                if process.status == Status::Starting && ar_pty::run::running(&process.id).is_none() {
                    self.start(&process, ctx)?;
                }
            }
            processes::STOP => {
                if ar_pty::run::running(&process.id) == Some(process.run) {
                    ar_pty::run::stop(&process.id, GRACE);
                } else if process.status.is_live() {
                    // Not running here (the app started again since): it ended already.
                    let exited = ProcessAction::Exited {
                        id: process.id,
                        run: process.run,
                        code: None,
                        signal: None,
                        tail: Vec::new(),
                    };
                    ctx.apply(&exited)?;
                }
            }
            other => return Ok(Outcome::Rejected { message: format!("The processes connector doesn't do {other}") }),
        }
        Ok(Outcome::Done)
    }
}

/// When this run of the app started (Unix seconds), by its first call ([`recover`]'s): what failed
/// before it isn't listed any more.
pub fn opened() -> i64 {
    static OPENED: OnceLock<i64> = OnceLock::new();
    *OPENED.get_or_init(now)
}

/// As the app starts: what a run that ended without quitting left running is
/// stopped by that, and the processes ended over a week ago go, with the
/// logs not written to for a week.
pub fn recover(hub: &Hub) {
    opened();
    let left = live_marks(hub);
    if !left.is_empty() {
        // After a crash. Its terminal closed with the app, which what left it didn't notice.
        std::thread::spawn(move || supervisor::end_marked(&left, GRACE));
    }
    if let Err(err) = hub.apply(&Actor::App, &ProcessAction::AppQuit) {
        tracing::error!("Could not mark the processes an earlier run left: {err}");
    }
    let week = i64::try_from(processes::KEEP.as_secs()).unwrap_or(i64::MAX);
    if let Err(err) = hub.apply(&Actor::App, &ProcessAction::Prune { before: now() - week }) {
        tracing::error!("Could not forget the old processes: {err}");
    }
    let kept: Vec<String> =
        hub.read(processes::all).unwrap_or_default().into_iter().map(|process| process.id).collect();
    let removed = processes::prune_logs(&processes::logs_dir(), SystemTime::now(), &kept);
    if removed > 0 {
        tracing::info!(removed, "Removed processes' logs older than a week");
    }
}

/// As the app quits: every process is stopped, recorded as stopped by the
/// quit first, and the user is told how many.
pub fn quit(hub: &Hub) {
    let running = ar_pty::run::count();
    let apps = live_marks(hub);
    if let Err(err) = hub.apply(&Actor::App, &ProcessAction::AppQuit) {
        tracing::error!("Could not record the processes stopped as the app quits: {err}");
    }
    // The commands of turns stop too, which isn't worth a word: nobody starts them again from a panel.
    if running > 0 {
        let processes = if running == 1 { "process" } else { "processes" };
        tracing::info!("Stopping {running} {processes} as Agent Hub quits");
        tell(format!("Stopped {running} {processes}"));
    }
    ar_pty::run::stop_all(QUIT_GRACE);
    supervisor::end_marked(&apps, Duration::from_secs(1));
}

/// Says `title` in a desktop notification, without holding up the quit
/// for long.
fn tell(title: String) {
    let (sent, shown) = std::sync::mpsc::channel();
    let telling = std::thread::Builder::new().name("quit-notification".into()).spawn(move || {
        let body = "They stop when Agent Hub quits. Ask their threads to start them again.";
        if let Err(err) = notify_rust::Notification::new().appname("Agent Hub").summary(&title).body(body).show() {
            tracing::debug!("Couldn't say how many processes were stopped: {err}");
        }
        let _ = sent.send(());
    });
    if telling.is_ok() {
        let _ = shown.recv_timeout(Duration::from_secs(1));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::time::Instant;

    use ar_data::sync::Engine;
    use ar_store::apps::AppCommand;

    use super::*;

    fn wait<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(found) = found() {
                return found;
            }
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Held by a test that starts processes: each has a hub that counts from p1, and what runs is known by that id in the
    /// whole test program, so another's p2 would keep its own from starting.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ALONE: Mutex<()> = Mutex::new(());
        ALONE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn runs(pid: &str) -> bool {
        Path::new("/proc").join(pid).join("cmdline").exists()
    }

    #[test]
    fn an_app_starts_after_its_first_command_and_stopping_it_ends_all_it_started() {
        let _alone = alone();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("shop");
        std::fs::create_dir(&folder).unwrap();
        let hub = Arc::new(Hub::in_memory().unwrap());
        let connector = ProcessConnector { hub: hub.clone(), logs: dir.path().join("logs") };
        let engine = Engine::start(&hub, vec![Box::new(connector)]).unwrap();
        let apply = |action: &dyn Action| hub.apply(&Actor::Operator, action).unwrap();
        let first = AppAction::SetFirst { repo: folder.clone(), first: "echo first >> order".into() };
        apply(&first);
        // A child in its group, and a daemon in a session of its own whose parent is gone.
        let line = "echo app $PORT >> order; cut -d: -f3 /proc/self/cgroup > group; \
                    sleep 60 & echo $! > child; (setsid sh -c 'echo $$ > daemon; exec sleep 60' &); wait";
        let command = AppCommand::new("Shop", line, "").unwrap();
        let run =
            AppAction::Run { thread: "t".into(), repo: folder.clone(), folder: folder.clone(), copy: None, command };
        let read = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap_or_default().trim().to_owned();
        let app = || hub.read(|read| apps::in_folder(read, &folder)).unwrap().unwrap();
        let started = |id: &str| {
            wait("it runs", || (app().id == id && app().status == Status::Running && app().run > 0).then_some(()));
            wait("its children do", || {
                let pids = [read("child"), read("daemon")];
                pids.iter().all(|pid| !pid.is_empty() && runs(pid)).then_some(pids)
            })
        };
        apply(&run);
        let before = started("p1");
        let port = hub.read(apps::folders).unwrap()[0].port;
        assert_eq!(read("order"), format!("first\napp {port}"));
        if !background::prefix().is_empty() {
            assert!(read("group").contains("/background.slice/"), "{}", read("group"));
        }

        // Started again, the one before has ended whole, and the first command doesn't run again.
        std::fs::remove_file(folder.join("child")).unwrap();
        std::fs::remove_file(folder.join("daemon")).unwrap();
        apply(&run);
        let after = started("p2");
        assert_eq!(before.map(|pid| runs(&pid)), [false, false]);
        assert_eq!(read("order"), format!("first\napp {port}\napp {port}"));

        apply(&ProcessAction::Stop { id: "p2".into() });
        wait("it's stopped", || (app().status == Status::Exited).then_some(()));
        assert_eq!(after.map(|pid| runs(&pid)), [false, false]);
        let log = ar_pty::log::tail(&dir.path().join("logs/p1.log"), 50).unwrap().lines;
        assert_eq!(log[0], "$ echo first >> order");

        // Its folder gone, it says so.
        std::fs::remove_dir_all(&folder).unwrap();
        apply(&run);
        wait("it fails", || (app().status == Status::Failed).then_some(()));
        assert!(app().error.unwrap().starts_with("There's no folder"));
        engine.shutdown();
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn someone_elses_commits_run_only_once_the_user_agreed_to_them_whatever_asked() {
        let _alone = alone();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("shop");
        std::fs::create_dir(&folder).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "me"],
            &["config", "user.email", "me@example.com"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "-q", "--allow-empty", "-m", "Start"],
            &["checkout", "-qb", "work"],
        ] {
            git(&folder, args);
        }
        let hub = Arc::new(Hub::in_memory().unwrap());
        let connector = ProcessConnector { hub: hub.clone(), logs: dir.path().join("logs") };
        let engine = Engine::start(&hub, vec![Box::new(connector)]).unwrap();
        let first = AppAction::SetFirst { repo: folder.clone(), first: "echo first >> ../order".into() };
        hub.apply(&Actor::Operator, &first).unwrap();
        // How it ends, with `agreed` as the user's word.
        let run = |agreed: Option<String>| {
            let command = AppCommand::new("", "echo app >> ../order", "").unwrap();
            let place = code::Place { thread: "t".into(), repo: folder.clone(), folder: folder.clone(), copy: None };
            hub.apply(&Actor::Operator, &code::RunApp { place, command, agreed }).unwrap();
            wait("it ends", || {
                let app = hub.read(|read| apps::in_folder(read, &folder)).unwrap().unwrap();
                (!app.status.is_live()).then_some(app.status)
            })
        };
        let order = || std::fs::read_to_string(dir.path().join("order")).unwrap_or_default();
        let commit = |by: &str| {
            git(&folder, &["commit", "-q", "--allow-empty", "-m", "More", "--author", by]);
            Repo::discover(&folder).unwrap().head().unwrap()
        };
        let theirs = commit("Eve <eve@example.com>");
        assert_eq!((run(None), order().as_str()), (Status::Failed, ""), "nor what runs first");
        assert_eq!((run(Some(theirs)), order().as_str()), (Status::Exited, "first\napp\n"));
        assert_eq!(run(None), Status::Exited, "it was agreed to");
        // Any new commit is other code, also with the word on the one before.
        commit("me <me@example.com>");
        assert_eq!((run(None), order().as_str()), (Status::Failed, "first\napp\napp\n"));
        engine.shutdown();
    }
}
