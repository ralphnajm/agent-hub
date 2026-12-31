//! Tasks at work: changes to tasks and what follows on their threads, the
//! threads' states moving their tasks, and starting tasks in threads.
//!
//! The rules live in `ar_tasks::sync`; this carries them out on the
//! workspace's thread runners.

use ar_tasks::hosted::files::readable;
use std::path::{Path, PathBuf};

use gpui::{Context, Entity};

use super::workspace::WorkspaceView;
use crate::clock::{now, now_millis};
use crate::runner::{ThreadInit, ThreadRunner};
use crate::tasks::TaskError;
use crate::usage::clock_time;
use ar_agents::delivery::{BotNotice, LimitOffer, MessageCard, NoticeKind, Origin, PauseNotice};
use ar_agents::{AgentKind, DetectedAgent};
use ar_store::threads::new_thread_id;
use ar_tasks::bot_posts::{BotPost, ReplyState};
use ar_tasks::events::InThread;
use ar_tasks::inbox::What;
use ar_tasks::sync::{self, Effect, ThreadEvent};
use ar_tasks::{
    Actor, AgentChange, Applied, FileStore, Op, PullRequestId, Role, Status, TaskId, ThreadRef,
    participants::task_party,
};
use ar_tools::ask_user;
use ar_tools::tasks::{self as task_tools, Call};

/// A usage limit pausing a thread ([`WorkspaceView::limit_pause`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LimitPause {
    /// Why, such as "Claude hit its 5-hour limit (resets 14:30)".
    pub reason: String,
    /// What the thread could go on with, if something has room.
    pub to: Option<ar_tasks::routing::Vendor>,
}

impl WorkspaceView {
    /// Applies `op` to the tasks for `role`, then what follows on threads.
    /// Moving an agent's task into development is refused here, before it
    /// changes anything, when its agent couldn't start on it.
    pub(crate) fn apply_task(&mut self, role: &Role, mut op: Op, cx: &mut Context<Self>) -> Result<Applied, TaskError> {
        let starts_watching =
            matches!(&op, Op::Create(new) if new.watch) || matches!(op, Op::SetWatch { watch: true, .. });
        if starts_watching
            && let Role::Agent { thread } = role
            && self.is_user_chat(thread, cx)
        {
            return Err(TaskError::Refused("Task watching is available in task threads and bots".into()));
        }
        if let Op::SetStatus { id, status: Status::InDevelopment, .. } = &op {
            self.check_start(*id, cx).map_err(TaskError::Refused)?;
        }
        if let Op::SetStatus { id, status: Status::Planning, .. } = &op
            && !matches!(role, Role::App)
        {
            self.check_plan(*id, cx).map_err(TaskError::Refused)?;
        }
        let picked_up = if let Op::PickUp { thread, reported_model, .. } = &mut op {
            let runner = self.runners.get(&thread.id).cloned();
            *reported_model = runner.as_ref().and_then(|runner| runner.read(cx).reported_model());
            runner
        } else {
            None
        };
        let applied = self.tasks.apply(role, op)?;
        self.applied_task(&applied, cx);
        if let Some(runner) = picked_up
            && applied
                .entries
                .iter()
                .any(|(_, entry)| matches!(entry.change, ar_tasks::history::Change::Started { .. }))
        {
            runner.update(cx, |runner, cx| runner.begin_routing_turn(true, cx));
        }
        Ok(applied)
    }

    /// What follows a change to the tasks made here: the views and the threads.
    pub(crate) fn applied_task(&mut self, applied: &Applied, cx: &mut Context<Self>) {
        let effects = sync::effects(self.tasks.tasks(), applied);
        self.tasks_followed(cx);
        self.run_effects(effects, cx);
    }

    /// The tasks changed, here or (heard through the live query) elsewhere: the views follow.
    pub(crate) fn tasks_followed(&mut self, cx: &mut Context<Self>) {
        self.drop_gone(cx);
        self.follow_task_parties(cx);
        self.tasks_changed(cx);
        self.notify_bot_assignments(cx);
        // An entry about a ticket that wasn't known here yet is told now.
        self.inbox_changed(cx);
        cx.notify();
    }

    /// Moves the task of `runner`'s thread as `event` says.
    pub(crate) fn thread_event(&mut self, runner: &Entity<ThreadRunner>, event: &ThreadEvent, cx: &mut Context<Self>) {
        let thread = {
            let runner = runner.read(cx);
            ThreadRef { repo: runner.cwd().to_path_buf(), id: runner.id().to_owned() }
        };
        // Before its ticket follows, which says whether the turn's end is the ticket's news.
        self.tell_replied(&thread, event, cx);
        self.follow_thread(&thread, event, cx);
    }

    /// Moves the task of `thread` as `event` says.
    pub(crate) fn follow_thread(&mut self, thread: &ThreadRef, event: &ThreadEvent, cx: &mut Context<Self>) {
        // The agent answering the operator's comment on its task in review leaves it there.
        let answering = match event {
            ThreadEvent::Running => self.answering_comments.remove(&thread.id),
            // Unless the comment goes next.
            ThreadEvent::TurnEnded { more_waiting: false, .. } | ThreadEvent::Failed { .. } => {
                self.answering_comments.remove(&thread.id);
                false
            }
            _ => false,
        };
        let event = if answering { &ThreadEvent::Corresponding } else { event };
        // That of a ticket's agent is among the effects.
        if let ThreadEvent::Failed { error } = event {
            self.tell_chat_failed(thread, error.clone(), cx);
        }
        if matches!(event, ThreadEvent::Running | ThreadEvent::Corresponding) {
            self.agent_goes_on(thread, cx);
        }
        let mut effects = sync::thread_notices(self.tasks.tasks(), thread, event, |recipient| {
            self.worker_completed(thread, cx)
                || match recipient {
                    Actor::Bot { id } => {
                        self.bots.iter().any(|bot| bot.id == *id && self.last_bot_stop(thread, &bot.thread, cx))
                    }
                    _ => false,
                }
        });
        // A turn's end reaches a bot once: as the reply it waits for, else as what its
        // ticket says of it, else as what it watches the thread for.
        let reported: Vec<String> = effects.iter().filter_map(|effect| self.told_bot(effect)).collect();
        let replied_to = self.fire_watches(thread, event, &reported, cx);
        effects.retain(|effect| self.told_bot(effect).is_none_or(|bot| !replied_to.contains(&bot)));
        for op in sync::on_thread(self.tasks.tasks(), thread, event) {
            match self.tasks.apply(&Role::App, op) {
                Ok(applied) => {
                    effects.extend(sync::effects(self.tasks.tasks(), &applied));
                }
                Err(err) => tracing::warn!("Couldn't follow thread {} in its task: {err}", thread.id),
            }
        }
        match event {
            ThreadEvent::TurnEnded { .. } => self.thread_happened(thread, InThread::Finished, cx),
            ThreadEvent::Failed { error } => self.thread_happened(thread, InThread::Failed(error), cx),
            ThreadEvent::Paused { .. } => self.thread_happened(thread, InThread::Paused, cx),
            // Its agent's process ended mid-turn, which left its error; a turn someone stopped didn't fail.
            ThreadEvent::Interrupted => {
                if let Some(error) = self.ended_in_error(thread, cx) {
                    self.thread_happened(thread, InThread::Failed(&error), cx);
                    match self.told_ticket(thread).map(|task| (task.id, task.works_for().actor())) {
                        Some((task, None | Some(Actor::Operator))) => {
                            self.tell_of_agent(task, thread, What::Failed, error, cx);
                        }
                        _ => self.tell_chat_failed(thread, error, cx),
                    }
                }
            }
            ThreadEvent::Running | ThreadEvent::Corresponding | ThreadEvent::MarkedDone => {}
        }
        self.tasks_changed(cx);
        self.run_effects(effects, cx);
        cx.notify();
    }

    /// The thread of the bot `effect`, a notice of a turn's end, tells.
    fn told_bot(&self, effect: &Effect) -> Option<String> {
        let (Effect::Notify { to: Actor::Bot { id }, .. } | Effect::Stalled { to: Actor::Bot { id }, .. }) = effect
        else {
            return None;
        };
        self.bots.iter().find(|bot| bot.id == *id).map(|bot| bot.thread.clone())
    }

    fn follow_task_parties(&mut self, cx: &mut Context<Self>) {
        let runners: Vec<_> = self.runners.values().cloned().collect();
        for runner in runners {
            self.follow_task_party(&runner, cx);
        }
        self.leave_bots_threads(cx);
    }

    pub(super) fn follow_task_party(&mut self, runner: &Entity<ThreadRunner>, cx: &mut Context<Self>) {
        let thread = {
            let runner = runner.read(cx);
            ThreadRef { repo: runner.cwd().into(), id: runner.id().into() }
        };
        let party = self.tasks.tasks().worked_by(&thread).map(|task| task_party(&task.works_for()));
        let ticket = self.tasks.tasks().ticket_of(&thread).map(ar_tasks::Task::key);
        runner.update(cx, |runner, _| runner.set_ticket(ticket));
        for request in runner.update(cx, |runner, cx| runner.set_task_party(party, cx)) {
            self.tell_request(runner, &thread, &request, cx);
        }
    }

    fn run_effects(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                Effect::StopTurn(thread) => {
                    if let Some(runner) = self.runners.get(&thread.id).cloned() {
                        runner.update(cx, ThreadRunner::stop);
                    } else if let Some(mut meta) = self.workspace.thread(&thread.repo, &thread.id).cloned()
                        && meta.resume_on_start
                    {
                        meta.resume_on_start = false;
                        self.apply_thread(&ar_store::thread_data::ThreadAction::Save {
                            repo: thread.repo.clone(),
                            meta: meta.clone(),
                        });
                        self.workspace.save_thread(&thread.repo, meta);
                    }
                }
                Effect::MarkThreadDone(thread) => match self.runners.get(&thread.id).cloned() {
                    Some(runner) => runner.update(cx, ThreadRunner::mark_done),
                    None => self.mark_meta_done(&thread.repo, &thread.id),
                },
                // Agents open the task's files by their paths.
                Effect::Deliver { task, thread, text } => {
                    let text = self.agent_text(task, &text);
                    self.deliver(&thread, task, text, cx);
                }
                // Known before the message goes, so the turn it starts is taken as an answer.
                Effect::AnswerComment { task, thread, text } => {
                    let text = self.agent_text(task, &text);
                    self.answering_comments.insert(thread.id.clone());
                    self.deliver(&thread, task, text, cx);
                }
                Effect::Notify { task, to: Actor::Agent { thread }, text } => {
                    if !self.is_user_chat(&thread, cx) {
                        let text = self.agent_text(task, &text);
                        self.deliver(&thread, task, text, cx);
                    }
                }
                Effect::Notify { task, to: Actor::Bot { id }, text }
                | Effect::Stalled { task, to: Actor::Bot { id }, text, .. } => {
                    let card = self.task_card(task, text.clone());
                    self.queue_bot_notice(
                        &id,
                        BotNotice {
                            group: self.tasks.tasks().known_key(task),
                            origin: Origin::Task,
                            card,
                            kind: NoticeKind::Message(text),
                        },
                        cx,
                    );
                }
                Effect::BotComment { task, id, text } => {
                    let text = self.agent_text(task, &text);
                    let card = self.task_card(task, text);
                    self.queue_bot_notice(
                        &id,
                        BotNotice {
                            group: self.tasks.tasks().known_key(task),
                            origin: Origin::Task,
                            card,
                            kind: NoticeKind::Comment,
                        },
                        cx,
                    );
                }
                Effect::BotStatus { task, id, from, to } => {
                    let group = self.tasks.tasks().known_key(task);
                    // Routine status changes only update a batch that already had news for this ticket.
                    if !matches!(to, Status::Blocked | Status::InReview | Status::Done | Status::Cancelled)
                        && !self
                            .bots
                            .iter()
                            .find(|bot| bot.id == id)
                            .and_then(|bot| self.runners.get(&bot.thread))
                            .is_some_and(|runner| runner.read(cx).has_bot_status(&group))
                    {
                        continue;
                    }
                    let card = self.task_card(task, String::new());
                    let outcome = matches!(to, Status::InReview | Status::Done)
                        .then(|| self.tasks.tasks().get(task).and_then(|task| task.outcome.clone()))
                        .flatten()
                        .map(|text| self.agent_text(task, &text));
                    // Its agent has no request_review: the bot opens the review of its work.
                    let worked = to == Status::InReview
                        && self.tasks.tasks().get(task).is_some_and(|task| task.threads.executing.is_some());
                    let outcome = if worked {
                        let hint = format!(
                            "Open its pull request with pull_request_open (ticket {group}) when it should be reviewed."
                        );
                        Some(outcome.map_or(hint.clone(), |outcome| format!("{outcome}\n\n{hint}")))
                    } else {
                        outcome
                    };
                    let path = vec![from.label().to_lowercase(), to.label().to_lowercase()];
                    self.queue_bot_notice(
                        &id,
                        BotNotice { group, origin: Origin::Task, card, kind: NoticeKind::Status { path, outcome } },
                        cx,
                    );
                }
                Effect::Notify { to, text, .. } => tracing::info!("For {to:?}: {text}"),
                Effect::ReviewDeliver { .. }
                | Effect::ReviewDeliverQuiet { .. }
                | Effect::ReviewRound { .. }
                | Effect::ReviewBatch { .. } => {}
                Effect::ReviewNotify { review, to: Actor::Agent { thread }, text } => {
                    if !self.is_user_chat(&thread, cx) {
                        let text = self.review_paths(review, &text);
                        self.deliver_review(&thread, review, text, cx);
                    }
                }
                Effect::ReviewNotify { review, to: Actor::Bot { id }, text } => {
                    let text = self.review_paths(review, &text);
                    let card = self.review_card(review, text.clone());
                    let group = self
                        .tasks
                        .tasks()
                        .review(review)
                        .and_then(ar_tasks::PullRequest::ticket)
                        .map_or_else(|| review.to_string(), |task| self.tasks.tasks().known_key(task));
                    self.queue_bot_notice(
                        &id,
                        BotNotice { group, origin: Origin::Task, card, kind: NoticeKind::Message(text) },
                        cx,
                    );
                }
                Effect::NotifyPause { task, thread, to, since } => {
                    let runner = match to {
                        Actor::Bot { id } => {
                            self.bots.iter().find(|bot| bot.id == id).cloned().map(|bot| self.bot_runner(&bot, cx))
                        }
                        Actor::Agent { thread } if !self.is_user_chat(&thread, cx) => {
                            self.load_runner(&thread.repo, &thread.id, cx)
                        }
                        _ => None,
                    };
                    if let Some(runner) = runner {
                        let card = self.task_card(task, String::new());
                        let label = self.tasks.tasks().get(task).map_or_else(
                            || task.to_string(),
                            |task| format!("{} ({})", task.known_key(), task.told_title()),
                        );
                        let offer = self.limit_offer_notice(&thread, cx);
                        let notice = PauseNotice { origin: Origin::Task, thread: thread.id, since, label, card, offer };
                        let group = self.tasks.tasks().known_key(task);
                        runner.update(cx, |runner, cx| runner.queue_pause_notice(group, notice, cx));
                    }
                }
                Effect::ReviewNotify { to, text, .. } => tracing::info!("For {to:?}: {text}"),
                Effect::Stalled { task, thread, .. } => self.tell_stopped(task, &thread, cx),
                Effect::AgentFailed { task, thread, error } => {
                    self.tell_of_agent(task, &thread, What::Failed, error, cx);
                }
                // The move into Planning was checked: its planner starts on it.
                Effect::Plan(id) => {
                    if let Err(err) = self.start_planner(id, cx) {
                        tracing::warn!("Couldn't start the planner of {id}: {err}");
                    }
                }
                // The move into development was checked: its agent starts on it.
                Effect::Start(id) => {
                    if let Err(err) = self.start_task(&Role::App, id, None, cx) {
                        tracing::warn!("Couldn't start {id}: {err}");
                    }
                }
            }
        }
    }

    pub(super) fn is_user_chat(&self, thread: &ThreadRef, cx: &gpui::App) -> bool {
        let participants = self
            .runners
            .get(&thread.id)
            .map(|runner| runner.read(cx).participants())
            .or_else(|| self.workspace.thread(&thread.repo, &thread.id).map(|meta| &meta.participants));
        participants.is_some_and(|participants| self.user_chats().contains(&thread.id, participants))
    }

    pub(super) fn queue_bot_notice(&mut self, id: &str, notice: BotNotice, cx: &mut Context<Self>) {
        if let Some(bot) = self.bots.iter().find(|bot| bot.id == id).cloned() {
            let runner = self.bot_runner(&bot, cx);
            runner.update(cx, |runner, cx| runner.queue_bot_notice(notice, cx));
        }
    }

    /// Sends `text` to the agent of `thread`, as soon as it can take it.
    pub(super) fn deliver(&mut self, thread: &ThreadRef, task: TaskId, text: String, cx: &mut Context<Self>) {
        if let Some(runner) = self.load_runner(&thread.repo, &thread.id, cx) {
            let card = self.task_card(task, text.clone());
            runner.update(cx, |runner, cx| runner.deliver_cards(text, Origin::Task, vec![card], cx));
        } else {
            tracing::warn!("Couldn't reach thread {}: it isn't there", thread.id);
        }
    }

    pub(super) fn receive_review_feedback(
        &mut self,
        incoming: &[ar_tasks::review_delivery::Incoming],
        cx: &mut Context<Self>,
    ) {
        for delivery in incoming {
            let mut delivery = delivery.clone();
            delivery.feedback.text = self.review_paths(delivery.feedback.review, &delivery.feedback.text);
            let feedback = &delivery.feedback;
            let thread = &feedback.thread;
            let runner = self.load_runner(&thread.repo, &thread.id, cx).or_else(|| {
                if feedback.kind != ar_tasks::review_delivery::Kind::Round {
                    return None;
                }
                let review = self.tasks.tasks().review(feedback.review)?;
                // A previous attempt may already have created its replacement.
                let requester = review.requester.clone();
                requester
                    .and_then(|to| self.load_runner(&to.repo, &to.id, cx))
                    .or_else(|| self.merging_thread(feedback.review, cx))
            });
            let result = if let Some(runner) = runner {
                let card = self.review_card(feedback.review, feedback.text.clone());
                runner.update(cx, |runner, cx| runner.accept_review_feedback(&delivery, card, cx))
            } else {
                tracing::warn!(thread = thread.id, review = %feedback.review, "Review author has no thread to receive feedback");
                let action = ar_tasks::review_delivery::Take { id: &delivery.id, queue: None };
                crate::data::database().apply(&ar_data::Actor::App, &action).map(|_| ())
            };
            if let Err(err) = result
                && !matches!(err, ar_data::Error::Refused(ar_data::Refused::NotFound(_)))
            {
                tracing::warn!(thread = thread.id, delivery = delivery.id, "Couldn't queue review feedback: {err}");
            }
        }
    }

    /// Has the user's replies among `posts`, which wait in the inbox, go to the bots they're for, or the chats
    /// whose agents asked. A deleted bot's stay until it's back.
    pub(super) fn deliver_inbox_replies(&mut self, posts: &[BotPost], cx: &mut Context<Self>) {
        for post in posts {
            let runner = if let Some(thread) = &post.thread {
                // Where the chat is now: a restored backup files those without a repo elsewhere.
                self.entry_thread(&thread.id, cx).and_then(|chat| self.load_runner(&chat.repo, &chat.id, cx))
            } else {
                let bot = self.bots.iter().find(|bot| bot.id == post.bot).cloned();
                bot.map(|bot| self.bot_runner(&bot, cx))
            };
            let Some(runner) = runner else { continue };
            for reply in post.replies.iter().filter(|reply| reply.state == Some(ReplyState::Sent)) {
                let taken = runner.update(cx, |runner, cx| match post.thread {
                    Some(_) => runner.accept_answer(post, reply.n, cx),
                    None => runner.accept_inbox_reply(post, reply.n, cx),
                });
                if let Err(err) = taken
                    && !matches!(err, ar_data::Error::Refused(ar_data::Refused::NotFound(_)))
                {
                    tracing::warn!(post = %post.id, "Couldn't pass on a reply from the inbox: {err}");
                }
            }
        }
    }

    /// `text` of ticket `task` with its files linked by their paths, which agents open them by.
    fn agent_text(&self, task: TaskId, text: &str) -> String {
        let store = FileStore::app();
        readable(text, &store.task_dir(task), &store, self.tasks.tasks().hosted_files())
    }

    /// `text` about review `id` with its files linked by their paths, which agents open them by.
    fn review_paths(&self, id: PullRequestId, text: &str) -> String {
        let store = FileStore::app();
        match self.tasks.tasks().review(id) {
            Some(review) => readable(text, &store.review_home(review), &store, self.tasks.tasks().hosted_files()),
            None => text.to_owned(),
        }
    }

    /// Sends `text` about review `review` to the agent of `thread`, as soon
    /// as it can take it; to a new thread that merges its work, when that's
    /// what it waits for and `thread` is gone.
    pub(super) fn deliver_review(
        &mut self,
        thread: &ThreadRef,
        review: PullRequestId,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let runner = self.load_runner(&thread.repo, &thread.id, cx).or_else(|| self.merging_thread(review, cx));
        if let Some(runner) = runner {
            let card = self.review_card(review, text.clone());
            runner.update(cx, |runner, cx| runner.deliver_cards(text, Origin::Task, vec![card], cx));
        } else {
            tracing::warn!("Couldn't reach thread {}: it isn't there", thread.id);
        }
    }

    /// A new thread to merge the work of review `id`, when it waits to be
    /// merged and the thread that asked for it is gone: its ticket's agent
    /// (or else the default model), in the
    /// review's repo. It's the
    /// review's requester from then on, and works for whom its ticket does.
    fn merging_thread(&mut self, id: PullRequestId, cx: &mut Context<Self>) -> Option<Entity<ThreadRunner>> {
        let tasks = self.tasks.tasks();
        let review = tasks.review(id)?;
        if !review.awaits_agent_merge() {
            return None;
        }
        let repo = review.repo.clone().filter(|repo| self.workspace.repos().contains(repo))?;
        let ticket = review.ticket().and_then(|ticket| tasks.get(ticket));
        let spec = ticket
            .and_then(|ticket| self.taking(ticket.agent.clone()?, ticket.strongest, cx).ok())
            .filter(|spec| self.agents.iter().any(|agent| agent.kind == spec.kind));
        let default = || crate::agents::default_ticket_spec(false, &self.agents, self.hub_models(cx));
        let ar_tasks::AgentSpec { kind, model, effort } = spec.unwrap_or_else(default);
        let thread = ThreadRef { repo: repo.clone(), id: new_thread_id(now_millis()) };
        let runner = self.add_runner(&repo, ThreadInit::new(thread.id.clone()), cx);
        // In the repo's folder, where the base branch is checked out.
        runner.update(cx, |runner, _| {
            runner.choose(kind, model, effort);
            runner.in_worktree = false;
        });
        if let Err(err) = self.apply_task(&Role::App, Op::ReviewRequester { id, thread }, cx) {
            tracing::warn!("Couldn't give pull request {id} its merging thread: {err}");
        }
        Some(runner)
    }

    /// The card a message about review `id` shows as in its thread.
    pub(super) fn review_card(&self, id: PullRequestId, text: String) -> MessageCard {
        let review = self.tasks.tasks().review(id);
        let title = review
            .map_or_else(|| format!("Pull request {id}"), |review| format!("Pull request {id} · {}", review.title));
        MessageCard { title, text, source: None }
    }

    pub(super) fn task_card(&self, id: TaskId, text: String) -> MessageCard {
        let task = self.tasks.tasks().get_including_deleted(id);
        let title = task.map_or_else(|| id.to_string(), |task| format!("{} · {}", task.key(), task.title));
        let source =
            task.and_then(|task| task.threads.executing.as_ref()).and_then(|thread| self.message_source(thread));
        MessageCard { title, text, source }
    }

    /// Checks that a task's agent is enabled and its repo is open before
    /// moving it into development.
    fn check_start(&self, id: TaskId, cx: &gpui::App) -> Result<(), String> {
        let Some(task) = self.tasks.tasks().get(id) else { return Ok(()) };
        // One worked on elsewhere only changes status.
        if task.status == Status::InDevelopment || task.no_agent_starts().is_some() {
            return Ok(());
        }
        self.ticket_runs_on(task, cx)?;
        check_repo(task, self.workspace.repos())
    }

    /// The agent, model and effort `task` would start on now, or why it can't.
    pub(super) fn ticket_runs_on(&self, task: &ar_tasks::Task, cx: &gpui::App) -> Result<ar_tasks::AgentSpec, String> {
        let spec = self.taking(self.assignment(task, cx), task.strongest, cx)?;
        if !self.agents.iter().any(|agent| agent.kind == spec.kind) {
            return Err(format!("{} isn't one of your agents", spec.kind.name()));
        }
        let model = crate::agents::ticket_model(&spec, task.strongest, self.catalog.read(cx).models_of(spec.kind));
        Ok(ar_tasks::AgentSpec { model, ..spec })
    }

    /// What `task` starts on: its own agent and model, else the default.
    fn assignment(&self, task: &ar_tasks::Task, cx: &gpui::App) -> ar_tasks::AgentSpec {
        let default = || crate::agents::default_ticket_spec(task.strongest, &self.agents, self.hub_models(cx));
        task.agent.clone().unwrap_or_else(default)
    }

    /// The models Agent Hub's own agent lists.
    fn hub_models<'a>(&self, cx: &'a gpui::App) -> &'a [ar_agents::ModelOption] {
        self.catalog.read(cx).models_of(AgentKind::Hub)
    }

    /// The agent a ticket that names `spec` starts on: that one, or who takes
    /// over from it while it isn't offered, on the same provider's nearest
    /// model, the `strongest` when the ticket asks for it. Fails while that
    /// provider isn't signed in.
    fn taking(
        &self,
        spec: ar_tasks::AgentSpec,
        strongest: bool,
        cx: &gpui::App,
    ) -> Result<ar_tasks::AgentSpec, String> {
        taking(spec, strongest, &self.agents, self.hub_models(cx))
    }

    /// The agent `thread`, paused at its agent's usage limit, could go on
    /// with, for a notice of the pause.
    pub(super) fn limit_offer_notice(&self, thread: &ThreadRef, cx: &gpui::App) -> Option<LimitOffer> {
        let limit = self.limit_pause(thread, cx)?;
        let to = limit.to?;
        Some(LimitOffer { to: to.agent, model: to.model, reason: limit.reason })
    }

    /// Describes the usage limit pausing the thread and the available agent,
    /// if any, for a manual continuation.
    pub(crate) fn limit_pause(&self, thread: &ThreadRef, cx: &gpui::App) -> Option<LimitPause> {
        // `plan` is whose limit it is, whichever agent runs on it.
        let (pause, from, plan, limit_usage) = if let Some(runner) = self.runners.get(&thread.id) {
            let runner = runner.read(cx);
            (runner.pause().cloned()?, runner.agent_kind()?, runner.usage_plan()?, runner.limit_usage().cloned())
        } else {
            let meta = self.workspace.thread(&thread.repo, &thread.id)?;
            (meta.paused.clone()?, meta.agent, meta.agent.plan(meta.model.as_deref())?, None)
        };
        if !pause.is_limit() {
            return None;
        }
        let at = now();
        let book = crate::usage::UsageBook::global(cx);
        let usage = book.as_ref().and_then(|book| book.read(cx).status(plan).cloned());
        let mut usage = usage.unwrap_or_else(|| ar_agents::usage::UsageStatus::new(plan));
        if let Some(update) = limit_usage {
            usage.apply(update, at);
        }
        // The pause says the plan is limited, even before its usage does.
        if !usage.is_limited(at) {
            usage.limited = Some(ar_agents::usage::Limited { until: pause.until, reason: None });
        }
        let limit = ar_tasks::routing::Limit::of(&usage, at)?;
        let vendors = crate::usage::vendors(self.catalog.read(cx), cx);
        let to = ar_tasks::routing::offer(from, plan, &vendors, at).cloned();
        // Held for a charge to usage credits, which is no limit of the plan's.
        let held = (from == AgentKind::Hub).then(|| book?.read(cx).held_until(plan)).flatten();
        let reason = match held {
            Some(until) => {
                format!("Claude usage credits were charged: Hub starts no Claude turn until {}", clock_time(until, at))
            }
            None => limit.text(|time| clock_time(time, at)),
        };
        Some(LimitPause { reason, to })
    }

    /// Starts the ticket on its agent, reusing an existing thread on that
    /// agent when there is one. Returns the thread.
    pub(crate) fn start_task(
        &mut self,
        role: &Role,
        id: TaskId,
        worktree: Option<bool>,
        cx: &mut Context<Self>,
    ) -> Result<ThreadRef, String> {
        let task = self.tasks.tasks().get(id).ok_or_else(|| format!("There's no task {id}"))?.clone();
        let named = self.assignment(&task, cx);
        let spec = self.taking(named.clone(), task.strongest, cx)?;
        let taken_over = spec != named;
        // The agent's own setup for a ticket's work, unless the ticket names a model.
        let model = crate::agents::ticket_model(&spec, task.strongest, self.catalog.read(cx).models_of(spec.kind));
        let ar_tasks::AgentSpec { kind, effort, .. } = spec.clone();
        if !self.agents.iter().any(|agent| agent.kind == kind) {
            return Err(format!("{} isn't one of your agents", kind.name()));
        }
        let files = FileStore::app();
        // Its images go along as images, for the agents that take them.
        let images: Vec<PathBuf> =
            task.files.iter().filter(|file| file.is_image()).map(|file| files.path(id, file)).collect();
        // The rules only know Hub's default model: a ticket that starts on another agent's has it first.
        let own_default = crate::data::settings().read(|settings| settings.own_default().is_some());
        if task.agent.is_none() && (kind != AgentKind::Hub || own_default) {
            let agent = AgentChange::Set(Some(spec.clone()));
            self.apply_task(&Role::App, Op::Assign { id, assignee: None, agent }, cx).map_err(|err| err.to_string())?;
        }
        // Reuse the thread only when its agent matches the ticket's assignment, or
        // is one Hub takes over from, which carries it on.
        let executing = task.threads.executing.clone().filter(|thread| {
            let agent = match self.runners.get(&thread.id) {
                Some(runner) => runner.read(cx).agent_kind(),
                None => self.workspace.thread(&thread.repo, &thread.id).map(|meta| meta.agent),
            };
            agent.is_none_or(|agent| {
                agent == kind || (kind == AgentKind::Hub && crate::agents::successor(agent, &self.agents).is_some())
            })
        });
        // The thread it leaves, once the start is allowed.
        let left = task.threads.executing.clone().filter(|_| executing.is_none());
        let thread = if let Some(thread) = executing {
            thread
        } else {
            let repo = task.repo.clone().ok_or_else(|| format!("{id} has no repo to work in"))?;
            if !self.workspace.repos().contains(&repo) {
                return Err(format!("Add {} as a repo first", repo.display()));
            }
            ThreadRef { repo, id: new_thread_id(now_millis()) }
        };
        let is_new =
            !self.runners.contains_key(&thread.id) && self.workspace.thread(&thread.repo, &thread.id).is_none();
        let existing = if is_new {
            None
        } else {
            Some(
                self.load_runner(&thread.repo, &thread.id, cx)
                    .ok_or_else(|| format!("Thread {} isn't there", thread.id))?,
            )
        };
        // Hub's own prompt says where the scratch pad is.
        let scratch = (kind != AgentKind::Hub).then(|| self.store.scratch_dir(&thread.repo, &thread.id));
        let message =
            sync::task_message(self.tasks.tasks(), id, &files, &self.tasks.history_rows(id), scratch.as_deref())
                .ok_or_else(|| format!("There's no task {id}"))?;
        let thread_agent = existing.as_ref().and_then(|runner| runner.read(cx).routing_agent(cx));
        // A ticket that starts afresh is who takes over's, as its history says.
        if taken_over && existing.is_none() && task.is_open() && task.takes_agent() {
            let op = Op::Assign { id, assignee: None, agent: AgentChange::Set(Some(spec.clone())) };
            self.apply_task(role, op.clone(), cx)
                .or_else(|_| self.apply_task(&Role::App, op, cx))
                .map_err(|err| err.to_string())?;
        }
        // The tasks check the start before any new thread is made for it.
        let applied = self
            .tasks
            .apply_with_thread_agent(role, Op::Start { id, thread: thread.clone() }, thread_agent)
            .map_err(|err| err.to_string())?;
        self.applied_task(&applied, cx);
        if let Some(left) = left
            && let Some(runner) = self.load_runner(&left.repo, &left.id, cx)
        {
            // The thread it leaves stops waiting for its agent's limit; what it held stays for the user.
            runner.update(cx, ThreadRunner::cancel_pause);
        }
        let runner = if let Some(runner) = existing {
            runner
        } else {
            let runner = self.add_runner(&thread.repo, ThreadInit::new(thread.id.clone()), cx);
            let worktree = worktree.unwrap_or_else(|| supports_worktrees(kind));
            runner.update(cx, |runner, _| {
                runner.choose(kind, model, effort);
                runner.in_worktree = worktree;
            });
            runner
        };
        self.follow_task_party(&runner, cx);
        // Starting a ticket is asking for its thread to go on.
        runner.update(cx, |runner, cx| {
            runner.as_asked(cx, |runner, cx| runner.deliver_images(message, images, Origin::Task, cx));
        });
        Ok(thread)
    }

    /// Carries out the task tool `tool` called with `arguments` by the agent
    /// of thread `thread`, as that agent's role allows; what the tool answers.
    pub(crate) fn task_tool(
        &mut self,
        thread: &str,
        tool: &str,
        arguments: &serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let runner = self.runners.get(thread).ok_or("This conversation isn't running in Agent Hub")?;
        let caller = ThreadRef { repo: runner.read(cx).cwd().to_path_buf(), id: thread.to_owned() };
        // A bot's thread acts as the bot, and any other acts as its agent.
        let role = self.caller_role(&caller);
        // A tool asked for by another name is the app's own from here on.
        let (tool, arguments) = ar_tools::names::call(tool, arguments);
        let arguments = &arguments;
        // Other threads, reached directly.
        if tool.starts_with("thread_") {
            return self.thread_tool(&caller, tool, arguments, cx);
        }
        let folder = runner.read(cx).folder().read(cx).path().to_path_buf();
        let answers = runner.read(cx).answering();
        // Processes it starts are the app's to run.
        if tool.starts_with("process_") {
            return Self::process_tool(thread, &folder, &role, answers, tool, arguments, cx);
        }
        // The repo's checks file, in the checkout the caller works in.
        if ar_tools::repo_checks::NAMES.contains(&tool) {
            return if tool == "repo_checks_get" {
                ar_tools::repo_checks::get(&folder)
            } else {
                ar_tools::repo_checks::set(&folder, arguments)
            };
        }
        // Settings and integrations are the app's own, open to every agent.
        if ar_tools::settings::NAMES.contains(&tool) || ar_tools::integrations::NAMES.contains(&tool) {
            return self.app_tool(&caller, tool, arguments, cx);
        }
        if tool == ask_user::TOOL {
            let questions = ask_user::parse(arguments).map_err(|err| format!("{err:#}"))?;
            runner.clone().update(cx, |runner, cx| runner.ask_user(questions, cx))?;
            return Ok(ask_user::ASKED.to_owned());
        }
        if tool == ar_tools::cards::TOOL {
            return ar_tools::cards::show(arguments, &crate::tasks::hosted_keys(cx));
        }
        if tool == ar_tools::app_usage::TOOL {
            self.bot_of_thread(thread).ok_or("Only bots see how the app is used")?;
            return self.app_usage_tool(arguments);
        }
        if tool == ar_tools::inbox::TOOL {
            if matches!(role, Role::Agent { .. }) {
                self.may_request(&caller, runner.read(cx))?;
            }
            return ar_tools::inbox::send(self.tasks.hub(), &role, arguments);
        }
        if tool == ar_tools::bot_create::TOOL {
            return self.bot_create_tool(&caller, arguments, cx);
        }
        if tool == ar_tools::bot_delete::TOOL {
            return self.bot_delete_tool(&caller, arguments, cx);
        }
        // A bot's automations have tools of their own.
        if tool.starts_with("automation_") {
            let bot = self.bot_of_thread(thread).cloned().ok_or("Only bots have automations")?;
            return self.automation_tool(&bot, tool, arguments, cx);
        }
        // A key on a host, or one a ticket had, names the item by its stored id.
        let arguments = self
            .tasks
            .hub()
            .read(|read| Ok(task_tools::resolve_keys(read, tool, arguments)))
            .unwrap_or_else(|_| arguments.clone());
        let call = task_tools::parse(tool, &arguments).map_err(|err| format!("{err:#}"))?;
        // Moved into development: the thread working on it goes on, if a usage limit paused it and is gone.
        let develop = match &call {
            Call::Change { id, changes }
                if changes.iter().any(|change| {
                    matches!(change, task_tools::Change::Status { status: Status::InDevelopment, .. })
                }) =>
            {
                id.or_else(|| self.tasks.tasks().executed_by(&caller).map(|task| task.id))
            }
            _ => None,
        };
        let call = match task_tools::carry_out(&mut Base { view: self, cx }, &role, &caller, &folder, call) {
            Ok(Ok(answer)) => {
                let answer = self.with_checks(tool, &arguments, answer);
                return Ok(self.go_on_with_task(develop, answer, cx));
            }
            Ok(Err(err)) => return Err(err),
            Err(call) => *call,
        };
        match call {
            Call::Review { new, target, branch } => {
                self.request_review(&role, &caller, *new, target.as_deref(), branch.as_deref(), cx)
            }
            Call::ReviewMerged { review, commit } => self.report_merge(&role, &caller, review, &commit, cx),
            Call::WorkMerged { id, commit } => self.report_work_merge(&role, &caller, id, &commit, cx),
            Call::Pause { id, reason, until } => self.pause_task(&caller, id, reason, until, cx),
            Call::Resume { id } => self.resume_task(&caller, id, cx),
            _ => Err("The app couldn't carry out this call".into()),
        }
    }

    /// Whether what the agent of `thread` needs from the user isn't theirs to find already, or to be asked on
    /// its ticket: a request in their inbox would be the second entry for it.
    fn may_request(&self, thread: &ThreadRef, runner: &ThreadRunner) -> Result<(), String> {
        // It asks its bot, which the request itself is refused with.
        if runner.works_for().is_some() {
            return Ok(());
        }
        if let Some(task) = self.told_ticket(thread) {
            return Err(format!("Ask on {}: move it to blocked with a comment that mentions @you", task.key()));
        }
        if runner.asks_operator() {
            return Err("You already asked in the chat, and that is in their inbox".into());
        }
        Ok(())
    }

    /// `pull_request_get`'s answer with the review's checks and what the merge gate stops it on.
    fn with_checks(&self, tool: &str, arguments: &serde_json::Value, answer: String) -> String {
        if tool != "pull_request_get" {
            return answer;
        }
        let name = arguments.get("id").and_then(serde_json::Value::as_str).and_then(|id| id.parse().ok());
        let tasks = self.tasks.tasks();
        let review = name.and_then(|name: ar_tasks::PullRequestRef| tasks.review_named(name));
        let book = self.tasks.hub().read(ar_tasks::pull_request_checks::book).ok();
        match review.zip(book).and_then(|(review, book)| ar_tasks::pull_request_checks::describe(review, &book, now()))
        {
            Some(checks) => format!("{answer}\n\n{checks}"),
            None => answer,
        }
    }

    /// The thread working on task `id` (the caller's own when `None`), loaded.
    fn task_worker(
        &mut self,
        caller: &ThreadRef,
        id: Option<TaskId>,
        cx: &mut Context<Self>,
    ) -> Result<(TaskId, ThreadRef, Entity<ThreadRunner>), String> {
        let tasks = self.tasks.tasks();
        let task = match id {
            Some(id) => tasks.get(id).ok_or(format!("There's no task {id}"))?,
            None => tasks.executed_by(caller).ok_or("This conversation works on no task: give the task's id")?,
        };
        let id = task.id;
        // While its plan is being made, that's its planner's.
        let working = if task.in_plan_flow() { task.work_thread() } else { task.threads.executing.as_ref() };
        let thread = working.cloned().ok_or(format!(
            "No thread works on task {id}: there's no work to pause or resume. To keep it from starting, leave it \
             in todo or backlog."
        ))?;
        let runner = self
            .load_runner(&thread.repo, &thread.id, cx)
            .ok_or(format!("Task {id}'s thread {} isn't there", thread.id))?;
        Ok((id, thread, runner))
    }

    /// Pauses the work on task `id` for the agent of `caller`: its thread
    /// stops, and holds until it's resumed or `until` comes.
    fn pause_task(
        &mut self,
        caller: &ThreadRef,
        id: Option<TaskId>,
        reason: Option<String>,
        until: Option<i64>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let (id, thread, runner) = self.task_worker(caller, id, cx)?;
        if thread == *caller {
            return Err("That's your own task: end your turn instead of pausing it".into());
        }
        let by = ar_store::threads::PausedBy { name: self.caller_name(caller), reason, operator: false };
        Self::hold_work(id, &runner, by, until, cx);
        let at = now();
        let until = until.map_or_else(
            || "until task_resume (or the user's Resume)".to_owned(),
            |until| {
                format!(
                    "until {} local time (in {}), or task_resume",
                    clock_time(until, at),
                    crate::usage::span(until - at)
                )
            },
        );
        Ok(format!(
            "Paused task {}: its thread {} was stopped and waits {until}. What's sent to it waits too. Its \
             folder, commits and conversation stay.",
            self.tasks.tasks().known_key(id),
            thread.id
        ))
    }

    /// Resumes the paused work on task `id` for the agent of `caller`.
    fn resume_task(
        &mut self,
        caller: &ThreadRef,
        id: Option<TaskId>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let (id, thread, runner) = self.task_worker(caller, id, cx)?;
        if !Self::release_work(id, &runner, &self.caller_name(caller), cx) {
            return Ok(format!("Task {}'s work isn't paused.", self.tasks.tasks().known_key(id)));
        }
        let key = self.tasks.tasks().known_key(id);
        Ok(format!("Resumed task {key}: its thread {} carries on where it left off.", thread.id))
    }

    /// Has the thread working on task `id`, moved into development, go on
    /// past a usage limit's pause if the limit is gone; `answer`, the tool's,
    /// says what came of it.
    fn go_on_with_task(&mut self, id: Option<TaskId>, answer: String, cx: &mut Context<Self>) -> String {
        let Some(task) = id.and_then(|id| self.tasks.tasks().get(id)) else { return answer };
        if let Some(why) = task.no_agent_starts() {
            return format!("{answer}\n\nNo agent started: {why}.");
        }
        let Some(thread) = task.threads.executing.clone() else { return answer };
        let Some(runner) = self.load_runner(&thread.repo, &thread.id, cx) else { return answer };
        match runner.update(cx, ThreadRunner::go_on_if_free).answer(now()) {
            Some(pause) => format!("{answer}\n\nIts thread {}: {pause}", thread.id),
            None => answer,
        }
    }

    /// Marks thread `id` of `repo`, which isn't running, done in its saved record.
    pub(crate) fn mark_meta_done(&mut self, repo: &Path, id: &str) {
        let Some(mut meta) = self.workspace.thread(repo, id).cloned() else { return };
        if self.bot_of_thread(id).is_some() || meta.state == ar_store::threads::ThreadState::Done {
            return;
        }
        meta.state = ar_store::threads::ThreadState::Done;
        meta.resume_on_start = false;
        let finished = now();
        meta.updated = finished;
        meta.finished_at = Some(finished);
        self.apply_thread(&ar_store::thread_data::ThreadAction::MarkDone { id: id.to_owned(), at: finished });
        self.workspace.save_thread(repo, meta);
        crate::runner::request_over(id, ar_tasks::RequestOver::InChat);
    }

    /// A test hook for screenshots: `AR_TEST_TASK="title|purpose"` makes a
    /// task for the default model in the open repo, starts it (in a worktree
    /// when `AR_TEST_WORKTREE=1`) and opens its thread.
    #[cfg(debug_assertions)]
    pub(crate) fn test_task(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Ok(spec) = std::env::var("AR_TEST_TASK") else { return };
        let Some(repo) = self.workspace.active().map(Path::to_path_buf) else { return };
        let (title, purpose) = spec.split_once('|').unwrap_or((spec.as_str(), ""));
        let new = ar_tasks::NewTask {
            title: title.to_owned(),
            purpose: purpose.to_owned(),
            repo: Some(repo.clone()),
            ready: true,
            ..ar_tasks::NewTask::default()
        };
        let created = self.apply_task(&Role::Operator, Op::Create(new), cx).ok().and_then(|applied| applied.created);
        let Some(id) = created else { return };
        let worktree = Some(std::env::var("AR_TEST_WORKTREE").is_ok_and(|value| value == "1"));
        match self.start_task(&Role::Operator, id, worktree, cx) {
            Ok(thread) => {
                self.add_chat(&thread.id, window, cx);
                self.open.insert(repo, thread.id);
            }
            Err(err) => tracing::warn!("The test task didn't start: {err}"),
        }
    }
}

/// The workspace's tasks, as the task tools change them: each change followed
/// on the threads as any other.
struct Base<'a, 'b> {
    view: &'a mut WorkspaceView,
    cx: &'a mut Context<'b, WorkspaceView>,
}

impl task_tools::TaskBase for Base<'_, '_> {
    fn hub(&self) -> &ar_data::Hub {
        self.view.tasks.hub()
    }

    fn tasks(&self) -> &ar_tasks::Tasks {
        self.view.tasks.tasks()
    }

    fn apply(&mut self, role: &Role, op: Op) -> Result<Applied, String> {
        self.view.apply_task(role, op, self.cx).map_err(|err| err.to_string())
    }

    fn history(&self, id: TaskId) -> Vec<ar_tasks::data::HistoryEntry> {
        self.view.tasks.history_rows(id)
    }

    fn files(&self) -> FileStore {
        FileStore::app()
    }

    fn mentionable(&self) -> Vec<ar_tasks::mentions::Mentionable> {
        self.view.mentionable()
    }

    fn pick(
        &self,
        asked: ar_tasks::AgentSpec,
        strongest: bool,
    ) -> Result<(ar_tasks::AgentSpec, Option<String>), String> {
        if crate::agents::old_agent_hook().is_some() {
            return Ok((asked, None));
        }
        self.view.asked_model(&asked, crate::agents::Use::Ticket { strongest }, self.cx)
    }
}

/// Whether `task` has where to start: the thread that works on it, or one of `repos`.
pub(super) fn check_repo(task: &ar_tasks::Task, repos: &[PathBuf]) -> Result<(), String> {
    match &task.repo {
        _ if task.threads.executing.is_some() => Ok(()),
        Some(repo) if !repos.contains(repo) => Err(format!("Add {} as a repo first", repo.display())),
        Some(_) => Ok(()),
        None => Err(format!("{} has no repo to work in", task.key())),
    }
}

/// [`WorkspaceView::taking`], among `agents`.
fn taking(
    spec: ar_tasks::AgentSpec,
    strongest: bool,
    agents: &[DetectedAgent],
    models: &[ar_agents::ModelOption],
) -> Result<ar_tasks::AgentSpec, String> {
    match crate::agents::successor(spec.kind, agents) {
        Some(_) => crate::agents::moved(&spec, models, crate::agents::Use::Ticket { strongest }),
        None => Ok(spec),
    }
}

/// Whether `kind`'s agent can start a session in a worktree of its own.
pub(super) fn supports_worktrees(kind: AgentKind) -> bool {
    crate::agents::adapter(kind).is_some_and(ar_agents::Adapter::worktrees)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_of_an_agent_thats_gone_starts_on_the_apps_own_with_its_provider() {
        let there = |kind| DetectedAgent { kind, path: PathBuf::from("agent"), version: None };
        let named = ar_tasks::AgentSpec {
            kind: AgentKind::Codex,
            model: Some("gpt-6.2-sol".into()),
            effort: Some("high".into()),
        };
        let agents = [DetectedAgent::missing(AgentKind::Codex), there(AgentKind::Hub)];
        let taking = |spec, agents: &[DetectedAgent]| taking(spec, false, agents, &[]).unwrap();
        let hub = ar_tasks::AgentSpec {
            kind: AgentKind::Hub,
            model: Some("openai-codex/gpt-6.2-sol".into()),
            effort: Some("high".into()),
        };
        assert_eq!(taking(named.clone(), &agents), hub);
        // As it is while its agent is offered, or nobody can take over.
        assert_eq!(taking(named.clone(), &[there(AgentKind::Codex), there(AgentKind::Hub)]), named);
        assert_eq!(taking(named.clone(), &[there(AgentKind::Claude)]), named);
    }
}
