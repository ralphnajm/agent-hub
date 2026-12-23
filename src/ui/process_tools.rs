//! The process tools (`ar_tools::processes`), carried out for the agent or
//! bot of a thread: starting a process is an action written first, which the
//! `processes` connector carries out (`crate::processes`); listing and
//! reading logs read the data layer and the log files.

use std::path::Path;

use gpui::{Context, Entity};

use ar_data::{Actor, Entity as _};
use ar_store::processes::{self, Process, ProcessAction};
use ar_tasks::Role;
use ar_tools::processes::{self as tools, Call};

use super::workspace::WorkspaceView;
use crate::clock::now;
use crate::data;
use crate::runner::ThreadRunner;
use ar_agents::delivery::{BotNotice, MessageCard, NoticeKind, Origin};

impl WorkspaceView {
    /// Follows the commands left running in the background (`commands`, as
    /// [`processes::background`] has them): their threads show as waiting on
    /// them, and each one that ended is told of, once.
    pub(super) fn follow_commands(&mut self, commands: &[Process], cx: &mut Context<Self>) {
        for (id, runner) in &self.runners {
            let awaits = commands.iter().any(|command| command.thread == *id);
            runner.update(cx, |runner, cx| runner.set_awaits_command(awaits, cx));
        }
        for command in commands.iter().filter(|command| command.notice) {
            self.tell_command_end(command, cx);
        }
    }

    /// Tells the agent that left `command` running that it ended: a bot with
    /// its batched updates, any other thread with a message from the app. Told
    /// first, then noted as told: a stop in between tells it twice, never not
    /// at all.
    fn tell_command_end(&mut self, command: &Process, cx: &mut Context<Self>) {
        let lines =
            ar_pty::log::tail(&processes::log_file(&command.id), tools::ENDED_LINES).map_or_default(|read| read.lines);
        let text = tools::ended(command, &lines);
        let card = MessageCard {
            title: format!("{} ended", command.label()),
            text: command.outcome().unwrap_or_default(),
            source: None,
        };
        if let Some(bot) = self.bots.iter().find(|bot| bot.thread == command.thread).cloned() {
            let notice = BotNotice {
                group: format!("command: {}", command.id),
                origin: Origin::App,
                card,
                kind: NoticeKind::Message(text),
            };
            self.queue_bot_notice(&bot.id, notice, cx);
        } else if let Some(runner) = self.command_runner(&command.thread, cx) {
            runner.update(cx, |runner, cx| runner.deliver_cards(text, Origin::App, vec![card], cx));
        } else {
            tracing::warn!(process = command.id, "Nobody to tell that a command ended: its thread is gone");
        }
        let told = ProcessAction::Told { id: command.id.clone(), run: command.run };
        if let Err(err) = data::database().apply(&Actor::App, &told) {
            tracing::error!("Could not note a command's end as told: {err}");
        }
    }

    /// The runner of thread `id`, loaded if it isn't; `None` when there's no such thread.
    fn command_runner(&mut self, id: &str, cx: &mut Context<Self>) -> Option<Entity<ThreadRunner>> {
        if let Some(runner) = self.runners.get(id) {
            return Some(runner.clone());
        }
        let no_repo = self.workspace.no_repo().to_path_buf();
        let repos = self.workspace.repos().iter().cloned().chain([no_repo]);
        let repo = repos.into_iter().find(|repo| self.workspace.thread(repo, id).is_some())?;
        self.load_runner(&repo, id, cx)
    }

    /// Carries out the process tool `tool` called by the agent of `thread`
    /// (acting as `role`), which works in `folder`.
    pub(crate) fn process_tool(
        thread: &str,
        folder: &Path,
        role: &Role,
        tool: &str,
        arguments: &serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let call = tools::parse(tool, arguments).map_err(|err| format!("{err:#}"))?;
        let actor = match role {
            Role::Bot { id } => Actor::Bot { id: id.clone() },
            _ => Actor::Agent { thread: thread.to_owned() },
        };
        let hub = data::hub(cx);
        let refused = |err: ar_data::Error| err.to_string();
        match call {
            Call::Start { command, folder: asked, name, env } => {
                let folder = tools::folder_of(asked.as_deref(), folder).map_err(|err| format!("{err:#}"))?;
                let action = ProcessAction::Start { thread: thread.to_owned(), command, folder, name, env };
                let applied = hub.apply(&actor, &action).map_err(refused)?;
                let id = applied
                    .changes
                    .changes
                    .iter()
                    .find(|change| change.kind == Process::KIND)
                    .map(|change| change.id.clone())
                    .ok_or("The process wasn't made")?;
                let process = hub.read(|read| processes::get(read, &id)).map_err(refused)?.ok_or("It's gone")?;
                Ok(tools::started(&process))
            }
            Call::List { all } => {
                let listed =
                    hub.read(|read| if all { processes::all(read) } else { processes::of_thread(read, thread) });
                Ok(tools::list(&listed.map_err(refused)?, now(), all))
            }
            Call::Logs { id, lines, cursor } => {
                let process = hub
                    .read(|read| processes::get(read, &id))
                    .map_err(refused)?
                    .ok_or_else(|| format!("There's no process {id}"))?;
                let log = processes::log_file(&id);
                let read = match cursor {
                    Some(cursor) => ar_pty::log::since(&log, cursor),
                    None => ar_pty::log::tail(&log, lines),
                }
                .map_err(|err| format!("Couldn't read {id}'s output: {err}"))?;
                Ok(tools::logs(&process, &read, now()))
            }
            Call::Stop { id } => {
                hub.apply(&actor, &ProcessAction::Stop { id: id.clone() }).map_err(refused)?;
                let grace = processes::GRACE.as_secs();
                Ok(format!(
                    "Stopping {id}: SIGTERM to it and what it started now, SIGKILL in {grace} seconds to what's left."
                ))
            }
        }
    }
}
