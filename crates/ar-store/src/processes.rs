//! The long-running processes agents and bots start through the app (dev
//! servers, watchers, a local stack), in the data layer.
//!
//! A process is a [`Process`] entity (`p1`, `p2`… from the
//! `process_counter`) belonging to the thread that started it. Starting,
//! restarting and stopping one are actions written here first
//! ([`ProcessAction`]), each queuing an effect for the `processes` connector,
//! which carries it out (`ar_pty`) and records what happened as it happens:
//! running, the local address it shows, how it ended. The views follow the
//! entities; the output stays in a log file per process
//! ([`log_file`]), never in the database.
//!
//! A thread done or deleted has its processes stopped in the same action
//! ([`stop_thread`]). The app stops every process as it quits, and none
//! outlives it: one still running at a start was stopped when the app quit
//! ([`ProcessAction::AppQuit`]).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use ar_agents::delivery::Addressee;
use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};

/// The connector's name.
pub const CONNECTOR: &str = "processes";
/// The effect that starts a process (`{id, run}`).
pub const START: &str = "process_start";
/// The effect that stops a process (`{id, run}`).
pub const STOP: &str = "process_stop";
/// What the views follow.
pub const KINDS: &[&str] = &[Process::KIND];
/// How long an ended process and its log are kept.
pub const KEEP: Duration = Duration::from_hours(24 * 7);
/// How long a stopped process has between SIGTERM and SIGKILL.
pub const GRACE: Duration = Duration::from_secs(5);

/// Where a process stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Asked for; the connector hasn't started it yet.
    Starting,
    Running,
    /// Asked to stop; it hasn't ended yet.
    Stopping,
    /// It ended (`exit_code`, or `signal`).
    Exited,
    /// It couldn't be started (`error`).
    Failed,
}

impl Status {
    /// Whether it runs, or is about to, or is still ending.
    pub fn is_live(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }
}

/// Why a process was stopped, when something stopped it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Stopped {
    /// Someone asked: the user, an agent or a bot (as `who`).
    Asked { who: String },
    /// Its thread was marked done.
    ThreadDone,
    /// Its thread was deleted.
    ThreadDeleted,
    /// The app quit (or stopped without quitting) while it ran.
    AppQuit,
    /// A script that ran longer than its timeout (in minutes).
    TimedOut { minutes: u32 },
    /// A command that ran longer than the seconds its agent gave it.
    Overran { seconds: u64 },
    /// Its bot was paused: its scripts stop, and their automations wait for it to resume.
    BotPaused,
    /// Its bot was deleted.
    BotDeleted,
}

/// At most this many runs of one bot's script at once.
pub const RUNS_AT_ONCE: usize = 5;

/// The automation run a process is, when it runs a bot's script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRun {
    pub bot: String,
    /// The automation's id within the bot.
    pub automation: String,
    /// The script's path within the bot's `scripts/`.
    pub script: String,
    /// Stopped, and failed, after this many minutes.
    pub timeout_minutes: u32,
}

/// A command an agent left running in the background: whoever started it is
/// told when it ends.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    /// The shell that runs it, its program and arguments, when not the app's
    /// own: the one the agent's other commands run in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shell: Vec<String>,
    /// The turn that called it still waits on it, and is given its result.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// For a command a turn called and waited on, how much of its log its agent
    /// was given; none for one started in the background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<u64>,
    /// The seconds it may run, when its agent gave it a limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Whom the turn that left it running answered, when that isn't the chat: what comes of it is for them too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Addressee>,
}

/// What a process that's a repo's app belongs to: the folder it was started for, whichever of the
/// folder's chats did ([`crate::apps`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRun {
    /// The checkout it's the app of: a repo's folder or a worktree.
    pub folder: PathBuf,
    /// The repo whose commands it's one of.
    pub repo: PathBuf,
    /// What's to be checked out in the folder first, when it's one made to run a pull request in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<CopyOf>,
    /// The command to run in the folder before its first start there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<String>,
    /// The processes it takes the place of that still run: it starts once they've ended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

/// A pull request run in a folder of its own, as its work is checked out nowhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyOf {
    /// The pull request, by its id (`r12`).
    pub review: String,
    pub commit: String,
}

/// What [`start_in`] starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartSpec {
    pub thread: String,
    pub command: String,
    pub folder: PathBuf,
    pub name: Option<String>,
    pub env: Vec<(String, String)>,
    pub by: String,
    pub script: Option<ScriptRun>,
    pub wake: Option<Wake>,
    pub app: Option<AppRun>,
}

/// A process, as the views and tools see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    /// `p1`, `p2`…
    pub id: String,
    /// The thread that started it, whose it is.
    pub thread: String,
    /// What to call it, if the starter said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The shell command it runs.
    pub command: String,
    pub folder: PathBuf,
    /// Set for it, over the app's environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<(String, String)>,
    pub status: Status,
    /// Its process (group) id while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The signal that ended it, as the system names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// Why it couldn't be started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<Stopped>,
    /// When it (last) started and ended (Unix seconds).
    pub started: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<i64>,
    /// The local address its output showed, such as `http://localhost:3000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Which start of it this is: 1, then one more for each restart.
    pub run: u32,
    /// Who started it: `operator`, `bot:<id>` or `agent:<thread>`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
    /// The automation run it is, for a bot's script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<ScriptRun>,
    /// For a command left running in the background ([`Wake`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<Wake>,
    /// For a repo's app the user runs, what it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppRun>,
    /// It ended and whoever started it hasn't been told: written with its
    /// end, cleared once told ([`ProcessAction::Told`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notice: bool,
}

impl Entity for Process {
    const KIND: &'static str = "process";
    fn id(&self) -> String {
        self.id.clone()
    }
}

impl Process {
    /// What to call it: its name, or its command shortened.
    pub fn label(&self) -> String {
        const SHORT: usize = 40;
        if let Some(name) = self.name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
            return name.to_owned();
        }
        let command = self.command.split_whitespace().collect::<Vec<_>>().join(" ");
        if command.chars().count() <= SHORT {
            command
        } else {
            format!("{}…", command.chars().take(SHORT - 1).collect::<String>().trim_end())
        }
    }

    /// Its place among the processes, for ordering them as they were made.
    pub fn number(&self) -> u64 {
        self.id.trim_start_matches('p').parse().unwrap_or(u64::MAX)
    }

    /// How it ended, in a few words; `None` while it's live.
    pub fn outcome(&self) -> Option<String> {
        match self.status {
            Status::Starting | Status::Running | Status::Stopping => None,
            Status::Failed => Some(format!("Failed: {}", self.error.as_deref().unwrap_or("it couldn't start"))),
            Status::Exited => Some(match (&self.stopped, self.exit_code) {
                (Some(Stopped::AppQuit), _) => "Stopped when Agent Hub quit".to_owned(),
                (Some(Stopped::TimedOut { minutes }), _) => format!("Timed out after {minutes}m"),
                (Some(Stopped::Overran { seconds }), _) => format!("Timed out after {seconds}s"),
                (Some(Stopped::BotPaused), _) => "Stopped when its bot was paused".to_owned(),
                (Some(Stopped::BotDeleted), _) => "Stopped when its bot was deleted".to_owned(),
                (Some(Stopped::ThreadDone), _) => "Stopped when its thread was done".to_owned(),
                (Some(Stopped::ThreadDeleted), _) => "Stopped when its thread was deleted".to_owned(),
                (Some(Stopped::Asked { .. }), _) => "Stopped".to_owned(),
                (None, Some(code)) => format!("Exited ({code})"),
                (None, None) => {
                    format!("Ended by {}", self.signal.as_deref().unwrap_or("a signal").to_lowercase())
                }
            }),
        }
    }
}

impl Process {
    /// Whether it's a command a turn called and waited on, or still does: run
    /// without a terminal, listed only while it runs, and never started again.
    pub fn is_call(&self) -> bool {
        self.wake.as_ref().is_some_and(|wake| wake.seen.is_some())
    }

    /// Whether the turn that called it waits on it.
    pub fn is_held(&self) -> bool {
        self.wake.as_ref().is_some_and(|wake| wake.held)
    }

    /// Whether it ended by itself with a failure: it couldn't start, or it exited with an error, by a
    /// signal nobody here sent or by taking too long. One that was stopped didn't.
    pub fn failed(&self) -> bool {
        match (self.status, &self.stopped) {
            (Status::Failed, _) | (Status::Exited, Some(Stopped::TimedOut { .. } | Stopped::Overran { .. })) => true,
            (Status::Exited, None) => self.exit_code != Some(0),
            _ => false,
        }
    }

    /// How long it has run, or ran (seconds), at `now`.
    pub fn uptime(&self, now: i64) -> i64 {
        (self.ended.unwrap_or(now) - self.started).max(0)
    }

    /// Where it stands at `now`, in a few words: `running for 4m`, `Exited (1)`…
    pub fn state(&self, now: i64) -> String {
        match self.status {
            Status::Starting => "starting".to_owned(),
            Status::Running => format!("running for {}", short_duration(self.uptime(now))),
            Status::Stopping => "stopping".to_owned(),
            Status::Exited | Status::Failed => self.outcome().unwrap_or_default(),
        }
    }
}

/// `seconds` in a few characters: `45s`, `12m`, `3h 4m`, `2d 5h`.
pub fn short_duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86_400);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds}s"),
        (0, 0, minutes) => format!("{minutes}m"),
        (0, hours, _) => format!("{hours}h {}m", minutes % 60),
        (days, hours, _) => format!("{days}d {}h", hours % 24),
    }
}

/// The next process id.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Counter {
    next: u64,
}

impl Entity for Counter {
    const KIND: &'static str = "process_counter";
    fn id(&self) -> String {
        "next".into()
    }
}

/// What a start or stop effect carries: the process, and which start of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run<'a> {
    pub id: &'a str,
    pub run: u32,
}

/// Process `id`, if there is one.
pub fn get(read: &Reader<'_>, id: &str) -> Result<Option<Process>, Error> {
    read.get::<Process>(id)
}

/// Every process, in the order they were made.
pub fn all(read: &Reader<'_>) -> Result<Vec<Process>, Error> {
    let mut all = read.all::<Process>()?;
    all.sort_by_key(Process::number);
    Ok(all)
}

/// Thread `thread`'s processes, in the order they were made.
pub fn of_thread(read: &Reader<'_>, thread: &str) -> Result<Vec<Process>, Error> {
    let mut found = read.filter::<Process>("json_extract(body, '$.thread') = ?2", &[&thread])?;
    found.sort_by_key(Process::number);
    Ok(found)
}

/// The processes to list beside `thread`: those of its own that run, and those that failed
/// ([`Process::failed`]) at `since` or later. Not the failed runs of a bot's scripts, which the bot is
/// told of, nor the commands its turns called, whose result the thread has.
pub fn listed(read: &Reader<'_>, thread: &str, since: i64) -> Result<Vec<Process>, Error> {
    let mut found = of_thread(read, thread)?;
    found.retain(|process| {
        let failed = || process.failed() && process.ended.is_some_and(|ended| ended >= since);
        process.status.is_live() || (process.script.is_none() && !process.is_call() && failed())
    });
    Ok(found)
}

/// The processes that run (or are starting, or ending) in `folder` or a
/// folder within it, which keep it in use.
pub fn live_in(read: &Reader<'_>, folder: &Path) -> Result<Vec<Process>, Error> {
    let of_app = |process: &Process| process.app.as_ref().is_some_and(|app| app.folder.starts_with(folder));
    let mut live = live(read)?;
    live.retain(|process| process.folder.starts_with(folder) || of_app(process));
    Ok(live)
}

/// Stops what runs in `folder` or a folder within it: whether anything did.
pub fn stop_in(tx: &mut Tx<'_>, folder: &Path) -> Result<bool, Refused> {
    let live = live_in(&tx.read(), folder).map_err(invalid)?;
    let any = !live.is_empty();
    for process in live.into_iter().filter(|process| process.status != Status::Stopping) {
        let who = who(tx.actor());
        stop(tx, process, Stopped::Asked { who })?;
    }
    Ok(any)
}

/// The processes that run, or are starting or ending.
pub(crate) fn live(read: &Reader<'_>) -> Result<Vec<Process>, Error> {
    read.filter::<Process>("json_extract(body, '$.status') IN ('starting', 'running', 'stopping')", &[])
}

/// Whether thread `thread` waits on a command it left running in the
/// background: one still live, or ended and not told of yet.
pub fn awaited(read: &Reader<'_>, thread: &str) -> Result<bool, Error> {
    let found = of_thread(read, thread)?;
    Ok(found
        .iter()
        .any(|process| process.wake.is_some() && !process.is_held() && (process.status.is_live() || process.notice)))
}

/// Whom the commands thread `thread` waits on ([`awaited`]) are for, but for those the chat is told of.
pub fn awaited_for(read: &Reader<'_>, thread: &str) -> Result<Vec<Addressee>, Error> {
    let found = of_thread(read, thread)?;
    let awaited = |process: &&Process| !process.is_held() && (process.status.is_live() || process.notice);
    Ok(found.iter().filter(awaited).filter_map(|process| process.wake.as_ref()?.answers).collect())
}

/// The commands left running in the background that someone waits on: live,
/// or ended and not told of yet. In the order they were made.
pub fn background(read: &Reader<'_>) -> Result<Vec<Process>, Error> {
    let mut found = read.filter::<Process>(
        "json_extract(body, '$.wake') IS NOT NULL AND (json_extract(body, '$.notice') \
         OR json_extract(body, '$.status') IN ('starting', 'running', 'stopping'))",
        &[],
    )?;
    // What a turn waits on is told of in its call's answer.
    found.retain(|process| !process.is_held());
    found.sort_by_key(Process::number);
    Ok(found)
}

/// Takes the next process id, for a command that's only recorded if it runs on
/// ([`ProcessAction::Hold`]): its log has its name from its start.
pub fn reserve(hub: &ar_data::Hub) -> Result<String, Error> {
    let reserved = Reserve::default();
    hub.apply(&Actor::App, &reserved)?;
    let id = reserved.0.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    id.ok_or_else(|| Error::Refused(Refused::Invalid("There's no id for the command".into())))
}

/// Takes the next id, kept here once it's applied.
#[derive(Debug, Default)]
struct Reserve(std::sync::Mutex<Option<String>>);

impl Action for Reserve {
    fn name(&self) -> &'static str {
        "process.reserve"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let id = next_id(tx)?;
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
        Ok(())
    }
}

fn next_id(tx: &mut Tx<'_>) -> Result<String, Refused> {
    let next = tx.read().get::<Counter>("next").map_err(invalid)?.map_or(1, |counter| counter.next);
    tx.put(&Counter { next: next + 1 });
    Ok(format!("p{next}"))
}

/// The folder the processes' logs are kept in.
pub fn logs_dir() -> PathBuf {
    crate::settings::data_dir().join("processes")
}

/// Process `id`'s log: its raw output, appended as it comes.
pub fn log_file(id: &str) -> PathBuf {
    logs_dir().join(format!("{id}.log"))
}

/// A command a turn called and waits on, as it's first recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub id: String,
    pub thread: String,
    pub command: String,
    pub folder: PathBuf,
    pub shell: Vec<String>,
    pub pid: u32,
    /// Unix seconds.
    pub started: i64,
    /// The seconds it may run.
    pub timeout: Option<u64>,
}

/// The changes to processes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessAction {
    /// Starts `command` in `folder` for thread `thread`: a new process, `p<n>`. With `wake`, the
    /// thread's agent is told when it ends, for whom the turn `answers`.
    Start {
        thread: String,
        command: String,
        folder: PathBuf,
        name: Option<String>,
        env: Vec<(String, String)>,
        wake: bool,
        answers: Option<Addressee>,
    },
    /// Starts `command` as [`Self::Start`] does, to tell the thread's agent when it ends.
    Background { thread: String, command: String, folder: PathBuf, shell: Vec<String>, answers: Option<Addressee> },
    /// The command `id` ([`reserve`]) runs on as process `pid`, while the turn that called it waits.
    Hold(Held),
    /// The turn no longer waits on the command `id`: its agent was given the first `seen` bytes of
    /// its log, and is told of its end, for whom the turn `answers`. Refused once it has ended.
    HandOver { id: String, seen: u64, answers: Option<Addressee> },
    /// Stops thread `thread`'s background commands as its bot is deleted, and drops what was to be
    /// told of those that ended: nobody waits on them any more.
    StopBackground { thread: String },
    /// Whoever started run `run` of process `id` was told it ended.
    Told { id: String, run: u32 },
    /// Starts an ended process again, as it was.
    Restart { id: String },
    /// Stops a process: SIGTERM to its group, SIGKILL after a grace period.
    Stop { id: String },
    /// The connector started run `run` of process `id`, as process `pid`.
    Started { id: String, run: u32, pid: u32 },
    /// The connector couldn't start it.
    Failed { id: String, run: u32, message: String },
    /// Its output showed the local address it listens at.
    Url { id: String, run: u32, url: String },
    /// It ended; `tail` is the last lines of its output, kept for a script's run.
    Exited { id: String, run: u32, code: Option<i32>, signal: Option<String>, tail: Vec<String> },
    /// The command to run first in an app's folder went well (said by the connector): the app itself
    /// starts, as the next run of the same process.
    SetUp { id: String, run: u32 },
    /// A script ran past its timeout (said by the connector): it's stopped. A command that ran past
    /// its own was stopped already.
    TimedOut { id: String, run: u32 },
    /// Stops thread `thread`'s processes, for `why`.
    StopThread { thread: String, why: Stopped },
    /// Stops the running scripts of bot `bot` (not its other processes), for `why`.
    StopScripts { bot: String, why: Stopped },
    /// The app quits (or a start finds what a run that stopped without
    /// quitting left): every live process is stopped by that.
    AppQuit,
    /// Forgets the processes that ended before `before` (Unix seconds).
    Prune { before: i64 },
}

impl ProcessAction {
    /// Has nobody left to tell that a process ended, in an action's transaction.
    pub(crate) fn forget_notices(tx: &mut Tx<'_>) -> Result<(), Refused> {
        for process in tx.read().filter::<Process>("json_extract(body, '$.notice')", &[]).map_err(invalid)? {
            tx.put(&Process { notice: false, ..process });
        }
        Ok(())
    }
}

impl Action for ProcessAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Start { .. } => "process.start",
            Self::Background { .. } => "process.background",
            Self::Hold(_) => "process.hold",
            Self::HandOver { .. } => "process.hand_over",
            Self::Told { .. } => "process.told",
            Self::StopBackground { .. } => "process.stop_background",
            Self::Restart { .. } => "process.restart",
            Self::Stop { .. } => "process.stop",
            Self::Started { .. } => "process.started",
            Self::Failed { .. } => "process.failed",
            Self::Url { .. } => "process.url",
            Self::Exited { .. } => "process.exited",
            Self::SetUp { .. } => "process.set_up",
            Self::TimedOut { .. } => "process.timed_out",
            Self::StopThread { .. } => "process.stop_thread",
            Self::StopScripts { .. } => "process.stop_scripts",
            Self::AppQuit => "process.app_quit",
            Self::Prune { .. } => "process.prune",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let actor = tx.actor().clone();
        let by_connector = matches!(&actor, Actor::Connector { name } if name == CONNECTOR);
        let by_app = matches!(actor, Actor::Operator | Actor::App);
        match self {
            Self::Start { thread, command, folder, name, env, wake, answers } => {
                may_start(&actor, thread)?;
                let spec = StartSpec {
                    thread: thread.clone(),
                    command: command.clone(),
                    folder: folder.clone(),
                    name: name.clone(),
                    env: env.clone(),
                    by: who(&actor),
                    script: None,
                    wake: wake.then(|| Wake { answers: *answers, ..Wake::default() }),
                    app: None,
                };
                start_in(tx, spec)?;
            }
            Self::Background { thread, command, folder, shell, answers } => {
                may_start(&actor, thread)?;
                let spec = StartSpec {
                    thread: thread.clone(),
                    command: command.clone(),
                    folder: folder.clone(),
                    name: None,
                    env: Vec::new(),
                    by: who(&actor),
                    script: None,
                    wake: Some(Wake { shell: shell.clone(), answers: *answers, ..Wake::default() }),
                    app: None,
                };
                start_in(tx, spec)?;
            }
            Self::Hold(held) => {
                may_start(&actor, &held.thread)?;
                let wake =
                    Wake { shell: held.shell.clone(), held: true, seen: Some(0), timeout: held.timeout, answers: None };
                tx.put(&Process {
                    status: Status::Running,
                    pid: Some(held.pid),
                    started: held.started,
                    ..new_process(
                        held.id.clone(),
                        StartSpec {
                            thread: held.thread.clone(),
                            command: held.command.clone(),
                            folder: held.folder.clone(),
                            name: None,
                            env: Vec::new(),
                            by: who(&actor),
                            script: None,
                            wake: Some(wake),
                            app: None,
                        },
                    )
                });
            }
            Self::HandOver { id, seen, answers } => {
                if !by_app {
                    return Err(Refused::NotAllowed("Only the app hands a command over".into()));
                }
                let mut process = found(tx, id)?;
                if !process.status.is_live() {
                    return Err(Refused::Invalid(format!("{id} has ended")));
                }
                if let Some(wake) = &mut process.wake {
                    (wake.held, wake.seen, wake.answers) = (false, Some(*seen), *answers);
                }
                tx.put(&process);
            }
            Self::StopBackground { thread } => {
                if !by_app {
                    return Err(Refused::NotAllowed("Only the app stops a thread's commands".into()));
                }
                let found = of_thread(&tx.read(), thread).map_err(invalid)?;
                for mut process in found.into_iter().filter(|process| process.wake.is_some()) {
                    if process.status.is_live() {
                        stop(tx, process, Stopped::BotDeleted)?;
                    } else if process.notice {
                        process.notice = false;
                        tx.put(&process);
                    }
                }
            }
            Self::Told { id, run } => {
                if !by_app {
                    return Err(Refused::NotAllowed("Only the app tells of an ended command".into()));
                }
                if let Some(mut process) = this_run(tx, id, *run)?
                    && process.notice
                {
                    process.notice = false;
                    tx.put(&process);
                }
            }
            Self::Restart { id } => {
                let mut process = found(tx, id)?;
                may_change(&actor, &process)?;
                if process.status.is_live() {
                    return Err(Refused::Invalid(format!("{id} is still running: stop it first")));
                }
                if process.is_call() {
                    return Err(Refused::Invalid(format!("{id} was a command of a turn: its agent runs it again")));
                }
                if let Some(script) = &process.script {
                    check_script_room(tx, script, Some(&process.id))?;
                }
                process.status = Status::Starting;
                process.run += 1;
                process.started = tx.now();
                (process.pid, process.exit_code, process.signal, process.error) = (None, None, None, None);
                (process.stopped, process.ended, process.url) = (None, None, None);
                process.notice = false;
                begin(tx, &mut process)?;
                crate::automations::script_restarted(tx, &process)?;
            }
            Self::Stop { id } => {
                let process = found(tx, id)?;
                may_change(&actor, &process)?;
                if !process.status.is_live() {
                    return Ok(());
                }
                stop(tx, process, Stopped::Asked { who: who(&actor) })?;
            }
            Self::Started { id, run, pid } => {
                connector_only(by_connector)?;
                if let Some(mut process) = this_run(tx, id, *run)?
                    && process.status == Status::Starting
                {
                    process.status = Status::Running;
                    process.pid = Some(*pid);
                    tx.put(&process);
                }
            }
            Self::Failed { id, run, message } => {
                connector_only(by_connector)?;
                if let Some(mut process) = this_run(tx, id, *run)? {
                    let was_live = process.status.is_live();
                    process.status = Status::Failed;
                    process.error = Some(message.clone());
                    process.ended = Some(tx.now());
                    process.pid = None;
                    note_end(&mut process, was_live);
                    tx.put(&process);
                    crate::automations::script_ended(tx, &process, &[])?;
                    go_on(tx, id)?;
                }
            }
            Self::Url { id, run, url } => {
                connector_only(by_connector)?;
                if let Some(mut process) = this_run(tx, id, *run)?
                    && process.url.as_ref() != Some(url)
                {
                    process.url = Some(url.clone());
                    tx.put(&process);
                }
            }
            Self::Exited { id, run, code, signal, tail } => {
                connector_only(by_connector)?;
                if let Some(process) = this_run(tx, id, *run)? {
                    exited(tx, process, *code, signal.clone(), tail)?;
                }
            }
            Self::SetUp { id, run } => {
                connector_only(by_connector)?;
                let Some(mut process) = this_run(tx, id, *run)? else { return Ok(()) };
                if process.status != Status::Running {
                    // Stopped as it ended: the app doesn't start any more.
                    return exited(tx, process, Some(0), None, &[]);
                }
                if let Some(app) = &process.app {
                    crate::apps::set_up(tx, app)?;
                }
                (process.status, process.pid, process.url) = (Status::Starting, None, None);
                process.run += 1;
                queue(tx, START, &process)?;
                tx.put(&process);
            }
            Self::TimedOut { id, run } => {
                connector_only(by_connector)?;
                // Only the run that's running: a run that ended early never stops a later one.
                if let Some(mut process) = this_run(tx, id, *run)?
                    && process.status == Status::Running
                {
                    if let Some(script) = &process.script {
                        let minutes = script.timeout_minutes;
                        stop(tx, process, Stopped::TimedOut { minutes })?;
                    } else if let Some(seconds) = process.wake.as_ref().and_then(|wake| wake.timeout) {
                        process.stopped = Some(Stopped::Overran { seconds });
                        tx.put(&process);
                    }
                }
            }
            Self::StopThread { thread, why } => {
                if !by_app {
                    return Err(Refused::NotAllowed("Only the app stops a thread's processes".into()));
                }
                stop_thread(tx, thread, why)?;
            }
            Self::StopScripts { bot, why } => {
                if !by_app {
                    return Err(Refused::NotAllowed("Only the app stops a bot's scripts".into()));
                }
                let live = all(&tx.read()).map_err(invalid)?;
                for process in live.into_iter().filter(|process| {
                    process.status.is_live() && process.script.as_ref().is_some_and(|script| script.bot == *bot)
                }) {
                    stop(tx, process, why.clone())?;
                }
            }
            Self::AppQuit => {
                if !by_app {
                    return Err(Refused::NotAllowed("Only the app stops every process".into()));
                }
                let live = live(&tx.read()).map_err(invalid)?;
                let now = tx.now();
                for mut process in live {
                    process.status = Status::Exited;
                    process.stopped = Some(Stopped::AppQuit);
                    process.ended = Some(now);
                    process.pid = None;
                    note_end(&mut process, true);
                    tx.put(&process);
                    crate::automations::script_ended(tx, &process, &[])?;
                }
            }
            Self::Prune { before } => {
                if !by_app {
                    return Err(Refused::NotAllowed("Only the app forgets processes".into()));
                }
                for process in tx.read().all::<Process>().map_err(invalid)? {
                    let over = !process.status.is_live() && !process.notice;
                    if over && process.ended.unwrap_or(process.started) < *before {
                        tx.delete::<Process>(&process.id);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Records that `process` ended, with its exit `code` or the `signal` that ended it.
fn exited(
    tx: &mut Tx<'_>,
    mut process: Process,
    code: Option<i32>,
    signal: Option<String>,
    tail: &[String],
) -> Result<(), Refused> {
    if process.status == Status::Failed {
        return Ok(());
    }
    let was_live = process.status.is_live();
    process.status = Status::Exited;
    (process.exit_code, process.signal) = (code, signal);
    process.pid = None;
    process.ended = process.ended.or(Some(tx.now()));
    note_end(&mut process, was_live);
    tx.put(&process);
    crate::automations::script_ended(tx, &process, tail)?;
    go_on(tx, &process.id)
}

/// Starts `process`, which is starting: at once, or an app once those it takes the place of have ended.
fn begin(tx: &mut Tx<'_>, process: &mut Process) -> Result<(), Refused> {
    let waits = match &mut process.app {
        Some(app) => {
            app.after = make_way(tx, &process.id, app)?;
            !app.after.is_empty()
        }
        None => false,
    };
    if !waits {
        queue(tx, START, process)?;
    }
    tx.put(process);
    Ok(())
}

/// Stops the apps that `app`, process `id`, takes the place of: its folder's own, and with one at a
/// time those of the repo's other folders. Those that still have to end.
fn make_way(tx: &mut Tx<'_>, id: &str, app: &AppRun) -> Result<Vec<String>, Refused> {
    let alone = crate::apps::of_repo(&tx.read(), &app.repo).map_err(invalid)?.one_at_a_time;
    let why = Stopped::Asked { who: who(tx.actor()) };
    let mut left = Vec::new();
    for process in live(&tx.read()).map_err(invalid)? {
        let in_the_way =
            process.app.as_ref().is_some_and(|other| other.folder == app.folder || (alone && other.repo == app.repo));
        if process.id == id || !in_the_way {
            continue;
        }
        let ending = process.status != Status::Starting;
        if ending {
            left.push(process.id.clone());
        }
        stop(tx, process, why.clone())?;
    }
    Ok(left)
}

/// Starts the apps that waited only for process `ended`.
fn go_on(tx: &mut Tx<'_>, ended: &str) -> Result<(), Refused> {
    for mut process in live(&tx.read()).map_err(invalid)? {
        let Some(app) = process.app.as_mut().filter(|app| app.after.iter().any(|id| id == ended)) else { continue };
        app.after.retain(|id| id != ended);
        if app.after.is_empty() && process.status == Status::Starting {
            queue(tx, START, &process)?;
        }
        tx.put(&process);
    }
    Ok(())
}

/// Stops thread `thread`'s live processes for `why`, in the action that
/// marks it done or deletes it.
pub fn stop_thread(tx: &mut Tx<'_>, thread: &str, why: &Stopped) -> Result<(), Refused> {
    let processes = of_thread(&tx.read(), thread).map_err(invalid)?;
    for mut process in processes {
        if process.status.is_live() {
            stop(tx, process, why.clone())?;
        } else if process.notice {
            // There's nobody to tell any more.
            process.notice = false;
            tx.put(&process);
        }
    }
    Ok(())
}

/// Stops `process`, which is live: one not started yet ends at once; one
/// running is stopping until the connector has stopped it.
fn stop(tx: &mut Tx<'_>, mut process: Process, why: Stopped) -> Result<(), Refused> {
    process.stopped = Some(why);
    if process.status == Status::Starting {
        // The connector skips a start that's no longer asked for.
        process.status = Status::Exited;
        process.ended = Some(tx.now());
        note_end(&mut process, true);
        tx.put(&process);
        return crate::automations::script_ended(tx, &process, &[]);
    } else if process.status == Status::Running {
        process.status = Status::Stopping;
        queue(tx, STOP, &process)?;
    }
    tx.put(&process);
    Ok(())
}

/// Starts a process by `spec`, in an action's transaction: it's written first and queued for the
/// connector, which carries it out; the process.
///
/// # Errors
/// When the command is empty, the folder isn't absolute or a variable isn't one.
pub fn start_in(tx: &mut Tx<'_>, spec: StartSpec) -> Result<Process, Refused> {
    let command = spec.command.trim().to_owned();
    if command.is_empty() {
        return Err(Refused::Invalid("command is missing".into()));
    }
    if !spec.folder.is_absolute() {
        return Err(Refused::Invalid(format!("{} isn't an absolute folder", spec.folder.display())));
    }
    if let Some((bad, _)) = spec.env.iter().find(|(name, _)| !valid_variable(name)) {
        return Err(Refused::Invalid(format!("{bad} isn't a variable name")));
    }
    if let Some(script) = &spec.script {
        check_script_room(tx, script, None)?;
    }
    let id = next_id(tx)?;
    let mut process = Process { started: tx.now(), ..new_process(id, StartSpec { command, ..spec }) };
    begin(tx, &mut process)?;
    Ok(process)
}

/// The process `id` that `spec` asks for, not started yet.
fn new_process(id: String, spec: StartSpec) -> Process {
    Process {
        id,
        thread: spec.thread,
        name: spec.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned),
        command: spec.command,
        folder: spec.folder,
        env: spec.env,
        status: Status::Starting,
        pid: None,
        exit_code: None,
        signal: None,
        error: None,
        stopped: None,
        started: 0,
        ended: None,
        url: None,
        run: 1,
        by: spec.by,
        script: spec.script,
        wake: spec.wake,
        app: spec.app,
        notice: false,
    }
}

/// How many runs of `bot`'s script `script` are live.
pub(crate) fn live_runs(read: &Reader<'_>, bot: &str, script: &str) -> Result<usize, Error> {
    Ok(live_runs_but(read, bot, script, None)?.count())
}

fn live_runs_but<'a>(
    read: &Reader<'_>,
    bot: &'a str,
    script: &'a str,
    except: Option<&'a str>,
) -> Result<impl Iterator<Item = Process> + use<'a>, Error> {
    Ok(all(read)?.into_iter().filter(move |other| {
        other.status.is_live()
            && except != Some(other.id.as_str())
            && other.script.as_ref().is_some_and(|run| run.bot == bot && run.script == script)
    }))
}

/// Refuses a run of `script` while [`RUNS_AT_ONCE`] of the same script (not `except`) are live.
fn check_script_room(tx: &Tx<'_>, script: &ScriptRun, except: Option<&str>) -> Result<(), Refused> {
    let running = live_runs_but(&tx.read(), &script.bot, &script.script, except).map_err(invalid)?.count();
    if running >= RUNS_AT_ONCE {
        return Err(Refused::Invalid(format!(
            "scripts/{} already runs {RUNS_AT_ONCE} times at once, the limit: this run was skipped",
            script.script
        )));
    }
    Ok(())
}

/// Notes that a command left in the background ended and is to be told of:
/// not when whoever started it stopped it, nor when its thread or bot is over.
/// Nor when a turn waits on it, which has its result.
/// `was_live` is whether it ran until now, so an end is told of once.
fn note_end(process: &mut Process, was_live: bool) {
    let unwanted = match &process.stopped {
        Some(Stopped::Asked { who }) => *who == process.by,
        Some(Stopped::ThreadDone | Stopped::ThreadDeleted | Stopped::BotDeleted) => true,
        _ => process.is_held(),
    };
    if was_live && process.wake.is_some() {
        process.notice = !unwanted;
    }
}

/// Refuses `actor` a process for `thread` that isn't theirs to start.
fn may_start(actor: &Actor, thread: &str) -> Result<(), Refused> {
    let allowed = match actor {
        Actor::Agent { thread: caller } => caller == thread,
        Actor::Bot { .. } | Actor::Operator | Actor::App => true,
        Actor::Connector { .. } => false,
    };
    if allowed { Ok(()) } else { Err(Refused::NotAllowed("A process belongs to the thread that starts it".into())) }
}

fn queue(tx: &mut Tx<'_>, kind: &str, process: &Process) -> Result<(), Refused> {
    let payload = serde_json::to_value(Run { id: &process.id, run: process.run })
        .map_err(|err| Refused::Invalid(err.to_string()))?;
    tx.effect(CONNECTOR, kind, payload);
    Ok(())
}

fn found(tx: &Tx<'_>, id: &str) -> Result<Process, Refused> {
    tx.read().get::<Process>(id).map_err(invalid)?.ok_or_else(|| Refused::NotFound(format!("There's no process {id}")))
}

/// Process `id` while run `run` of it is the latest: what the connector says
/// of an earlier run is past.
fn this_run(tx: &Tx<'_>, id: &str, run: u32) -> Result<Option<Process>, Refused> {
    Ok(tx.read().get::<Process>(id).map_err(invalid)?.filter(|process| process.run == run))
}

/// Whether `actor` may stop or restart `process`: the user and the app, any
/// bot, and the agent of the thread it belongs to.
fn may_change(actor: &Actor, process: &Process) -> Result<(), Refused> {
    let allowed = match actor {
        Actor::Operator | Actor::App | Actor::Bot { .. } => true,
        Actor::Agent { thread } => *thread == process.thread,
        Actor::Connector { .. } => false,
    };
    if allowed { Ok(()) } else { Err(Refused::NotAllowed(format!("{} belongs to another thread", process.id))) }
}

fn connector_only(by_connector: bool) -> Result<(), Refused> {
    if by_connector {
        Ok(())
    } else {
        Err(Refused::NotAllowed("Only the processes connector says what a process did".into()))
    }
}

/// Who `actor` is, as a process records who started or stopped it.
pub(crate) fn who(actor: &Actor) -> String {
    match actor {
        Actor::Operator => "operator".into(),
        Actor::Agent { thread } => format!("agent:{thread}"),
        Actor::Bot { id } => format!("bot:{id}"),
        Actor::App => "app".into(),
        Actor::Connector { name } => name.clone(),
    }
}

fn valid_variable(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[allow(clippy::needless_pass_by_value)] // For `map_err`.
fn invalid(err: Error) -> Refused {
    Refused::Invalid(err.to_string())
}

/// Removes the logs in `dir` not written to since `KEEP` before `now`, but
/// those of `keep` (the processes still kept); how many it removed.
pub fn prune_logs(dir: &Path, now: SystemTime, keep: &[String]) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let id = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
        if path.extension().is_none_or(|extension| extension != "log") || keep.iter().any(|kept| kept == id) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| now.duration_since(modified).is_ok_and(|age| age > KEEP));
        if old && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use ar_data::Hub;

    use super::*;
    use crate::testing::whole;

    fn connector() -> Actor {
        Actor::Connector { name: CONNECTOR.into() }
    }

    fn start(hub: &Hub, actor: &Actor, thread: &str) -> Result<String, Error> {
        let action = ProcessAction::Start {
            thread: thread.into(),
            command: "npm run dev".into(),
            folder: PathBuf::from(whole("/work/app")),
            name: None,
            env: vec![("PORT".into(), "3000".into())],
            wake: false,
            answers: None,
        };
        let applied = hub.apply(actor, &action)?;
        let id = applied.changes.changes.iter().find(|change| change.kind == Process::KIND).unwrap().id.clone();
        Ok(id)
    }

    fn process(hub: &Hub, id: &str) -> Process {
        hub.read(|read| get(read, id)).unwrap().unwrap()
    }

    #[test]
    fn a_start_is_written_first_then_carried_out_by_the_connector() {
        let hub = Hub::in_memory().unwrap();
        let agent = Actor::Agent { thread: "a".into() };
        let id = start(&hub, &agent, "a").unwrap();
        assert_eq!(id, "p1");
        let effects = hub.pending_effects(CONNECTOR).unwrap();
        assert_eq!(
            (effects[0].kind.as_str(), &effects[0].payload),
            (START, &serde_json::json!({"id": "p1", "run": 1}))
        );
        let started = process(&hub, "p1");
        assert_eq!(
            (started.status, started.by.as_str(), started.label()),
            (Status::Starting, "agent:a", "npm run dev".into())
        );
        // Another thread's agent can't start one for thread a, nor say what it did.
        assert!(start(&hub, &Actor::Agent { thread: "b".into() }, "a").is_err());
        let running = ProcessAction::Started { id: id.clone(), run: 1, pid: 42 };
        assert!(hub.apply(&agent, &running).is_err());
        hub.apply(&connector(), &running).unwrap();
        let url = ProcessAction::Url { id: id.clone(), run: 1, url: "http://localhost:3000".into() };
        hub.apply(&connector(), &url).unwrap();
        let process = process(&hub, "p1");
        assert_eq!(
            (process.status, process.pid, process.url.as_deref()),
            (Status::Running, Some(42), Some("http://localhost:3000"))
        );
        assert_eq!(start(&hub, &Actor::Bot { id: "hubie".into() }, "bot-thread").unwrap(), "p2");
        assert_eq!(hub.read(|read| of_thread(read, "a")).unwrap().len(), 1);
    }

    #[test]
    fn stopping_queues_the_stop_and_the_exit_records_how_it_ended() {
        let hub = Hub::in_memory().unwrap();
        let id = start(&hub, &Actor::Operator, "a").unwrap();
        hub.apply(&connector(), &ProcessAction::Started { id: id.clone(), run: 1, pid: 42 }).unwrap();
        // The agent of another thread can't stop it.
        assert!(hub.apply(&Actor::Agent { thread: "b".into() }, &ProcessAction::Stop { id: id.clone() }).is_err());
        hub.apply(&Actor::Agent { thread: "a".into() }, &ProcessAction::Stop { id: id.clone() }).unwrap();
        assert_eq!(process(&hub, &id).status, Status::Stopping);
        assert_eq!(hub.pending_effects(CONNECTOR).unwrap().last().unwrap().kind, STOP);
        let exited = ProcessAction::Exited {
            id: id.clone(),
            run: 1,
            code: None,
            signal: Some("Terminated".into()),
            tail: Vec::new(),
        };
        hub.apply(&connector(), &exited).unwrap();
        let ended = process(&hub, &id);
        assert_eq!((ended.status, ended.outcome().as_deref()), (Status::Exited, Some("Stopped")));
        // Restarted, as it was: a new run, whose exit code shows.
        hub.apply(&Actor::Operator, &ProcessAction::Restart { id: id.clone() }).unwrap();
        let restarted = process(&hub, &id);
        assert_eq!((restarted.status, restarted.run, restarted.stopped.clone()), (Status::Starting, 2, None));
        assert!(hub.apply(&Actor::Operator, &ProcessAction::Restart { id: id.clone() }).is_err());
        // What the connector says of the run before is past.
        hub.apply(&connector(), &ProcessAction::Started { id: id.clone(), run: 1, pid: 7 }).unwrap();
        assert_eq!(process(&hub, &id).status, Status::Starting);
        hub.apply(&connector(), &ProcessAction::Started { id: id.clone(), run: 2, pid: 43 }).unwrap();
        hub.apply(
            &connector(),
            &ProcessAction::Exited { id: id.clone(), run: 2, code: Some(1), signal: None, tail: Vec::new() },
        )
        .unwrap();
        assert_eq!(process(&hub, &id).outcome().as_deref(), Some("Exited (1)"));
        let failed = ProcessAction::Failed { id: id.clone(), run: 2, message: "no such folder".into() };
        hub.apply(&connector(), &failed).unwrap();
        assert_eq!(process(&hub, &id).outcome().as_deref(), Some("Failed: no such folder"));
    }

    #[test]
    fn what_runs_is_listed_and_what_failed_since_the_app_started() {
        let hub = Hub::in_memory().unwrap();
        let listed = |since| -> Vec<String> {
            let found = hub.read(|read| listed(read, "t", since)).unwrap();
            found.into_iter().map(|process| process.id).collect()
        };
        let run = || {
            let id = start(&hub, &Actor::Operator, "t").unwrap();
            hub.apply(&connector(), &ProcessAction::Started { id: id.clone(), run: 1, pid: 42 }).unwrap();
            id
        };
        let end = |id: &str, code: Option<i32>| {
            let signal = code.is_none().then(|| "Killed".to_owned());
            let exited = ProcessAction::Exited { id: id.into(), run: 1, code, signal, tail: Vec::new() };
            hub.apply(&connector(), &exited).unwrap();
        };
        let (runs, done, error, killed, stopped) = (run(), run(), run(), run(), run());
        end(&done, Some(0));
        end(&error, Some(1));
        end(&killed, None);
        // Someone stopped it, however it then exits.
        hub.apply(&Actor::Operator, &ProcessAction::Stop { id: stopped.clone() }).unwrap();
        assert_eq!(listed(0), [&*runs, &error, &killed, &stopped], "one that's stopping still runs");
        end(&stopped, Some(143));
        assert_eq!(listed(0), [&*runs, &error, &killed]);
        // What failed before the app started isn't, nor what its quit stopped.
        let later = process(&hub, &killed).ended.unwrap() + 1;
        assert_eq!(listed(later), [&*runs]);
        hub.apply(&Actor::App, &ProcessAction::AppQuit).unwrap();
        assert_eq!(listed(later), [""; 0]);
        // One started again is listed as it runs.
        hub.apply(&Actor::Operator, &ProcessAction::Restart { id: done.clone() }).unwrap();
        assert_eq!(listed(later), [&*done]);
    }

    #[test]
    fn a_thread_done_or_deleted_stops_its_processes() {
        use crate::thread_data::ThreadAction;
        use crate::threads::ThreadMeta;

        let hub = Hub::in_memory().unwrap();
        for id in ["a", "b"] {
            let meta: ThreadMeta = serde_json::from_value(serde_json::json!({
                "id": id, "agent": "claude", "title": "Serve", "created": 1, "updated": 1
            }))
            .unwrap();
            hub.apply(&Actor::App, &ThreadAction::Create { repo: "/p".into(), meta }).unwrap();
        }
        let running = start(&hub, &Actor::Operator, "a").unwrap();
        hub.apply(&connector(), &ProcessAction::Started { id: running.clone(), run: 1, pid: 42 }).unwrap();
        let not_started = start(&hub, &Actor::Operator, "a").unwrap();
        let other = start(&hub, &Actor::Operator, "b").unwrap();
        hub.apply(&Actor::App, &ThreadAction::MarkDone { id: "a".into(), at: 5 }).unwrap();
        let stopped = process(&hub, &running);
        assert_eq!((stopped.status, stopped.stopped), (Status::Stopping, Some(Stopped::ThreadDone)));
        let effects = hub.pending_effects(CONNECTOR).unwrap();
        assert_eq!(effects.last().unwrap().payload, serde_json::json!({"id": running, "run": 1}));
        // One the connector hadn't started yet ends at once.
        assert_eq!(process(&hub, &not_started).status, Status::Exited);
        assert_eq!(process(&hub, &other).status, Status::Starting);
        let delete = ThreadAction::Delete { repo: "/p".into(), id: "b".into(), worktree: None };
        hub.apply(&Actor::App, &delete).unwrap();
        assert_eq!(process(&hub, &other).stopped, Some(Stopped::ThreadDeleted));
    }

    #[test]
    fn what_ran_when_the_app_quit_is_stopped_by_that_and_old_ones_go() {
        let hub = Hub::in_memory().unwrap();
        let id = start(&hub, &Actor::Operator, "a").unwrap();
        hub.apply(&connector(), &ProcessAction::Started { id: id.clone(), run: 1, pid: 42 }).unwrap();
        assert!(hub.apply(&Actor::Bot { id: "x".into() }, &ProcessAction::AppQuit).is_err());
        hub.apply(&Actor::App, &ProcessAction::AppQuit).unwrap();
        let quit = process(&hub, &id);
        assert_eq!(quit.outcome().as_deref(), Some("Stopped when Agent Hub quit"));
        assert_eq!(hub.read(|read| live_in(read, Path::new(&whole("/work")))).unwrap(), Vec::new());
        // Its exit, heard as the app stops it, keeps why.
        hub.apply(
            &connector(),
            &ProcessAction::Exited { id: id.clone(), run: 1, code: None, signal: None, tail: Vec::new() },
        )
        .unwrap();
        assert_eq!(process(&hub, &id).stopped, Some(Stopped::AppQuit));
        let ended = quit.ended.unwrap();
        hub.apply(&Actor::App, &ProcessAction::Prune { before: ended }).unwrap();
        assert_eq!(hub.read(all).unwrap().len(), 1);
        hub.apply(&Actor::App, &ProcessAction::Prune { before: ended + 1 }).unwrap();
        assert_eq!(hub.read(all).unwrap().len(), 0);
    }

    #[test]
    fn a_running_process_keeps_its_folder_in_use() {
        let hub = Hub::in_memory().unwrap();
        let id = start(&hub, &Actor::Operator, "a").unwrap();
        hub.apply(&connector(), &ProcessAction::Started { id, run: 1, pid: 42 }).unwrap();
        let in_use = |folder: &str| hub.read(|read| live_in(read, Path::new(&whole(folder)))).unwrap().len();
        assert_eq!((in_use("/work/app"), in_use("/work"), in_use("/work/other")), (1, 1, 0));
    }

    #[test]
    fn durations_are_short() {
        let cases =
            [(0, "0s"), (45, "45s"), (60, "1m"), (725, "12m"), (3600 + 240, "1h 4m"), (2 * 86_400 + 5 * 3600, "2d 5h")];
        for (seconds, shown) in cases {
            assert_eq!(short_duration(seconds), shown);
        }
    }

    #[test]
    fn old_logs_go_and_those_of_processes_kept_stay() {
        let dir = tempfile::tempdir().unwrap();
        for id in ["p1", "p2"] {
            std::fs::write(dir.path().join(format!("{id}.log")), "out").unwrap();
        }
        let later = SystemTime::now() + KEEP + Duration::from_secs(60);
        assert_eq!(prune_logs(dir.path(), SystemTime::now(), &[]), 0);
        assert_eq!(prune_logs(dir.path(), later, &["p2".into()]), 1);
        assert!(!dir.path().join("p1.log").exists() && dir.path().join("p2.log").exists());
    }

    #[test]
    fn a_background_commands_end_is_kept_until_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let agent = Actor::Agent { thread: "t".into() };
        let background = ProcessAction::Background {
            thread: "t".into(),
            command: "make build".into(),
            folder: PathBuf::from(whole("/work/app")),
            shell: Vec::new(),
            answers: None,
        };
        let pending = |hub: &Hub| {
            let found = hub.read(super::background).unwrap();
            found.into_iter().filter(|process| process.notice).map(|process| process.id).collect::<Vec<_>>()
        };
        let ended = |hub: &Hub, id: &str| {
            let end = ProcessAction::Exited { id: id.into(), run: 1, code: Some(0), signal: None, tail: Vec::new() };
            hub.apply(&connector(), &end).unwrap();
        };
        {
            let hub = Hub::open(&path).unwrap();
            hub.apply(&agent, &background).unwrap();
            assert!(hub.read(|read| awaited(read, "t")).unwrap());
            ended(&hub, "p1");
        }
        // The app stopped before telling it.
        let hub = Hub::open(&path).unwrap();
        assert_eq!(pending(&hub), ["p1"]);
        assert!(hub.read(|read| awaited(read, "t")).unwrap());
        hub.apply(&Actor::App, &ProcessAction::Told { id: "p1".into(), run: 1 }).unwrap();
        // A late word of its end doesn't bring it back.
        ended(&hub, "p1");
        assert_eq!(pending(&hub), Vec::<String>::new());
        assert!(!hub.read(|read| awaited(read, "t")).unwrap());

        // Whoever stops their own command isn't told of it; the user's stop is.
        for (by, told) in [(agent.clone(), false), (Actor::Operator, true)] {
            hub.apply(&agent, &background).unwrap();
            let id = hub.read(all).unwrap().last().unwrap().id.clone();
            hub.apply(&connector(), &ProcessAction::Started { id: id.clone(), run: 1, pid: 7 }).unwrap();
            hub.apply(&by, &ProcessAction::Stop { id: id.clone() }).unwrap();
            ended(&hub, &id);
            assert_eq!(pending(&hub).contains(&id), told);
        }

        // One started as any process is, whose agent asked to be told.
        let wakes = |name: &str, wake| ProcessAction::Start {
            thread: "t".into(),
            command: "make".into(),
            folder: PathBuf::from(whole("/work/app")),
            name: Some(name.into()),
            env: Vec::new(),
            wake,
            answers: None,
        };
        for wake in [false, true] {
            hub.apply(&agent, &wakes("build", wake)).unwrap();
            let id = hub.read(all).unwrap().last().unwrap().id.clone();
            assert_eq!(hub.read(|read| awaited(read, "t")).unwrap(), wake || pending(&hub) == ["p3"]);
            ended(&hub, &id);
            assert_eq!(pending(&hub).contains(&id), wake);
            hub.apply(&Actor::App, &ProcessAction::Told { id: id.clone(), run: 1 }).unwrap();
            assert!(!pending(&hub).contains(&id));
        }

        // Quitting leaves it to be told of at the next start; a thread done has nobody to tell.
        hub.apply(&agent, &background).unwrap();
        hub.apply(&Actor::App, &ProcessAction::AppQuit).unwrap();
        assert_eq!(pending(&hub), ["p3", "p6"]);
        hub.apply(&Actor::App, &ProcessAction::StopThread { thread: "t".into(), why: Stopped::ThreadDone }).unwrap();
        assert_eq!(pending(&hub), Vec::<String>::new());

        // A deleted bot's commands stop, and nothing else its thread runs.
        hub.apply(&agent, &background).unwrap();
        let server = start(&hub, &agent, "t").unwrap();
        hub.apply(&Actor::App, &ProcessAction::StopBackground { thread: "t".into() }).unwrap();
        let live: Vec<_> = hub.read(all).unwrap().into_iter().filter(|process| process.status.is_live()).collect();
        assert_eq!(live.len(), 1, "{live:?} {server}");
        assert_eq!(pending(&hub), Vec::<String>::new());
    }

    #[test]
    fn a_command_a_turn_waits_on_is_told_of_only_once_its_handed_over() {
        let hub = Hub::in_memory().unwrap();
        let bot = Actor::Bot { id: "keeper".into() };
        let hold = || {
            let id = reserve(&hub).unwrap();
            let held = Held {
                id: id.clone(),
                thread: "t".into(),
                command: "make test".into(),
                folder: PathBuf::from(whole("/work")),
                shell: Vec::new(),
                pid: 42,
                started: 100,
                timeout: Some(90),
            };
            hub.apply(&bot, &ProcessAction::Hold(held)).unwrap();
            id
        };
        let hand_over =
            |id: &str| hub.apply(&Actor::App, &ProcessAction::HandOver { id: id.into(), seen: 7, answers: None });
        let end = |id: &str| {
            let end = ProcessAction::Exited { id: id.into(), run: 1, code: Some(0), signal: None, tail: Vec::new() };
            hub.apply(&connector(), &end).unwrap();
        };
        let told = |id: &str| hub.read(background).unwrap().iter().any(|process| process.id == id && process.notice);
        let waits = || hub.read(|read| awaited(read, "t")).unwrap();
        let shown = || hub.read(|read| listed(read, "t", 0)).unwrap().len();

        // Only an id so far: a quick command leaves nothing else.
        assert_eq!(reserve(&hub).unwrap(), "p1");
        assert_eq!(hub.read(all).unwrap(), Vec::new());

        // It ends while the turn waits: its call is answered, and it leaves the list.
        let id = hold();
        assert_eq!((id.as_str(), shown(), waits()), ("p2", 1, false));
        end(&id);
        assert_eq!((told(&id), shown()), (false, 0));
        assert!(hand_over(&id).is_err(), "it has its result");

        // Handed over, it's told of once; it never starts again.
        let id = hold();
        assert!(hub.apply(&bot, &ProcessAction::HandOver { id: id.clone(), seen: 7, answers: None }).is_err());
        hand_over(&id).unwrap();
        assert!(waits() && !told(&id));
        end(&id);
        assert!(told(&id) && waits());
        assert_eq!(process(&hub, &id).wake.unwrap().seen, Some(7));
        hub.apply(&Actor::App, &ProcessAction::Told { id: id.clone(), run: 1 }).unwrap();
        end(&id);
        assert!(!told(&id) && !waits());
        assert!(hub.apply(&Actor::Operator, &ProcessAction::Restart { id }).is_err());

        // Past its time.
        let id = hold();
        hand_over(&id).unwrap();
        hub.apply(&connector(), &ProcessAction::TimedOut { id: id.clone(), run: 1 }).unwrap();
        end(&id);
        assert_eq!((told(&id), process(&hub, &id).outcome().unwrap().as_str()), (true, "Timed out after 90s"));

        // Handed over as it stops, it's told of; the app quitting tells of that one and not of one a turn waits on.
        let (waited, managed) = (hold(), hold());
        hub.apply(&Actor::Operator, &ProcessAction::Stop { id: managed.clone() }).unwrap();
        hand_over(&managed).unwrap();
        hub.apply(&Actor::App, &ProcessAction::AppQuit).unwrap();
        assert_eq!((told(&waited), told(&managed)), (false, true));
    }
}
