//! Runs the command that signs the user in to a subscription, under the
//! supervisor, and says each line it prints. Stopping it, and quitting the
//! app, kill that process alone, so a browser it opened stays.

use std::io::{BufRead as _, Write as _};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use ar_agents::supervisor::Supervised;

/// What a sign-in's process says.
pub enum Said {
    Line(String),
    /// Nothing follows.
    Ended(Ended),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Succeeded,
    Failed,
    /// By [`Control::stop`], or the app quitting.
    Stopped,
    TimedOut,
}

/// What the user can do to a sign-in that's running.
#[derive(Clone)]
pub struct Control {
    stop: Arc<AtomicBool>,
    input: Arc<Mutex<Option<ChildStdin>>>,
}

impl Control {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Writes `line` to the process, such as a pasted code; false when it's gone.
    pub fn send(&self, line: &str) -> bool {
        let mut input = self.input.lock().unwrap_or_else(PoisonError::into_inner);
        input.as_mut().is_some_and(|input| writeln!(input, "{line}").and_then(|()| input.flush()).is_ok())
    }
}

/// Starts `command`, which has `within` to finish. What it prints to its
/// errors is dropped: it may hold what mustn't be logged.
pub fn start(mut command: Command, within: Duration) -> std::io::Result<(Control, async_channel::Receiver<Said>)> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let program = std::path::PathBuf::from(command.get_program());
    let mut child = command.spawn()?;
    let control = Control { stop: Arc::new(AtomicBool::new(false)), input: Arc::new(Mutex::new(child.stdin.take())) };
    let stop = control.stop.clone();
    let supervised = {
        let stop = stop.clone();
        Supervised::new(child.id(), &program, Box::new(move || stop.store(true, Ordering::Release)))
    };
    let (sender, said) = async_channel::unbounded();
    let (read_out, all_read) = mpsc::channel();
    let output = child.stdout.take();
    let lines = sender.clone();
    std::thread::spawn(move || {
        if let Some(output) = output {
            for line in std::io::BufReader::new(output).lines().map_while(Result::ok) {
                let _ = lines.send_blocking(Said::Line(line));
            }
        }
        let _ = read_out.send(());
    });
    let input = control.input.clone();
    std::thread::spawn(move || {
        let deadline = Instant::now() + within;
        let ended = loop {
            match child.try_wait() {
                Ok(Some(status)) => break if status.success() { Ended::Succeeded } else { Ended::Failed },
                Ok(None) if stop.load(Ordering::Acquire) => break Ended::Stopped,
                Ok(None) if Instant::now() >= deadline => break Ended::TimedOut,
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => break Ended::Failed,
            }
        };
        if matches!(ended, Ended::Stopped | Ended::TimedOut) {
            let _ = child.kill();
        }
        let _ = child.wait();
        input.lock().unwrap_or_else(PoisonError::into_inner).take();
        supervised.exited().store(true, Ordering::Release);
        supervised.release();
        // What it printed last; whatever else holds its output open isn't waited for.
        let _ = all_read.recv_timeout(Duration::from_secs(1));
        let _ = sender.send_blocking(Said::Ended(ended));
    });
    Ok((control, said))
}
