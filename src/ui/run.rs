//! A ticket's Run button, beside its status on its page: it starts the ticket's agent. A bot's
//! ticket starts at once, on the model the bot chose for it. Another opens a menu that names the
//! model it would run on, with the others behind their provider (`task_picker`).

use gpui::{AnyElement, Context, IntoElement as _, Styled as _, Window, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Sizable as _};

use super::task_picker::{Field, Target};
use super::tasks::check_repo;
use super::workspace::WorkspaceView;
use crate::app_usage::ran;
use crate::runner::ContinueWith;
use crate::ui::icons::{IconName, icon};
use crate::ui::outcomes::{Outcome, clear, say};
use crate::ui::sizes::IconSize;
use ar_agents::AgentKind;
use ar_data::app_usage::{Command, How};
use ar_tasks::{AgentChange, AgentSpec, Assignee, Op, Role, Task, TaskId};

/// Whether `task` can be run, or why not; none when there's nothing to run: it's closed, or its
/// agent is `at_work`. `spot` says whether there's a place for it to work, and `agent` whether
/// its own model can take it, which only stops a bot's: for another ticket the menu has the rest.
fn state(
    task: &Task,
    at_work: bool,
    spot: Result<(), String>,
    agent: Result<(), String>,
) -> Option<Result<(), String>> {
    if !task.is_open() || at_work {
        return None;
    }
    if let Some(why) = task.no_agent_starts() {
        return Some(Err(why));
    }
    Some(spot.and(if is_bots(task) { agent } else { Ok(()) }))
}

fn is_bots(task: &Task) -> bool {
    matches!(task.handler(), Assignee::Bot { .. })
}

impl WorkspaceView {
    /// Whether ticket `task` can be run now, or why not; none while there's nothing to run.
    pub(super) fn run_state(&self, task: &Task, cx: &gpui::App) -> Option<Result<(), String>> {
        let at_work = self.work_state(task, cx).is_some_and(|state| state.at_work());
        // Running it moves its status, which its host has to take.
        let spot = match self.hosted_edit_reason(task, cx) {
            Some(why) => Err(why.to_string()),
            None => check_repo(task, self.workspace.repos()),
        };
        state(task, at_work, spot, self.ticket_runs_on(task, cx).map(drop))
    }

    /// "Run with Claude Opus 5.6 · High", for what a ticket runs on.
    pub(super) fn run_label(&self, spec: &AgentSpec, cx: &gpui::App) -> String {
        let known =
            spec.kind != AgentKind::Hub || self.catalog.read(cx).or_default(spec.kind, spec.model.as_deref()).is_some();
        // Before the models are known, nothing says which one it will be.
        if known { format!("Run with {}", self.agent_spec_name(spec, cx)) } else { "Run".to_owned() }
    }

    /// The Run button of `task`, while there's something to run.
    pub(super) fn run_button(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.run_state(task, cx)?;
        let id = task.id;
        let bots = is_bots(task);
        let tooltip = match (&state, self.ticket_runs_on(task, cx)) {
            (Err(why), _) => why.clone(),
            (Ok(()), Ok(spec)) if bots => format!("{} (R)", self.run_label(&spec, cx)),
            _ => "Run (R)".to_owned(),
        };
        let button = Button::new("run-ticket")
            .icon(icon(IconName::Play, IconSize::Sm))
            .label("Run")
            .ghost()
            .small()
            .h(px(28.))
            .disabled(state.is_err())
            .tooltip(tooltip);
        if bots || state.is_err() {
            let press = cx.listener(move |this, _, window, cx| this.press_run(id, How::Button, window, cx));
            return Some(button.on_click(press).into_any_element());
        }
        let menu = self.picker_popover(Field::Run, Target::Task(id), button, gpui::Anchor::TopRight, cx);
        Some(menu.into_any_element())
    }

    /// What Run does on ticket `id`, by its button or key: runs a bot's, else opens its menu.
    pub(super) fn press_run(&mut self, id: TaskId, how: How, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.tasks().get(id) else { return };
        let bots = is_bots(task);
        match self.run_state(task, cx) {
            None => return,
            Some(Err(why)) => return say(Outcome::warning(why).about("run"), cx),
            Some(Ok(())) => ran(Command::TicketRun, how),
        }
        if bots {
            self.run_ticket(id, None, cx);
        } else {
            self.open_picker(Field::Run, Target::Task(id), window, cx);
        }
    }

    /// Starts ticket `id` on `pick`, which it keeps, else on what it would run on as it is. The
    /// thread that works on it goes on with that, handed over when that's another agent.
    pub(super) fn run_ticket(&mut self, id: TaskId, pick: Option<AgentSpec>, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.tasks().get(id).cloned() else { return };
        match self.run_state(&task, cx) {
            // It started meanwhile.
            None => return,
            Some(Err(why)) => return say(Outcome::warning(why).about("run"), cx),
            Some(Ok(())) => clear("run", cx),
        }
        if let Some(spec) = pick.filter(|spec| task.agent.as_ref() != Some(spec)) {
            let op = Op::Assign { id, assignee: None, agent: AgentChange::Set(Some(spec)) };
            if self.task_op(op, cx).is_none() {
                return;
            }
        }
        let spec = self.tasks.tasks().get(id).and_then(|task| self.ticket_runs_on(task, cx).ok());
        // A bot's own chat keeps the bot's model.
        let thread = task.threads.executing.filter(|thread| self.bot_of_thread(&thread.id).is_none());
        if let Some((spec, thread)) = spec.zip(thread)
            && let Some(runner) = self.load_runner(&thread.repo, &thread.id, cx)
        {
            let changes_hands = {
                let runner = runner.read(cx);
                runner.agent_kind() != Some(spec.kind) && runner.successor().is_none()
            };
            if changes_hands {
                let to = ContinueWith { agent: spec.kind, model: spec.model, effort: spec.effort, reason: None };
                // One that's done or never started has nothing to hand over: the ticket gets a new thread.
                if let Err(why) = self.continue_thread(&thread, &to, &Role::Operator, cx) {
                    tracing::info!("Ticket {id} starts in a thread of its own: {why}");
                }
            } else if spec.model.is_some() {
                runner.update(cx, |runner, cx| runner.run_on(&spec, cx));
            }
        }
        if let Err(why) = self.start_task(&Role::Operator, id, None, cx) {
            say(Outcome::error(why).about("run"), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_tasks::{NewTask, Status, Tasks};
    use std::path::PathBuf;

    /// A ticket of `assignee` in `repo`, moved to `status`.
    fn ticket(assignee: Assignee, repo: Option<&str>, status: Status) -> Task {
        let mut tasks = Tasks::default();
        let new = NewTask {
            title: "Work".into(),
            assignee,
            repo: repo.map(PathBuf::from),
            ready: true,
            ..NewTask::default()
        };
        let id = tasks.apply(&Role::Operator, Op::Create(new), 1).unwrap().created.unwrap();
        tasks.apply(&Role::App, Op::SetStatus { id, status, comment: None }, 2).unwrap();
        tasks.get(id).unwrap().clone()
    }

    fn state_of(task: &Task, at_work: bool, agent: Result<(), String>) -> Option<Result<(), String>> {
        state(task, at_work, check_repo(task, &[PathBuf::from("/work/demo")]), agent)
    }

    fn bot() -> Assignee {
        Assignee::Bot { id: "hubie".into() }
    }

    #[test]
    fn an_open_ticket_runs_unless_its_agent_works() {
        for assignee in [Assignee::Unassigned, Assignee::operator(), bot()] {
            let task = |status| ticket(assignee.clone(), Some("/work/demo"), status);
            for status in [Status::Backlog, Status::ToDo, Status::InDevelopment, Status::InReview] {
                assert_eq!(state_of(&task(status), false, Ok(())), Some(Ok(())), "{status:?}");
                assert_eq!(state_of(&task(status), true, Ok(())), None, "{status:?}");
            }
            for status in [Status::Done, Status::Cancelled] {
                assert_eq!(state_of(&task(status), false, Ok(())), None, "{status:?}");
            }
        }
    }

    #[test]
    fn one_that_cant_run_says_why() {
        let why = |task: &Task| state_of(task, false, Ok(())).unwrap().unwrap_err();
        let mine = |repo| ticket(Assignee::operator(), repo, Status::ToDo);
        assert_eq!(why(&mine(None)), "AH-1 has no repo to work in");
        assert_eq!(why(&mine(Some("/work/other"))), "Add /work/other as a repo first");
        let teammates = ticket(Assignee::Person { id: "ada".into() }, Some("/work/demo"), Status::ToDo);
        assert!(why(&teammates).contains("assigned to a teammate"));
        // A hosted ticket says it the same way.
        let mut hosted = mine(None);
        let mut remote = ar_tasks::Remote::new(ar_tasks::Host::Linear, "work");
        remote.key = Some("WW-1".into());
        hosted.remote = Some(remote);
        assert!(why(&hosted).starts_with("WW-1 has no repo"));
    }

    #[test]
    fn a_model_that_cant_take_it_stops_only_a_bots() {
        let out = || Err("Claude isn't signed in".to_owned());
        let task = |assignee| ticket(assignee, Some("/work/demo"), Status::ToDo);
        assert_eq!(state_of(&task(bot()), false, out()), Some(out()));
        // Another is picked in the menu.
        assert_eq!(state_of(&task(Assignee::operator()), false, out()), Some(Ok(())));
        // One handed to a bot on its host is the bot's.
        let mut delegated = task(Assignee::operator());
        delegated.delegate = Some(ar_tasks::Party::Bot { id: "hubie".into() });
        assert!(is_bots(&delegated) && !is_bots(&task(Assignee::Unassigned)));
    }
}
