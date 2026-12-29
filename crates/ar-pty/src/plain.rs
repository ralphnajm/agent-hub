//! Running a command without a terminal, as an agent's own shell tool does: no
//! input, and its output and errors through one pipe, in the order it wrote
//! them, appended to its log as they are. In a terminal many programs write
//! something else (colours, a pager, a prompt).
//!
//! It's among the running processes of [`crate::run`], which stops it, and
//! leads a process group of its own. Its end waits for its last output: what it
//! left running may hold the pipe, so that's until the pipe has been quiet for a
//! moment. What it left stays, for whoever waits on the command to end, unless
//! nobody does ([`manage`]).

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};

use crate::run::{Io, Live, Signal, live, signal_group};

/// How long the pipe has to be quiet, once the shell ended, for the output to be over.
const QUIET: Duration = Duration::from_millis(100);

/// What to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// The app's id for it.
    pub id: String,
    /// A shell command line.
    pub command: String,
    pub folder: PathBuf,
    /// The shell's program and arguments, which the command follows: `sh -c`
    /// (`cmd /C` on Windows) when empty.
    pub shell: Vec<String>,
    /// Set for it, over the app's own environment without `env_remove`.
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    /// Where its output goes: a file of its own.
    pub log: PathBuf,
    /// It's killed when it runs longer.
    pub timeout: Option<Duration>,
}

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// Its exit code, as a shell gives it: 128 and the signal's number when one ended it.
    pub code: i32,
    /// It ran past its time.
    pub timed_out: bool,
    /// Something it started still runs in its group.
    pub left: bool,
}

/// Starts `command` and returns its process id (its group's); `ended` hears
/// of its end, on a thread of its own.
pub fn start(command: Command, ended: impl FnOnce(Ended) + Send + 'static) -> Result<u32> {
    let Command { id, command, folder, shell, env, env_remove, log, timeout } = command;
    if live().contains_key(&id) {
        bail!("{id} is running already");
    }
    if !folder.is_dir() {
        bail!("There's no folder {}", folder.display());
    }
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("Couldn't make {}", dir.display()))?;
    }
    // One of an earlier command given the same id, such as before the data was put back from a copy.
    let _ = std::fs::remove_file(&log);
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .with_context(|| format!("Couldn't open {}", log.display()))?;
    let (mut output, input) = std::io::pipe().context("Couldn't make a pipe for its output")?;
    let default: &[&str] = if cfg!(windows) { &["cmd", "/C"] } else { &["sh", "-c"] };
    let shell = if shell.is_empty() { default.iter().map(|&part| part.to_owned()).collect() } else { shell };
    let mut child = {
        // Gone once it's started, with its ends of the pipe: they would keep it open.
        let mut spawned = std::process::Command::new(&shell[0]);
        spawned.args(&shell[1..]).arg(&command).current_dir(&folder);
        for name in &env_remove {
            spawned.env_remove(name);
        }
        spawned.envs(env).stdin(Stdio::null()).stdout(input.try_clone()?).stderr(input);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut spawned, 0);
        spawned.spawn().with_context(|| format!("Couldn't start {}", shell[0]))?
    };
    let pid = child.id();
    let (exited, managed) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let io = Io::Plain { managed: managed.clone() };
    live().insert(id.clone(), Live { run: 1, pid, exited: exited.clone(), io });

    // Says that more came; gone at the pipe's end.
    let (more, came) = mpsc::sync_channel::<()>(1);
    let over = exited.clone();
    std::thread::Builder::new().name(format!("command-{id}-out")).spawn(move || {
        let mut buffer = [0_u8; 8192];
        while let Ok(read @ 1..) = output.read(&mut buffer) {
            // What it left running may write on: nobody reads that, and it mustn't fail for it.
            if over.load(Ordering::Acquire) {
                continue;
            }
            if let Err(err) = log.write_all(&buffer[..read]) {
                tracing::warn!("Couldn't write a command's log: {err}");
            }
            let _ = more.try_send(());
        }
    })?;

    let timed_out = Arc::new(AtomicBool::new(false));
    let (done, finished) = mpsc::channel::<()>();
    if let Some(timeout) = timeout {
        let timed_out = timed_out.clone();
        std::thread::Builder::new().name(format!("command-{id}-timeout")).spawn(move || {
            if finished.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout) {
                timed_out.store(true, Ordering::Release);
                signal_group(pid, Signal::Kill);
            }
        })?;
    }

    std::thread::Builder::new().name(format!("command-{id}-wait")).spawn(move || {
        let status = child.wait();
        let mut killed = false;
        loop {
            if !killed && managed.load(Ordering::Acquire) {
                signal_group(pid, Signal::Kill);
                killed = true;
            }
            if came.recv_timeout(QUIET).is_err() {
                break;
            }
        }
        drop(done);
        live().remove(&id);
        exited.store(true, Ordering::Release);
        let left = !killed && group_runs(pid);
        ended(Ended { code: status.map_or(1, code_of), timed_out: timed_out.load(Ordering::Acquire), left });
    })?;
    Ok(pid)
}

/// Nobody waits on the command `id` any more: what it leaves running ends with it.
pub fn manage(id: &str) {
    if let Some(Live { io: Io::Plain { managed }, .. }) = live().get(id) {
        managed.store(true, Ordering::Release);
    }
}

fn code_of(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

/// Whether anything of the process group `pid` led still runs.
fn group_runs(pid: u32) -> bool {
    if cfg!(not(unix)) {
        return false;
    }
    let mut asked = std::process::Command::new("kill");
    asked.args(["-0", "--", &format!("-{pid}")]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    asked.status().is_ok_and(|status| status.success())
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::run;

    struct Started {
        pid: u32,
        ended: mpsc::Receiver<Ended>,
        log: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Started {
        fn end(&self) -> Ended {
            self.ended.recv_timeout(Duration::from_secs(10)).expect("it ends")
        }

        fn output(&self) -> String {
            std::fs::read_to_string(&self.log).unwrap()
        }
    }

    fn begin(id: &str, command: &str, timeout: Option<Duration>) -> Started {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join(format!("{id}.log"));
        let command = Command {
            id: id.into(),
            command: command.into(),
            folder: dir.path().to_path_buf(),
            shell: Vec::new(),
            env: vec![("GREETING".into(), "hello".into())],
            env_remove: vec!["CARGO_PKG_NAME".into()],
            log: log.clone(),
            timeout,
        };
        let (sender, ended) = mpsc::channel();
        let pid = start(command, move |end| {
            let _ = sender.send(end);
        })
        .unwrap();
        Started { pid, ended, log, _dir: dir }
    }

    fn ended(code: i32) -> Ended {
        Ended { code, timed_out: false, left: false }
    }

    #[test]
    fn its_output_and_errors_come_in_order_without_a_terminal() {
        let script = "echo one; echo two >&2; echo three >/dev/stderr; test -t 1 || echo \"$GREETING$CARGO_PKG_NAME\"; \
                      read line || echo no input; exit 3";
        let started = begin("c-order", script, None);
        assert_eq!(started.end(), ended(3));
        assert_eq!(started.output(), "one\ntwo\nthree\nhello\nno input\n");
        assert_eq!(run::running("c-order"), None);
    }

    #[test]
    fn a_stop_and_a_timeout_end_its_whole_group() {
        let stopped = begin("c-stop", "sleep 30 & sleep 30", None);
        assert!(run::stop("c-stop", Duration::from_secs(5)));
        assert_eq!(stopped.end(), ended(128 + 15));
        let killed = begin("c-kill", "trap '' TERM; echo up; sleep 30 & wait", None);
        assert!(run::kill("c-kill"));
        assert_eq!(killed.end(), ended(128 + 9));
        let slow = begin("c-timeout", "echo half; sleep 30 & sleep 30", Some(Duration::from_millis(300)));
        assert_eq!(slow.end(), Ended { timed_out: true, ..ended(128 + 9) });
        assert_eq!(slow.output(), "half\n");
        for pid in [stopped.pid, killed.pid, slow.pid] {
            assert!(!group_runs(pid));
        }
    }

    #[test]
    fn what_it_leaves_running_stays_unless_nobody_waits_on_it() {
        let left = begin("c-left", "sleep 30 & echo on", None);
        let asked = Instant::now();
        assert_eq!(left.end(), Ended { left: true, ..ended(0) });
        assert!(asked.elapsed() < Duration::from_secs(5), "what it left holds the pipe, and isn't waited for");
        signal_group(left.pid, Signal::Kill);

        let managed = begin("c-managed", "sleep 30 & sleep 0.3; echo on", None);
        manage("c-managed");
        assert_eq!(managed.end(), ended(0));
        assert!(!group_runs(managed.pid));
    }
}
