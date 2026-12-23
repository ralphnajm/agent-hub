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

use std::collections::HashMap;

use gpui::{App, Context};

use super::workspace::WorkspaceView;
use crate::clock::now_millis;
use crate::runner::ThreadInit;
use ar_agents::delivery::Origin;
use ar_agents::{AgentKind, ModelOption, Readiness};
use ar_store::threads::new_thread_id;
use ar_tasks::sync;
use ar_tasks::{AgentSpec, FileStore, Op, Role, TaskId, ThreadRef};

/// How the Opus models of Agent Hub's own agent are named, on the user's Claude plan.
const HUB_OPUS: &str = "claude-code/claude-opus-";

/// Who plans a ticket, of the `enabled` agents as last checked: Opus, since a plan's
/// mistakes carry through the whole build. On Agent Hub's own agent where that reaches
/// Claude, else on Claude Code, else on Agent Hub's own default model. Its effort is
/// said, its own default being lower than Claude Code's on Opus.
fn choose_planner(
    enabled: &[AgentKind],
    readiness: &HashMap<AgentKind, Readiness>,
    hub_models: &[ModelOption],
) -> Result<AgentSpec, String> {
    let usable = |kind| {
        enabled.contains(&kind)
            && !matches!(readiness.get(&kind), Some(Readiness::SignedOut { .. } | Readiness::Unsupported { .. }))
    };
    // Its models come with its check, so it has none until it's ready.
    let hub = usable(AgentKind::Hub) && !hub_models.is_empty();
    let on_hub = |model| AgentSpec { kind: AgentKind::Hub, model, effort: Some("high".to_owned()) };
    let opus = hub_models.iter().find(|model| hub && model.id.starts_with(HUB_OPUS));
    if let Some(opus) = opus {
        Ok(on_hub(Some(opus.id.clone())))
    } else if usable(AgentKind::Claude) {
        Ok(AgentSpec { kind: AgentKind::Claude, model: Some("opus".to_owned()), effort: None })
    } else if hub {
        Ok(on_hub(None))
    } else {
        Err(format!(
            "Planning needs {}, or {} signed in: turn one on in Settings > Agents",
            AgentKind::Claude.name(),
            AgentKind::Hub.name()
        ))
    }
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
        let hub_models = catalog.models.get(&AgentKind::Hub).map_or(&[][..], Vec::as_slice);
        choose_planner(&self.enabled_kinds(), &catalog.readiness, hub_models)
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
        let history = self.tasks.history(id);
        let (thread, message) = if let Some(thread) = kept {
            let text = format!(
                "{} ({}) is in Planning again. Read what's changed (its comments, and the plan so far: task_get, \
                 task_plan), write the next version of the plan with task_plan, and end your turn.",
                task.known_key(),
                task.title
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

    const BOTH: &[AgentKind] = &[AgentKind::Claude, AgentKind::Hub];

    fn models(ids: &[&str]) -> Vec<ModelOption> {
        let model = |id: &&str| ModelOption {
            id: (*id).to_owned(),
            model: None,
            name: (*id).to_owned(),
            efforts: Vec::new(),
            detail: None,
        };
        ids.iter().map(model).collect()
    }

    fn chosen(
        enabled: &[AgentKind],
        readiness: &[(AgentKind, Readiness)],
        hub: &[&str],
    ) -> Option<(AgentKind, Option<String>, Option<String>)> {
        let readiness = readiness.iter().cloned().collect();
        let spec = choose_planner(enabled, &readiness, &models(hub)).ok()?;
        Some((spec.kind, spec.model, spec.effort))
    }

    fn signed_out() -> Readiness {
        Readiness::SignedOut { command: "sign in".into() }
    }

    const GPT: &str = "openai-codex/gpt-6.2-sol";
    const OPUS: &str = "claude-code/claude-opus-5-5";
    const SONNET: &str = "claude-code/claude-sonnet-5-5";

    #[test]
    fn a_ticket_is_planned_on_opus_on_hub_where_it_reaches_claude() {
        let hub = |model: &str| Some((AgentKind::Hub, Some(model.to_owned()), Some("high".to_owned())));
        assert_eq!(chosen(BOTH, &[], &[GPT, SONNET, OPUS]), hub(OPUS));
        // The first Opus it lists, whatever its version.
        let older = "claude-code/claude-opus-4-1";
        assert_eq!(chosen(BOTH, &[], &[OPUS, older]), hub(OPUS));
        assert_eq!(chosen(&[AgentKind::Hub], &[], &[older]), hub(older));
        // A check that failed says nothing against the models found before.
        let unknown = (AgentKind::Hub, Readiness::Unknown("offline".into()));
        assert_eq!(chosen(BOTH, &[unknown], &[OPUS]), hub(OPUS));
    }

    #[test]
    fn without_opus_on_hub_claude_code_plans_on_it() {
        let claude = Some((AgentKind::Claude, Some("opus".to_owned()), None));
        assert_eq!(chosen(BOTH, &[], &[GPT, SONNET]), claude);
        // Hub not checked yet, signed out, or off.
        assert_eq!(chosen(BOTH, &[], &[]), claude);
        assert_eq!(chosen(BOTH, &[(AgentKind::Hub, signed_out())], &[OPUS]), claude);
        assert_eq!(chosen(&[AgentKind::Claude], &[], &[OPUS]), claude);
    }

    #[test]
    fn without_opus_anywhere_hub_plans_on_its_default_model() {
        let default = Some((AgentKind::Hub, None, Some("high".to_owned())));
        assert_eq!(chosen(&[AgentKind::Hub, AgentKind::Codex], &[], &[GPT]), default);
        let old = Readiness::Unsupported { version: "1".into(), minimum: "2".into() };
        for claude in [signed_out(), old] {
            assert_eq!(chosen(BOTH, &[(AgentKind::Claude, claude)], &[GPT]), default);
        }
    }

    #[test]
    fn planning_is_refused_with_nothing_to_plan_on() {
        assert_eq!(chosen(&[AgentKind::Codex], &[], &[]), None);
        assert_eq!(chosen(&[AgentKind::Hub], &[], &[]), None);
        let out = [(AgentKind::Claude, signed_out()), (AgentKind::Hub, signed_out())];
        assert_eq!(chosen(BOTH, &out, &[OPUS]), None);
    }

    #[test]
    fn a_planner_thread_goes_on_while_its_agent_is_on() {
        // Whoever would be chosen now: Claude Code's stays once Hub can plan.
        assert!(keeps(Some(AgentKind::Claude), BOTH));
        assert!(!keeps(Some(AgentKind::Claude), &[AgentKind::Hub]));
        assert!(keeps(None, &[AgentKind::Hub]));
    }
}
