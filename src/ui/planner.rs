//! A ticket's planner run: moving a ticket into Planning starts a thread of its own, in the
//! ticket's repo, which reads the code and writes the ticket's Plan (`task_plan`); the
//! ticket then blocks on its owner. What the owner says (Send back, a comment) comes to
//! the same thread as a message, and it writes the next version. The rules, and what
//! ends the run, are `ar_tasks::sync` and `ar_tasks::tasks`; this carries them out.
//!
//! The planner reads, so it works in a git worktree of its own (where its agent can make
//! one), never in the repo's main checkout, and it's asked to build nothing. Its
//! worktree is kept as the thread goes on, and goes the way a done thread's does once
//! the plan is approved or the ticket moves on.

use gpui::{App, Context};

use super::workspace::WorkspaceView;
use crate::agents::{self, Use};
use crate::clock::now_millis;
use crate::runner::ThreadInit;
use ar_agents::delivery::Origin;
use ar_agents::{AgentKind, ModelOption, Readiness};
use ar_store::threads::new_thread_id;
use ar_tasks::sync;
use ar_tasks::{AgentSpec, FileStore, Op, Role, TaskId, ThreadRef};

/// What plans a ticket, of the `models` Agent Hub's own agent lists: Opus, since
/// a plan's mistakes carry through the whole build, else the default model. Its
/// effort is said, its own default being lower.
fn choose_planner(readiness: Option<&Readiness>, models: &[ModelOption]) -> Result<AgentSpec, String> {
    // Its models come with its check, so it has none until it's ready.
    if matches!(readiness, Some(Readiness::SignedOut { .. } | Readiness::Unsupported { .. })) || models.is_empty() {
        return Err("Planning needs Claude or ChatGPT signed in, in Settings > Models".to_owned());
    }
    let high = |agent, model: Option<&str>| {
        agents::nearest(agent, model, Some("high"), models, Use::Plan).map(|(spec, _)| spec)
    };
    let is_opus = |spec: &AgentSpec| spec.model.as_deref().is_some_and(|model| model.contains("opus"));
    let opus = high(AgentKind::Claude, None).filter(is_opus);
    let default = || high(AgentKind::Hub, agents::set_default(models).as_deref());
    opus.or_else(default).ok_or_else(|| "No model is known to plan on yet: try again in a moment".to_owned())
}

/// Whether a ticket's planner thread on `agent` (`None` when nothing says) goes on:
/// it does while that agent is on, whoever would be chosen now.
fn keeps(agent: Option<AgentKind>, enabled: &[AgentKind]) -> bool {
    agent.is_none_or(|agent| enabled.contains(&agent))
}

impl WorkspaceView {
    fn enabled_kinds(&self) -> Vec<AgentKind> {
        self.agents.iter().map(|agent| agent.kind).collect()
    }

    /// The agent of a ticket's planner thread, when something says.
    fn planner_agent(&self, thread: &ThreadRef, cx: &App) -> Option<AgentKind> {
        match self.runners.get(&thread.id) {
            Some(runner) => runner.read(cx).agent_kind(),
            None => self.workspace.thread(&thread.repo, &thread.id).map(|meta| meta.agent),
        }
    }

    fn new_planner(&self, cx: &App) -> Result<AgentSpec, String> {
        let catalog = self.catalog.read(cx);
        choose_planner(catalog.readiness.get(&AgentKind::Hub), catalog.models_of(AgentKind::Hub))
    }

    /// Checks that `id`'s planner could start before it moves into Planning: the one it
    /// had can go on or an agent can take it, and its repo is open.
    pub(super) fn check_plan(&self, id: TaskId, cx: &App) -> Result<(), String> {
        let Some(task) = self.tasks.tasks().get(id) else { return Ok(()) };
        if task.in_plan_flow() {
            return Ok(());
        }
        if !task.takes_agent() {
            return Err(task.no_agent_starts().unwrap_or_default());
        }
        let kept = task.threads.planner.as_ref().and_then(|thread| self.planner_agent(thread, cx));
        if !kept.is_some_and(|agent| keeps(Some(agent), &self.enabled_kinds())) {
            self.new_planner(cx)?;
        }
        match &task.repo {
            Some(repo) if !self.workspace.repos().contains(repo) => {
                Err(format!("Add {} as a repo first", repo.display()))
            }
            None => Err(format!("{id} has no repo for its planner to read")),
            Some(_) => Ok(()),
        }
    }

    /// Starts the planner of `id`, which was moved into Planning: the thread it had
    /// (while its agent is on) goes on, else a new one starts. Returns the thread.
    pub(super) fn start_planner(&mut self, id: TaskId, cx: &mut Context<Self>) -> Result<ThreadRef, String> {
        let task = self.tasks.tasks().get(id).ok_or_else(|| format!("There's no task {id}"))?.clone();
        let enabled = self.enabled_kinds();
        let kept = task.threads.planner.clone().filter(|thread| keeps(self.planner_agent(thread, cx), &enabled));
        let files = FileStore::app();
        let history = self.tasks.history_rows(id);
        let (thread, message) = if let Some(thread) = kept {
            let text = format!(
                "{} ({}) is in Planning again. Read what's changed (its comments, and the plan so far: task_get, \
                 task_plan), write the next version of the plan with task_plan, and end your turn.",
                task.known_key(),
                task.told_title()
            );
            (thread, text)
        } else {
            let repo = task.repo.clone().ok_or_else(|| format!("{id} has no repo for its planner to read"))?;
            if !self.workspace.repos().contains(&repo) {
                return Err(format!("Add {} as a repo first", repo.display()));
            }
            let message = sync::planner_message(self.tasks.tasks(), id, &files, &history)
                .ok_or_else(|| format!("There's no task {id}"))?;
            (ThreadRef { repo, id: new_thread_id(now_millis()) }, message)
        };
        let existing =
            if self.runners.contains_key(&thread.id) || self.workspace.thread(&thread.repo, &thread.id).is_some() {
                Some(
                    self.load_runner(&thread.repo, &thread.id, cx)
                        .ok_or_else(|| format!("Thread {} isn't there", thread.id))?,
                )
            } else {
                None
            };
        let runner = if let Some(runner) = existing {
            runner
        } else {
            let spec = self.new_planner(cx)?;
            let runner = self.add_runner(&thread.repo, ThreadInit::new(thread.id.clone()), cx);
            runner.update(cx, |runner, _| {
                runner.choose(spec.kind, spec.model, spec.effort);
                // It reads the code in a worktree of its own, never the repo's main checkout.
                runner.in_worktree = true;
                // The ticket names the thread its planner's only below.
                runner.planner = true;
            });
            runner
        };
        self.apply_task(&Role::App, Op::StartPlanning { id, thread: thread.clone() }, cx)
            .map_err(|err| err.to_string())?;
        self.follow_task_party(&runner, cx);
        runner.update(cx, |runner, cx| runner.deliver_images(message, Vec::new(), Origin::Task, cx));
        Ok(thread)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models(ids: &[&str]) -> Vec<ModelOption> {
        let model = |id: &&str| ModelOption {
            id: (*id).to_owned(),
            model: None,
            name: (*id).to_owned(),
            efforts: vec!["medium".to_owned(), "high".to_owned()],
            detail: None,
        };
        ids.iter().map(model).collect()
    }

    fn chosen(readiness: Option<&Readiness>, ids: &[&str]) -> Option<(Option<String>, Option<String>)> {
        let spec = choose_planner(readiness, &models(ids)).ok()?;
        assert_eq!(spec.kind, AgentKind::Hub);
        Some((spec.model, spec.effort))
    }

    const GPT: &str = "openai-codex/gpt-6.2-sol";
    const OPUS: &str = "claude-code/claude-opus-5-5";
    const SONNET: &str = "claude-code/claude-sonnet-5-5";

    #[test]
    fn a_ticket_is_planned_on_the_newest_opus_there_is() {
        let on = |model: &str| Some((Some(model.to_owned()), Some("high".to_owned())));
        let older = "claude-code/claude-opus-4-1";
        assert_eq!(chosen(None, &[GPT, SONNET, OPUS]), on(OPUS));
        assert_eq!(chosen(None, &[older, OPUS]), on(OPUS));
        assert_eq!(chosen(None, &[older]), on(older));
        // A check that failed says nothing against the models found before.
        assert_eq!(chosen(Some(&Readiness::Unknown("offline".into())), &[OPUS]), on(OPUS));
    }

    #[test]
    fn without_opus_its_the_default_model_and_with_nothing_signed_in_its_refused() {
        assert_eq!(chosen(None, &[GPT, SONNET]), Some((None, Some("high".to_owned()))));
        assert_eq!(chosen(None, &[]), None);
        assert_eq!(chosen(Some(&Readiness::SignedOut { command: "sign in".into() }), &[OPUS]), None);
    }

    #[test]
    fn a_planner_thread_goes_on_while_its_agent_is_on() {
        // Whoever would be chosen now: Claude Code's stays once Hub can plan.
        assert!(keeps(Some(AgentKind::Claude), &[AgentKind::Claude, AgentKind::Hub]));
        assert!(!keeps(Some(AgentKind::Claude), &[AgentKind::Hub]));
        assert!(keeps(None, &[AgentKind::Hub]));
    }
}
