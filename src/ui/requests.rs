//! What a thread's agent waits on (its questions, a tool it asks to
//! run), asked of whom: a thread working for a bot asks the bot, as a message
//! in the bot's thread that wakes it; any other asks the operator. The bot
//! decides with the deciding thread tools (`thread_answer`, `thread_permit`),
//! carried out here, or asks the operator in its own thread first.
//!
//! The operator is never asked in a bot's thread. While a bot can't take a
//! request (its agent is off or gone), the request waits on the worker, the
//! bot's row says so, and it goes to the bot once it can
//! ([`WorkspaceView::route_waiting`]). A ticket whose bot is gone becomes the
//! operator's, and what its thread asks with it.

use gpui::{App, Context, Entity};

use super::workspace::WorkspaceView;
use crate::runner::ThreadRunner;
use ar_agents::decision::Decision;
use ar_agents::delivery::{BotNotice, NoticeKind, Origin, WorkerRequest};
use ar_agents::transcript::{Item, ToolStatus};
use ar_agents::{PermissionMode, PermissionRequest};
use ar_store::bots::Bot;
use ar_tasks::inbox::What;
use ar_tasks::participants::{self, AskedOf};
use ar_tasks::{Role, ThreadRef};
use ar_tools::threads as thread_tools;

/// Where a request of a thread's agent went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Routed {
    /// To its bot, in the bot's thread.
    Bot { thread: String },
    /// Nowhere yet: it waits on the worker until its bot (none when it's gone) can take it.
    Waits { bot: Option<String> },
    /// To the operator, whose thread it is.
    Operator,
    /// Its ticket was a gone bot's, and is the operator's now, who was asked as it changed hands.
    HandedOver,
}

impl WorkspaceView {
    /// The bot, by id, whose thread `thread` is, which the operator only
    /// reads; none for the operator's own, bots' own chats among them.
    pub(super) fn threads_bot(&self, thread: &ThreadRef, cx: &App) -> Option<String> {
        let home = self.bots.iter().chain(&self.deleted_bots).any(|bot| bot.thread == thread.id);
        let participants = self.thread_participants(&thread.repo, &thread.id, cx)?;
        participants::bot_of(participants, home).map(str::to_owned)
    }

    /// Sends `request`, new in `runner`'s thread `thread`, to whom it asks:
    /// its bot, when it works for one, else the operator.
    pub(super) fn route_request(
        &mut self,
        runner: &Entity<ThreadRunner>,
        thread: &ThreadRef,
        request: &PermissionRequest,
        cx: &mut Context<Self>,
    ) -> Routed {
        let asked = {
            let runner = runner.read(cx);
            participants::asked_of(runner.participants(), runner.bot.is_some())
        };
        let AskedOf::Bot(id) = asked else { return Routed::Operator };
        let Some(bot) = self.bots.iter().find(|bot| bot.id == id).cloned() else {
            self.take_over_from(&id, cx);
            if runner.read(cx).works_for().is_none() {
                return Routed::HandedOver;
            }
            tracing::warn!(thread = %thread.id, request = %request.id, bot = id, "The bot this thread asks is gone, and it works on no open ticket: its request waits");
            return Routed::Waits { bot: None };
        };
        if !self.bot_can_take(&bot) {
            tracing::info!(thread = %thread.id, request = %request.id, bot = %bot.id, "The bot's agent isn't available: what its thread asks waits for it");
            return Routed::Waits { bot: Some(bot.id) };
        }
        let title = self.workspace.thread(&thread.repo, &thread.id).map_or_default(|meta| meta.title.clone());
        let task = self.tasks.tasks().worked_by(thread).map(|task| format!("{} ({})", task.known_key(), task.title));
        let text = thread_tools::forwarded(&thread.id, &title, task.as_deref(), request);
        let body = format!("{}\n\n{}", request.summary, ar_agents::decision::describe(request));
        let card = self.thread_card(thread, body);
        let group = self.notice_group(thread);
        let transcript = &runner.read(cx).transcript;
        let pending = transcript
            .items
            .iter()
            .rposition(|item| {
                matches!(
                    item,
                    Item::Tool(tool) if matches!(&tool.status, ToolStatus::Asking(ask) if ask.id == request.id)
                )
            })
            .map(|index| WorkerRequest {
                thread: thread.id.clone(),
                index: transcript.offset + index,
                id: request.id.clone(),
            });
        self.queue_bot_notice(
            &bot.id,
            BotNotice { group, origin: Origin::Worker, card, kind: NoticeKind::Request { text, pending } },
            cx,
        );
        runner.update(cx, |runner, cx| runner.route(request.id.clone(), cx));
        tracing::info!(thread = %thread.id, request = %request.id, bot = %bot.id, "Asked the bot what its thread asks");
        Routed::Bot { thread: bot.thread }
    }

    /// The agent `bot`'s thread is on, which goes on being the one from before
    /// until it's written to once.
    fn runs_on(&self, bot: &Bot) -> ar_agents::AgentKind {
        let home = self.bot_store.home(&bot.id);
        self.workspace.thread(&home, &bot.thread).map_or(bot.agent, |meta| meta.agent)
    }

    /// Whether `bot` can take what its threads ask: its agent is available, or
    /// who takes over from it may go on by itself.
    pub(super) fn bot_can_take(&self, bot: &Bot) -> bool {
        let runs_on = self.runs_on(bot);
        let agents = self.enabled_agents();
        if crate::agents::bots_successor(runs_on, agents).is_some() {
            return crate::data::settings().read(|settings| settings.permission_mode) == PermissionMode::FullAccess;
        }
        agents.iter().any(|agent| agent.kind == runs_on)
    }

    /// Why `bot` can't take what its threads ask, and which tickets wait on
    /// it for that; none while it can, or nothing waits.
    pub(super) fn bot_unavailable(&self, bot: &Bot, cx: &App) -> Option<String> {
        if self.bot_can_take(bot) {
            return None;
        }
        let mut waiting: Vec<(u64, String)> = self
            .runners
            .values()
            .map(|runner| runner.read(cx))
            .filter(|runner| runner.works_for() == Some(bot.id.as_str()) && !runner.unrouted().is_empty())
            .map(|runner| {
                let thread = ThreadRef { repo: runner.cwd().into(), id: runner.id().into() };
                match self.tasks.tasks().worked_by(&thread) {
                    Some(task) => (task.id.0, task.key()),
                    None => (u64::MAX, self.thread_name(&thread)),
                }
            })
            .collect();
        waiting.sort();
        waiting.dedup();
        let runs_on = self.runs_on(bot);
        let installed = self.agent_installed(runs_on);
        let waiting: Vec<String> = waiting.into_iter().map(|(_, name)| name).collect();
        unavailable_line(&bot.name, runs_on.name(), installed, &waiting)
    }

    /// Tells the operator that `bot` can't take what its threads ask, once
    /// until it can again: an entry of the inbox, which opens the bot's chat, where
    /// its agent can be turned on or another picked.
    pub(super) fn tell_unavailable(&mut self, bot: &str, cx: &mut Context<Self>) {
        let Some(bot) = self.bots.iter().find(|known| known.id == bot).cloned() else { return };
        if let Some(why) = self.bot_unavailable(&bot, cx)
            && self.unavailable_told.insert(bot.id.clone())
        {
            self.tell_of_bot(&bot, What::Unavailable, why, cx);
        }
        cx.notify();
    }

    /// Routes again what bots couldn't take, now that the agents or the bots
    /// changed, or the app started.
    pub(super) fn route_waiting(&mut self, cx: &mut Context<Self>) {
        let able: Vec<String> =
            self.bots.iter().filter(|bot| self.bot_can_take(bot)).map(|bot| bot.id.clone()).collect();
        self.unavailable_told.retain(|bot| !able.contains(bot));
        self.settle_available(&able, cx);
        let waiting: Vec<_> = self
            .runners
            .values()
            .filter(|runner| runner.read(cx).works_for().is_some_and(|bot| able.iter().any(|id| id == bot)))
            .map(|runner| (runner.clone(), runner.read(cx).unrouted()))
            .collect();
        for (runner, requests) in waiting {
            let thread = ThreadRef { repo: runner.read(cx).cwd().into(), id: runner.read(cx).id().into() };
            for request in requests {
                self.route_request(&runner, &thread, &request, cx);
            }
        }
    }

    /// Hands over the open tickets of bots that are gone, as deleting a bot does.
    pub(super) fn take_over_from_gone_bots(&mut self, cx: &mut Context<Self>) {
        // Read now: a list that couldn't be read is not a list of no bots.
        let bots = match crate::data::database().read(ar_store::bots::all) {
            Ok(bots) => ar_store::bots::in_use(&bots),
            Err(err) => return tracing::error!("Could not read the bots: {err}"),
        };
        for id in self.tasks.tasks().assigned_bots() {
            if !bots.iter().any(|bot| bot.id == id) {
                self.take_over_from(&id, cx);
            }
        }
    }

    /// Hands over the open tickets of bot `id`, which is gone: to the
    /// operator those with an agent, with what their threads ask.
    fn take_over_from(&mut self, id: &str, cx: &mut Context<Self>) {
        for op in self.tasks.tasks().unassigning_bot(id) {
            tracing::info!(bot = id, ?op, "Handing over a gone bot's ticket");
            if let Err(err) = self.apply_task(&Role::App, op, cx) {
                tracing::error!("Could not unassign a task of {id}: {err}");
            }
        }
    }

    /// The role the agent of `caller` acts in: its bot's, for a bot's thread.
    pub(super) fn caller_role(&self, caller: &ThreadRef) -> Role {
        match self.bot_of_thread(&caller.id) {
            Some(bot) => Role::Bot { id: bot.id.clone() },
            None => Role::Agent { thread: caller.clone() },
        }
    }

    /// Decides `request` of thread `id` for the agent of `caller`, with
    /// `note` passed on to that thread's agent: refused unless `caller` may
    /// reach the thread and decide for it, and the request still waits.
    pub(super) fn decide_request(
        &mut self,
        caller: &ThreadRef,
        id: &str,
        request: &str,
        decision: &Decision,
        note: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let target = self.reachable_thread(caller, id)?;
        let runner = self.load_runner(&target.repo, &target.id, cx).ok_or(format!("Thread {id} isn't there"))?;
        let role = self.caller_role(caller);
        let history = self.tasks.tasks().executed_by(&target).map_or_default(|task| self.tasks.history(task.id));
        if !participants::may_decide(&role, runner.read(cx).participants(), &history) {
            return Err(format!(
                "Thread {id} doesn't work for you: only its bot, or the agent coordinating operator-owned work, decides what it asks"
            ));
        }
        runner.update(cx, |runner, cx| runner.decide(request, decision, cx))?;
        if let Some(note) = note.map(str::trim).filter(|note| !note.is_empty()) {
            let from = match &role {
                Role::Bot { id, .. } => {
                    self.bots.iter().find(|bot| bot.id == *id).map_or_else(|| id.clone(), |bot| bot.name.clone())
                }
                _ => self.thread_name(caller),
            };
            let text = format!("From {from}, which decided your request {request}: {note}");
            let card = self.thread_card(caller, note.to_owned());
            self.deliver_thread_message(caller, &target, &runner, text, card, cx);
        }
        tracing::info!(thread = %target.id, request, by = %caller.id, "Decided what the thread asked");
        let done = match decision {
            Decision::Answers(_) => "Answered",
            Decision::Permit { allow: true } => "Allowed",
            Decision::Permit { allow: false } => "Denied",
        };
        Ok(format!("{done}: request {request} of thread {id}. Its agent carries on."))
    }
}

/// What `name` asks the operator in `request`, as its row's tooltip says it.
pub(super) fn asks_line(name: &str, request: &PermissionRequest) -> String {
    match &request.prompt {
        Some(ar_agents::Prompt::Questions { questions }) => {
            let first = questions.first().map_or(request.summary.trim(), |question| question.question.trim());
            match questions.len() {
                0 | 1 => format!("{name} asks: {first}"),
                n => format!("{name} asks: {first} (and {} more)", n - 1),
            }
        }
        None => match request.summary.trim() {
            "" => format!("{name} asks to use {}", request.tool),
            summary => format!("{name} asks to use {}: {summary}", request.tool),
        },
    }
}

/// That bot `name` can't take what `waiting` (tickets, by key) ask, since it's
/// still on `agent`, `installed` or not, until it's written to; none when nothing waits.
fn unavailable_line(name: &str, agent: &str, installed: bool, waiting: &[String]) -> Option<String> {
    let why = if installed { "doesn't run bots now" } else { "isn't installed" };
    let waits = match waiting {
        [] => return None,
        [one] => format!("{one} waits"),
        [one, two] => format!("{one} and {two} wait"),
        [one, rest @ ..] => format!("{one} and {} more wait", rest.len()),
    };
    Some(format!("{agent} {why}: {waits} on {name}"))
}

#[cfg(test)]
mod tests {
    use ar_agents::{Choice, Prompt, Question, ToolKind};

    use super::*;

    fn request(prompt: Option<Prompt>, summary: &str) -> PermissionRequest {
        PermissionRequest {
            id: "r1".into(),
            tool_call_id: None,
            tool: "Bash".into(),
            kind: ToolKind::Run,
            summary: summary.into(),
            input: String::new(),
            always: None,
            prompt,
        }
    }

    fn question(text: &str) -> Question {
        let options = vec![Choice { label: "Yes".into(), description: String::new() }];
        Question { question: text.into(), header: String::new(), options, multiple: false }
    }

    #[test]
    fn a_bot_that_cant_take_requests_says_why_and_what_waits() {
        let line = |installed, keys: &[&str]| {
            let keys: Vec<String> = keys.iter().map(|&key| key.to_owned()).collect();
            unavailable_line("Hubie", "Codex", installed, &keys)
        };
        assert_eq!(line(true, &[]), None);
        assert_eq!(line(true, &["AH-12"]).unwrap(), "Codex doesn't run bots now: AH-12 waits on Hubie");
        assert_eq!(line(false, &["AH-12", "AH-13"]).unwrap(), "Codex isn't installed: AH-12 and AH-13 wait on Hubie");
        assert_eq!(
            line(true, &["AH-1", "AH-2", "AH-3"]).unwrap(),
            "Codex doesn't run bots now: AH-1 and 2 more wait on Hubie"
        );
    }

    #[test]
    fn what_a_bot_asks_the_operator_says_what_it_is() {
        let asks = request(Some(Prompt::Questions { questions: vec![question("Keep connectors?")] }), "");
        assert_eq!(asks_line("Hubie", &asks), "Hubie asks: Keep connectors?");
        let two = Prompt::Questions { questions: vec![question("Keep connectors?"), question("Which port?")] };
        assert_eq!(asks_line("Hubie", &request(Some(two), "")), "Hubie asks: Keep connectors? (and 1 more)");
        assert_eq!(asks_line("Hubie", &request(None, "cargo test")), "Hubie asks to use Bash: cargo test");
    }
}
