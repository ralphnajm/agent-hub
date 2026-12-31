//! Keeps track of every agent process the app starts, so none outlives it.
//!
//! Each agent runs in its own process group, so stopping it also stops the
//! processes it started (its tools, its MCP servers). The commands an agent
//! runs may have sessions and groups of their own (Claude Code's shells do),
//! which that doesn't reach: the agent's descendants are looked up while it
//! runs, and stopped with it. What was detached, its parent gone, is left
//! alone. (Linux and macOS; Windows stops the agent's process tree.) Sessions
//! end gracefully by closing the agent's input, then forcefully after a grace
//! period. The running agents are also recorded on disk, so the next start can
//! stop those an app crash left behind.
//!
//! An agent whose shell commands the app has no other hold on (Agent Hub's
//! own, [`Protocol::records_commands`](crate::Protocol::records_commands)) is
//! given a file for them in [`COMMANDS_ENV`]: each command's shell writes its
//! process group there as it starts. That reaches what's no descendant of the
//! agent any more, because the agent was killed or a command's shell ended
//! and left it in the background: those groups are ended when the agent dies
//! in its turn, when the app quits and at the next start after a crash.

use std::io::{Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

/// A running agent, as the supervisor follows it.
struct Live {
    pid: u32,
    program: PathBuf,
    /// Set once the process has ended.
    exited: Arc<AtomicBool>,
    /// Ends the session's input, which asks the agent to finish.
    close_input: Box<dyn Fn() + Send>,
}

static LIVE: Mutex<Vec<Live>> = Mutex::new(Vec::new());
static RECORD: OnceLock<PathBuf> = OnceLock::new();
static TRACES: OnceLock<PathBuf> = OnceLock::new();
/// The files of agents' commands, until none of what each records is left.
static COMMANDS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Names the file an agent's shells write their process groups to, one a
/// line. Its commands inherit it, which is how a group is known to still be
/// theirs: a process id is given out again once its group is gone.
pub const COMMANDS_ENV: &str = "AGENT_HUB_COMMANDS";

/// Writes every session's raw traffic with its agent to a file in `dir`
/// from now on, one per session, to replay sessions that went wrong.
pub fn trace_into(dir: PathBuf) {
    let _ = TRACES.set(dir);
}

/// A new file for a session's raw traffic, if traces are on.
pub(crate) fn trace_file(pid: u32) -> Option<std::fs::File> {
    let dir = TRACES.get()?;
    std::fs::create_dir_all(dir).ok()?;
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    std::fs::File::create(dir.join(format!("{millis}-{pid}.jsonl"))).ok()
}

/// What the record on disk holds.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    /// The app process the agents belong to.
    app: u32,
    agents: Vec<RecordedAgent>,
    /// The files of their commands' process groups ([`COMMANDS_ENV`]).
    #[serde(default)]
    commands: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RecordedAgent {
    pid: u32,
    program: PathBuf,
}

/// Records the running agents in `path` from now on. Call it once at startup,
/// after [`reap_orphans`].
pub fn record_in(path: PathBuf) {
    let _ = RECORD.set(path);
    save();
}

/// Stops the agents a previous run of the app recorded in `path` and left
/// running, because it crashed or was killed, with their descendants; returns
/// the agents' process ids. Only processes still running the recorded program
/// are stopped, so a reused process id is never touched.
pub fn reap_orphans(path: &Path) -> Vec<u32> {
    let Some(record) = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok()) else {
        return Vec::new();
    };
    if record.app != std::process::id() && is_alive(record.app) {
        // Another instance of the app is running; its agents are its own.
        return Vec::new();
    }
    let running = processes();
    let mut started = Vec::new();
    let reaped: Vec<u32> = record
        .agents
        .iter()
        .filter(|agent| runs(agent.pid, &agent.program))
        .map(|agent| {
            started.extend(descendants(&running, agent.pid));
            kill_group(agent.pid);
            agent.pid
        })
        .collect();
    end(&started);
    for commands in &record.commands {
        end_commands(commands);
        let _ = std::fs::remove_file(commands);
    }
    let _ = std::fs::remove_file(path);
    reaped
}

/// Follows the agent `pid` started with `program`, until [`forget`].
pub(crate) fn follow(pid: u32, program: &Path, exited: Arc<AtomicBool>, close_input: Box<dyn Fn() + Send>) {
    LIVE.lock().unwrap().push(Live { pid, program: program.to_path_buf(), exited, close_input });
    save();
}

/// Stops following the agent `pid`, which ended.
pub(crate) fn forget(pid: u32) {
    LIVE.lock().unwrap().retain(|live| live.pid != pid);
    save();
}

/// A new file for an agent's commands, or those the app runs for one, recorded
/// from now on: to give them as [`COMMANDS_ENV`].
pub fn commands_file() -> std::io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = match RECORD.get().and_then(|record| record.parent()) {
        Some(dir) => dir.join("commands"),
        None => std::env::temp_dir().join("agent-hub-commands"),
    };
    std::fs::create_dir_all(&dir)?;
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let file = dir.join(format!("{millis}-{}-{next}", std::process::id()));
    COMMANDS.lock().unwrap().push(file.clone());
    save();
    Ok(file)
}

/// Stops what's left of the commands recorded in `file`, with what they started.
pub(crate) fn end_commands(file: &Path) {
    end_groups(&command_groups(file));
}

/// Stops what's left of `groups`, some of those recorded in `file`, with what they started.
pub fn end_some_commands(file: &Path, groups: &[u32]) {
    let mut found = command_groups(file);
    found.retain(|(group, _)| groups.contains(group));
    end_groups(&found);
}

fn end_groups(groups: &[(u32, Vec<u32>)]) {
    if groups.is_empty() {
        return;
    }
    // Looked up while the groups run, and so are their descendants' parents.
    let running = processes();
    let started: Vec<Process> =
        groups.iter().flat_map(|(_, members)| members).flat_map(|pid| descendants(&running, *pid)).collect();
    for (group, _) in groups {
        kill_group(*group);
    }
    end(&started);
}

/// Forgets `file` once nothing it records is left.
pub(crate) fn forget_commands(file: &Path) {
    if command_groups(file).is_empty() {
        COMMANDS.lock().unwrap().retain(|recorded| recorded != file);
        let _ = std::fs::remove_file(file);
        save();
    }
}

/// The process groups recorded in `file` that still run its commands, each
/// with those of its processes that have the file in their environment.
fn command_groups(file: &Path) -> Vec<(u32, Vec<u32>)> {
    let Ok(recorded) = std::fs::read_to_string(file) else { return Vec::new() };
    let recorded: Vec<u32> =
        recorded.lines().filter_map(|line| line.trim().parse().ok()).filter(|group| *group > 1).collect();
    let mut groups: Vec<(u32, Vec<u32>)> = Vec::new();
    for (pid, group) in marked(&format!("{COMMANDS_ENV}={}", file.display())) {
        if !recorded.contains(&group) || pid == std::process::id() {
            continue;
        }
        match groups.iter_mut().find(|(of, _)| *of == group) {
            Some((_, members)) => members.push(pid),
            None => groups.push((group, vec![pid])),
        }
    }
    groups
}

/// Ends the running processes with one of `variables` (`NAME=value`) in their environment, which is
/// how those a command started are known to be its own, also in a session of their own and with
/// their parents gone: asked to first, then killed once `grace` is over.
pub fn end_marked(variables: &[String], grace: Duration) {
    let left = || -> Vec<u32> {
        let found = variables.iter().flat_map(|variable| marked(variable)).map(|(pid, _)| pid);
        found.filter(|pid| *pid > 1 && *pid != std::process::id()).collect()
    };
    let signal = |name: &str, pids: &[u32]| {
        let mut command = Command::new("kill");
        command.arg(name).args(pids.iter().map(u32::to_string));
        let _ = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    };
    let mut pids = left();
    if pids.is_empty() {
        return;
    }
    signal("-TERM", &pids);
    let deadline = Instant::now() + grace;
    while !pids.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        pids = left();
    }
    if !pids.is_empty() {
        signal("-KILL", &pids);
    }
}

/// The running processes with `variable` (`NAME=value`) in their environment,
/// each with its process group.
#[cfg(target_os = "linux")]
fn marked(variable: &str) -> Vec<(u32, u32)> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let environment = std::fs::read(entry.path().join("environ")).ok()?;
            environment.split(|byte| *byte == 0).any(|set| set == variable.as_bytes()).then_some(())?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // After the command's name: the state, the parent, the group.
            let group = stat.rsplit_once(')')?.1.split_whitespace().nth(2)?.parse().ok()?;
            Some((pid, group))
        })
        .collect()
}

/// As `ps` shows them, each command with its environment after it.
#[cfg(all(unix, not(target_os = "linux")))]
fn marked(variable: &str) -> Vec<(u32, u32)> {
    let Ok(output) = Command::new("ps").args(["-axww", "-E", "-o", "pid=,pgid=,command="]).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(variable))
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?.parse().ok()?, words.next()?.parse().ok()?))
        })
        .collect()
}

/// Commands aren't recorded here.
#[cfg(not(unix))]
fn marked(_variable: &str) -> Vec<(u32, u32)> {
    Vec::new()
}

/// A process the app started that isn't an agent, such as a local MCP server
/// of the app's own, followed as agents are: recorded on disk while it runs,
/// ended with the app and reaped after a crash. It leads a process group of
/// its own (which the caller sets as it starts it); dropping this ends the
/// group and what it started, so drop it before the process is waited for.
pub struct Supervised {
    pid: u32,
    exited: Arc<AtomicBool>,
    released: bool,
}

impl Supervised {
    /// Follows `pid`, started with `program`; `close_input` asks it to finish.
    pub fn new(pid: u32, program: &Path, close_input: Box<dyn Fn() + Send>) -> Self {
        let exited = Arc::new(AtomicBool::new(false));
        follow(pid, program, exited.clone(), close_input);
        Self { pid, exited, released: false }
    }

    /// To set once the process has ended, so quitting doesn't wait for it.
    pub fn exited(&self) -> Arc<AtomicBool> {
        self.exited.clone()
    }

    /// Stops following a process that has ended, leaving what it started
    /// running: a sign-in's may have opened the user's browser.
    pub fn release(mut self) {
        self.released = true;
    }
}

impl Drop for Supervised {
    fn drop(&mut self) {
        if self.released {
            return forget(self.pid);
        }
        // Looked up while it runs, and so are its descendants' parents.
        let started = started_by(self.pid);
        kill_group(self.pid);
        end(&started);
        forget(self.pid);
    }
}

/// Runs a one-off CLI command in its own supervised process group. Files
/// collect its output so a child holding stdout open cannot block shutdown.
pub fn run_command(command: &mut Command, timeout: Duration, stopping: impl Fn() -> bool) -> Result<Output> {
    run_with_input(command, None, timeout, stopping)
}

/// [`run_command`] with `input` on the command's standard input, for what
/// mustn't be among its arguments or in its environment, such as a token.
pub fn run_with_input(
    command: &mut Command,
    input: Option<&str>,
    timeout: Duration,
    stopping: impl Fn() -> bool,
) -> Result<Output> {
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    command.stdout(stdout.try_clone()?).stderr(stderr.try_clone()?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);

    let program = PathBuf::from(command.get_program());
    let mut child = command.spawn().with_context(|| format!("Could not start {}", program.display()))?;
    let pid = child.id();
    let exited = Arc::new(AtomicBool::new(false));
    follow(pid, &program, exited.clone(), Box::new(|| {}));
    if let Some((input, mut stdin)) = input.map(str::to_owned).zip(child.stdin.take()) {
        // From a thread of its own: a command that doesn't read it isn't waited for here.
        std::thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut stdin, input.as_bytes());
        });
    }

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if !stopping() && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            result => {
                kill_group(pid);
                let _ = child.wait();
                break result.and_then(|_| Err(std::io::Error::other("The command timed out or was stopped")));
            }
        }
    };
    exited.store(true, Ordering::Release);
    forget(pid);
    let status = status?;
    let read = |file: &mut std::fs::File| -> std::io::Result<Vec<u8>> {
        // Keep the tail, where a failed command usually prints its reason.
        file.seek(std::io::SeekFrom::Start(file.metadata()?.len().saturating_sub(64 * 1024)))?;
        let mut bytes = Vec::new();
        file.take(64 * 1024).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    if stopping() {
        bail!("The command was stopped");
    }
    Ok(Output { status, stdout: read(&mut stdout)?, stderr: read(&mut stderr)? })
}

/// Ends every agent: asks each to finish, waits up to `grace` for them all,
/// then stops the rest with their process groups, and what they had started.
/// For when the app quits.
pub fn shutdown_all(grace: Duration) {
    let mut started = Vec::new();
    let live: Vec<(u32, Arc<AtomicBool>)> = {
        let live = LIVE.lock().unwrap();
        // Looked up while the agents still run, and so are their descendants' parents.
        let running = processes();
        for agent in live.iter() {
            if !agent.exited.load(Ordering::Relaxed) {
                started.extend(descendants(&running, agent.pid));
            }
            (agent.close_input)();
        }
        live.iter().map(|agent| (agent.pid, Arc::clone(&agent.exited))).collect()
    };
    let deadline = Instant::now() + grace;
    let all_ended = || live.iter().all(|(_, exited)| exited.load(Ordering::Relaxed));
    while Instant::now() < deadline && !all_ended() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let running = processes();
    for (pid, exited) in &live {
        if !exited.load(Ordering::Relaxed) {
            // With what it started while finishing.
            started.extend(descendants(&running, *pid));
            kill_group(*pid);
        }
    }
    end(&started);
    LIVE.lock().unwrap().clear();
    // With what turns that are over left in the background.
    let recorded = std::mem::take(&mut *COMMANDS.lock().unwrap());
    for commands in recorded {
        end_commands(&commands);
        let _ = std::fs::remove_file(commands);
    }
    save();
}

/// A running process, told apart from a later one given the same id by when
/// it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Process {
    pid: u32,
    started: String,
}

/// The processes `pid` started, and those they did, that still have it as an ancestor.
pub(crate) fn started_by(pid: u32) -> Vec<Process> {
    descendants(&processes(), pid)
}

/// Of `running` (each with its parent's id), those descending from `pid`.
fn descendants(running: &[(Process, u32)], pid: u32) -> Vec<Process> {
    let mut found: Vec<Process> = Vec::new();
    let mut parents = vec![pid];
    while let Some(parent) = parents.pop() {
        for (process, _) in running.iter().filter(|(_, of)| *of == parent) {
            if process.pid != pid && !found.contains(process) {
                parents.push(process.pid);
                found.push(process.clone());
            }
        }
    }
    found
}

/// Stops those of `found` still running, whatever their group or parent is by
/// now; a process that has since been given one of their ids is left alone.
pub(crate) fn end(found: &[Process]) {
    if found.is_empty() {
        return;
    }
    let running = processes();
    let targets: Vec<String> = running
        .iter()
        .filter(|(process, _)| process.pid != std::process::id() && found.contains(process))
        .map(|(process, _)| process.pid.to_string())
        .collect();
    if !targets.is_empty() {
        let _ = Command::new("kill").arg("-KILL").args(targets).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// The running processes, each with its parent's id.
#[cfg(target_os = "linux")]
fn processes() -> Vec<(Process, u32)> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // After the command's name, which may hold anything: the state, the parent,
            // and 18 fields on, when it started.
            let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
            let parent = fields.nth(1)?.parse().ok()?;
            let started = fields.nth(17)?.to_owned();
            Some((Process { pid, started }, parent))
        })
        .collect()
}

/// The running processes, as `ps` lists them.
#[cfg(all(unix, not(target_os = "linux")))]
fn processes() -> Vec<(Process, u32)> {
    let Ok(output) = Command::new("ps").args(["-axo", "pid=,ppid=,lstart="]).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let parent = words.next()?.parse().ok()?;
            Some((Process { pid, started: words.collect::<Vec<_>>().join(" ") }, parent))
        })
        .collect()
}

/// Not listed here: `taskkill /T` takes an agent's tree while it runs.
#[cfg(not(unix))]
fn processes() -> Vec<(Process, u32)> {
    Vec::new()
}

/// Stops the process group the agent `pid` leads, and with it what it started.
pub(crate) fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Whether process `pid` is running.
fn is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Whether process `pid` still runs `program`. Only known where the system
/// says (Linux); elsewhere it's not assumed.
fn runs(pid: u32, program: &Path) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| {
        let program = program.to_string_lossy();
        cmdline.split(|b| *b == 0).any(|arg| String::from_utf8_lossy(arg).ends_with(program.as_ref()))
    })
}

/// Writes the running agents to the record, if there is one. One write at a time, each with the
/// agents as they are once it's its turn: two at once would share the temporary file, and the
/// later could write an older list.
fn save() {
    static SAVING: Mutex<()> = Mutex::new(());
    let Some(path) = RECORD.get() else { return };
    let _saving = SAVING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let agents: Vec<RecordedAgent> = LIVE
        .lock()
        .unwrap()
        .iter()
        .map(|live| RecordedAgent { pid: live.pid, program: live.program.clone() })
        .collect();
    let commands = COMMANDS.lock().unwrap().clone();
    let record = Record { app: std::process::id(), agents, commands };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let temporary = path.with_extension("json.tmp");
    if let Ok(json) = serde_json::to_vec(&record)
        && std::fs::write(&temporary, json).is_ok()
    {
        let _ = std::fs::rename(&temporary, path);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    use std::process::Child;

    fn sleeper(seconds: u32) -> Child {
        use std::os::unix::process::CommandExt as _;
        // A shell that starts a child of its own, in a group of its own.
        Command::new("sh")
            .args(["-c", &format!("sleep {seconds} & wait")])
            .process_group(0)
            .stdin(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn stopping_an_agent_stops_what_it_started() {
        let mut child = sleeper(30);
        let pid = child.id();
        std::thread::sleep(Duration::from_millis(200));
        let started = Command::new("pgrep").args(["-g", &pid.to_string()]).output().unwrap();
        assert!(String::from_utf8_lossy(&started.stdout).lines().count() >= 2);
        kill_group(pid);
        assert!(child.wait().is_ok());
        std::thread::sleep(Duration::from_millis(200));
        let left = Command::new("pgrep").args(["-g", &pid.to_string()]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_left_its_group_and_parent_ends_by_its_mark() {
        use std::os::unix::process::CommandExt as _;
        let dir = tempfile::tempdir().unwrap();
        // Two servers in sessions of their own, one of which ignores being asked, and their shells gone.
        let script = "setsid sh -c 'echo $$ > polite; exec sleep 60' & \
                      setsid sh -c \"trap '' TERM; echo \\$\\$ > stubborn; while :; do sleep 0.1; done\" & \
                      while [ ! -s polite ] || [ ! -s stubborn ]; do sleep 0.05; done";
        let run = |mark: &str| {
            let mut command = Command::new("sh");
            command.args(["-c", script]).env("AH_TEST_MARK", mark).current_dir(dir.path().join(mark));
            assert!(command.process_group(0).status().unwrap().success());
            ["polite", "stubborn"].map(|name| written_pid(&dir.path().join(mark).join(name)))
        };
        std::fs::create_dir_all(dir.path().join("ours")).unwrap();
        std::fs::create_dir_all(dir.path().join("others")).unwrap();
        let (ours, others) = (run("ours"), run("others"));
        end_marked(&["AH_TEST_MARK=ours".into()], Duration::from_millis(500));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(ours.map(is_alive), [false, false]);
        assert_eq!(others.map(is_alive), [true, true]);
        end_marked(&["AH_TEST_MARK=others".into()], Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(others.map(is_alive), [false, false]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reaps_only_what_a_dead_app_left_running() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agents.json");
        // Started as agents are: in the background slice, where there is one.
        let mut orphan = crate::background::command("sh");
        let up = dir.path().join("up");
        orphan.args(["-c", &format!("echo $$ > '{}'; sleep 30 & wait", up.display())]).stdin(Stdio::null());
        std::os::unix::process::CommandExt::process_group(&mut orphan, 0);
        let mut orphan = orphan.spawn().unwrap();
        assert_eq!(written_pid(&up), orphan.id());
        // A record from an app that's gone, naming a live agent and a reused id.
        let record = Record {
            app: u32::MAX - 1,
            agents: vec![
                RecordedAgent { pid: orphan.id(), program: PathBuf::from("sh") },
                RecordedAgent { pid: std::process::id(), program: PathBuf::from("/not/the/test") },
            ],
            commands: Vec::new(),
        };
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        let reaped = reap_orphans(&path);
        assert_eq!(reaped, [orphan.id()]);
        assert!(orphan.wait().is_ok());
        assert!(!path.exists());
        assert_eq!(reap_orphans(&path), Vec::<u32>::new());
    }

    /// The pid a command wrote to `path`, once it has.
    #[cfg(target_os = "linux")]
    fn written_pid(path: &Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(pid) = std::fs::read_to_string(path).ok().and_then(|text| text.trim().parse().ok()) {
                return pid;
            }
            assert!(Instant::now() < deadline, "the command didn't start");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(target_os = "linux")]
    fn runs_still(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z "))
    }

    /// Whether `pid` is gone, or only waits to be reaped, within a few seconds.
    #[cfg(target_os = "linux")]
    fn ends(pid: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while runs_still(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        !runs_still(pid)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ends_the_agents_descendants_and_leaves_what_was_detached() {
        use std::os::unix::process::CommandExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (child, detached) = (dir.path().join("child"), dir.path().join("detached"));
        // As an agent's shell does, a command in a session of its own; and one
        // detached: the shell that started it is gone at once.
        let command =
            |path: &Path| format!("setsid sh -c 'echo $$ > {}; exec sleep 30' >/dev/null 2>&1 &", path.display());
        let script = format!("sh -c \"$DETACH\"; {} wait", command(&child));
        let mut agent = Command::new("sh")
            .args(["-c", &script])
            .env("DETACH", command(&detached))
            .process_group(0)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let (child, detached) = (written_pid(&child), written_pid(&detached));
        let started = started_by(agent.id());
        kill_group(agent.id());
        agent.wait().unwrap();
        assert!(runs_still(child), "its own session is out of the group's reach");
        end(&started);
        assert!(ends(child));
        assert!(runs_still(detached));
        kill_group(detached);
    }

    /// A shell in a group of its own, as an agent's command, which records it
    /// in `file` and leaves a sleeper in the background, whose pid it writes.
    #[cfg(target_os = "linux")]
    fn command(file: &Path, pid: &Path) -> u32 {
        use std::os::unix::process::CommandExt as _;
        let script = format!("echo $$ >>\"${COMMANDS_ENV}\"; sleep 30 >/dev/null 2>&1 & echo $! >'{}'", pid.display());
        let mut shell =
            Command::new("sh").args(["-c", &script]).env(COMMANDS_ENV, file).process_group(0).spawn().unwrap();
        shell.wait().unwrap();
        written_pid(pid)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_a_recorded_command_left_in_the_background_is_ended() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("commands");
        let left = command(&file, &dir.path().join("left"));
        // Another agent's, and a group given an id the file has, which aren't the file's.
        let other = command(&dir.path().join("other"), &dir.path().join("another"));
        let mut unrelated = sleeper(30);
        let mut recorded = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        std::io::Write::write_all(&mut recorded, format!("{}\n0\n1\n", unrelated.id()).as_bytes()).unwrap();
        end_commands(&file);
        assert!(ends(left));
        assert!(runs_still(other) && runs_still(unrelated.id()));
        end_commands(&dir.path().join("other"));
        assert!(ends(other));
        kill_group(unrelated.id());
        unrelated.wait().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_the_commands_named_are_ended() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("commands");
        let (over, managed) = (command(&file, &dir.path().join("over")), command(&file, &dir.path().join("managed")));
        let groups = command_groups(&file);
        let group = groups.iter().find(|(_, members)| members.contains(&over)).unwrap().0;
        end_some_commands(&file, &[group]);
        assert!(ends(over));
        assert!(runs_still(managed));
        end_commands(&file);
        assert!(ends(managed));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_a_dead_apps_agents_commands_left_is_ended_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("commands");
        let left = command(&file, &dir.path().join("left"));
        let path = dir.path().join("agents.json");
        let record = Record { app: u32::MAX - 1, agents: Vec::new(), commands: vec![file.clone()] };
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        reap_orphans(&path);
        assert!(ends(left));
        assert!(!file.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_given_the_id_of_one_that_ended_is_left_alone() {
        let mut child = sleeper(30);
        let found = started_by(std::process::id());
        let mut process = found.into_iter().find(|process| process.pid == child.id()).unwrap();
        process.started.push('0');
        end(&[process]);
        assert!(runs_still(child.id()));
        kill_group(child.id());
        child.wait().unwrap();
    }
}
