//! The commands of a bot's turn on Agent Hub's own agent. The app runs them, so
//! one can go on without the turn, and the call is answered with its result as
//! any tool's is. A command makes way, answered with its output so far, once a
//! message sent into the turn waits for the bot and it has run for a moment, or
//! once it has run for long: it's then a process like those started in the
//! background, whose end is told of (`ProcessAction::HandOver`).
//!
//! All of it is decided on the thread of the runner, so a command is answered
//! for once, and its end is either the call's result or told of.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::Context;
use serde::Deserialize as _;

use ar_agents::ToolContent;
use ar_data::Actor;
use ar_pty::plain::{self, Command, Ended};
use ar_store::processes::{self, Held, ProcessAction, Stopped};

use super::{AppCall, ThreadRunner};
use crate::clock::now;

/// How long a command runs before it shows, and may make way for a message: most have ended by then.
const SHOWN_AFTER: Duration = Duration::from_secs(2);
/// How long a turn waits on a command at most.
const LONGEST: Duration = Duration::from_mins(2);

/// [`LONGEST`]; a debug build takes the seconds from `AGENT_HUB_COMMAND_WAIT`, for checks that can't wait that long.
fn longest() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("AGENT_HUB_COMMAND_WAIT").ok().and_then(|seconds| seconds.parse().ok()) {
        return Duration::from_secs(seconds);
    }
    LONGEST
}

/// The log of the command `id`; a test's isn't among the user's.
fn log_file(id: &str) -> PathBuf {
    if cfg!(test) {
        let tests = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/commands");
        return tests.join(format!("{}-{id}.log", std::process::id()));
    }
    processes::log_file(id)
}

/// What the helper asks to run (`helper/src/bash.ts`).
#[derive(serde::Deserialize)]
struct Asked {
    command: String,
    folder: PathBuf,
    shell: Vec<String>,
    /// In seconds.
    #[serde(default)]
    timeout: Option<f64>,
    /// What the helper changed of its own environment.
    env: BTreeMap<String, String>,
}

/// The answer: `Ran` in `helper/src/protocol.ts`.
#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Ran {
    bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<i32>,
    timed_out: bool,
    left: bool,
    stopped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    handed: Option<Handed>,
}

#[derive(serde::Serialize)]
struct Handed {
    id: String,
    after: String,
    waiting: bool,
}

/// A command the turn waits on.
struct Waited {
    since: Instant,
    /// What it's recorded as once it shows.
    process: Held,
    shown: bool,
}

/// The commands of the running turn.
#[derive(Default)]
pub(super) struct Commands {
    /// Those it waits on, by their call's id.
    waited: BTreeMap<String, Waited>,
    /// The logs of those that ended before they showed, which go with the turn.
    logs: Vec<PathBuf>,
    /// The process groups of those that ended and left something running, which ends with the turn.
    left: Vec<u32>,
}

impl Commands {
    /// How many the turn waits on.
    #[cfg(all(test, unix))]
    pub(super) fn waiting(&self) -> usize {
        self.waited.len()
    }

    /// Ends the command the call `call` waits on, which was given up on; one that made way goes on.
    pub(super) fn cancel(&mut self, call: &str) {
        let Some(Waited { process, shown, .. }) = self.waited.remove(call) else { return };
        ar_pty::run::kill(&process.id);
        if !shown {
            self.logs.push(log_file(&process.id));
        }
    }

    /// The turn is over: nothing it waited on or left running outlives it.
    pub(super) fn end(&mut self) {
        while let Some(call) = self.waited.keys().next().cloned() {
            self.cancel(&call);
        }
        for log in self.logs.drain(..) {
            let _ = std::fs::remove_file(log);
        }
        crate::processes::end_left(std::mem::take(&mut self.left));
    }
}

impl Drop for Commands {
    fn drop(&mut self) {
        self.end();
    }
}

impl ThreadRunner {
    /// Runs a command of the bot's turn for its call `call`, answered once it ends or makes way.
    pub(super) fn run_command(&mut self, call: &str, input: &serde_json::Value, cx: &mut Context<Self>) {
        if let Err(why) = self.start_command(call, input, cx) {
            self.tell_app_call(call, AppCall::Done(vec![ToolContent::Text(why)], true));
        }
    }

    fn start_command(&mut self, call: &str, input: &serde_json::Value, cx: &mut Context<Self>) -> Result<(), String> {
        let bot = self.bot.as_ref().ok_or("Only a bot's commands are run so")?.id.clone();
        let asked = Asked::deserialize(input).map_err(|err| format!("Couldn't read the command: {err}"))?;
        let id = processes::reserve(crate::data::database()).map_err(|err| err.to_string())?;
        let log = log_file(&id);
        // As the helper's own commands have it: the app's, with what the bot's session gets and what the helper set.
        let mut env_remove: Vec<String> = ar_pi::WITHOUT_ENV.iter().map(|&name| name.to_owned()).collect();
        let set = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok());
        env_remove.extend(set.filter(|name| name.starts_with("PI_")));
        let session = crate::bot_keys::session_env(Some(&bot), self.app_socket.as_deref());
        let env = session.into_iter().map(|(name, value)| (name, value.expose().to_owned())).chain(asked.env).collect();
        let command = Command {
            id: id.clone(),
            command: asked.command.clone(),
            folder: asked.folder.clone(),
            shell: asked.shell.clone(),
            env,
            env_remove,
            log: log.clone(),
            timeout: asked.timeout.and_then(|seconds| Duration::try_from_secs_f64(seconds).ok()),
        };
        let (tell, heard) = async_channel::bounded(1);
        let pid = crate::processes::run_command(command, move |ended| {
            let _ = tell.send_blocking(ended);
        })?;
        // Where its output is, for the helper to read.
        self.tell_app_call(call, AppCall::Progress(log.display().to_string()));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It's a positive number of seconds.
        let timeout = asked.timeout.map(|seconds| seconds.ceil() as u64);
        let (command, folder, shell) = (asked.command, asked.folder, asked.shell);
        let process =
            Held { id: id.clone(), thread: self.id.clone(), command, folder, shell, pid, started: now(), timeout };
        self.commands.waited.insert(call.to_owned(), Waited { since: Instant::now(), process, shown: false });

        let of = call.to_owned();
        cx.spawn(async move |this, cx| {
            let Ok(ended) = heard.recv().await else { return };
            if this.update(cx, |this, _| this.command_ended(&of, &id, pid, ended)).is_err() {
                // Its thread isn't loaded any more.
                crate::processes::command_ended(crate::data::database(), &id, ended);
            }
        })
        .detach();
        let of = call.to_owned();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHOWN_AFTER).await;
            let shown = this.update(cx, |this, cx| {
                let shown = this.show_command(&of);
                this.make_way(cx);
                shown
            });
            if shown.is_ok_and(|shown| shown) {
                cx.background_executor().timer(longest().saturating_sub(SHOWN_AFTER)).await;
                let _ = this.update(cx, |this, cx| this.hand_over_command(&of, false, cx));
            }
        })
        .detach();
        Ok(())
    }

    /// Lists the command of `call` among the bot's processes, while it's waited on; whether it is.
    fn show_command(&mut self, call: &str) -> bool {
        let Some(waited) = self.commands.waited.get_mut(call) else { return false };
        let Some(bot) = &self.bot else { return false };
        let hold = ProcessAction::Hold(waited.process.clone());
        match crate::data::database().apply(&Actor::Bot { id: bot.id.clone() }, &hold) {
            Ok(_) => waited.shown = true,
            Err(err) => tracing::error!("Could not record a command: {err}"),
        }
        waited.shown
    }

    /// Has the commands that have run for a moment make way for what was sent into the turn, if anything waits.
    pub(super) fn make_way(&mut self, cx: &mut Context<Self>) {
        if !self.delivery.awaits_taking() {
            return;
        }
        let shown = self.commands.waited.iter().filter(|(_, waited)| waited.shown);
        for call in shown.map(|(call, _)| call.clone()).collect::<Vec<_>>() {
            self.hand_over_command(&call, true, cx);
        }
    }

    /// Answers `call` with its command's output so far, and lets that go on by itself.
    fn hand_over_command(&mut self, call: &str, waiting: bool, cx: &mut Context<Self>) {
        let Some(waited) = self.commands.waited.get(call) else { return };
        let id = waited.process.id.clone();
        let bytes = ar_pty::log::whole_size(&log_file(&id));
        // Recorded before the bot is told: it hears of the end even if the app stops in between.
        let hand_over = ProcessAction::HandOver { id: id.clone(), seen: bytes, answers: self.answering };
        if let Err(err) = crate::data::database().apply(&Actor::App, &hand_over) {
            tracing::warn!("Could not hand a command over: {err}");
            return;
        }
        plain::manage(&id);
        let after = processes::short_duration(i64::try_from(waited.since.elapsed().as_secs()).unwrap_or(i64::MAX));
        tracing::info!(thread = %self.id, process = id, waiting, "A command goes on without its turn");
        self.commands.waited.remove(call);
        self.set_awaits_command(true, cx);
        self.answer_command(call, &Ran { bytes, handed: Some(Handed { id, after, waiting }), ..Ran::default() });
    }

    /// The command `id` of `call` ended: that's the call's result, or told of if it made way.
    fn command_ended(&mut self, call: &str, id: &str, pid: u32, ended: Ended) {
        let hub = crate::data::database();
        let Some(Waited { shown, .. }) = self.commands.waited.remove(call) else {
            crate::processes::command_ended(hub, id, ended);
            if ended.left {
                crate::processes::end_left(vec![pid]);
            }
            return;
        };
        let log = log_file(id);
        let mut stopped = false;
        if shown {
            crate::processes::command_ended(hub, id, ended);
            let process = hub.read(|read| processes::get(read, id)).ok().flatten();
            stopped = process
                .is_some_and(|process| matches!(process.stopped, Some(Stopped::Asked { who }) if who == "operator"));
        } else {
            self.commands.logs.push(log.clone());
        }
        if ended.left {
            self.commands.left.push(pid);
        }
        let Ended { code, timed_out, left } = ended;
        self.answer_command(
            call,
            &Ran { bytes: ar_pty::log::size(&log), code: Some(code), timed_out, left, stopped, handed: None },
        );
    }

    fn answer_command(&mut self, call: &str, ran: &Ran) {
        let text = serde_json::to_string(ran).unwrap_or_default();
        self.tell_app_call(call, AppCall::Done(vec![ToolContent::Text(text)], false));
    }
}
