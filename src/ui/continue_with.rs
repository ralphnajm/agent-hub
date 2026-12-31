//! A thread goes on with another agent or model, in place, such as when its
//! agent reaches its usage limit. The thread's runner changes hands
//! ([`ThreadRunner::continue_with`]); here are what goes with it (the
//! thread's task follows to the new agent) and who may ask for it: the user
//! by picking another agent in the message box, an agent through the
//! `thread_continue_with` tool.

use gpui::{Context, Entity};

use super::workspace::WorkspaceView;
use crate::agents;
use crate::runner::{ContinueWith, ThreadRunner};
use ar_agents::AgentKind;
use ar_agents::transcript::Continued;
use ar_tasks::{AgentSpec, Op, Role, Status, Task, ThreadRef, participants, sync};

impl WorkspaceView {
    /// Carries `thread` on with the agent, model and effort of `to`, for
    /// `role`: its conversation stays, the new agent starts a session in
    /// the same folder with what the thread is about, and the task the
    /// thread works on becomes the new agent's, with an entry in its history.
    pub(crate) fn continue_thread(
        &mut self,
        thread: &ThreadRef,
        to: &ContinueWith,
        role: &Role,
        cx: &mut Context<Self>,
    ) -> Result<Continued, String> {
        let runner = self
            .load_runner(&thread.repo, &thread.id, cx)
            .ok_or_else(|| format!("Thread {} isn't there", thread.id))?;
        // The ticket it works on, if any, becomes the new agent's.
        let ticket = self.tasks.tasks().executed_by(thread);
        let task = ticket.map(|task| task.id);
        // A ticket goes on with the agent's setup for its work, unless a model is named.
        let ticket_model = ticket.and_then(|ticket| {
            let named = AgentSpec { kind: to.agent, model: to.model.clone(), effort: None };
            agents::ticket_model(&named, ticket.strongest, self.catalog.read(cx).models_of(to.agent))
        });
        // Hub's own prompt says where the scratch pad is.
        let scratch = (to.agent != AgentKind::Hub).then(|| runner.read(cx).scratch());
        let asks = task.and_then(|id| {
            let (files, history) = (ar_tasks::FileStore::app(), self.tasks.history_rows(id));
            sync::task_message(self.tasks.tasks(), id, &files, &history, scratch.as_deref())
        });
        let agents = self.agents.clone();
        let mark = runner.update(cx, |runner, cx| {
            // An agent turned on since the thread started is one it can go on with.
            runner.know_agents(&agents);
            runner.continue_with(to, asks.as_deref(), ticket_model, cx)
        })?;
        if let Some(id) = task {
            let agent = AgentSpec { kind: to.agent, model: to.model.clone(), effort: to.effort.clone() };
            let thread_agent = runner.read(cx).routing_agent(cx);
            let follow = |role: &Role, this: &mut Self| {
                let op =
                    Op::Continue { id, agent: agent.clone(), with: mark.with.clone(), reason: mark.reason.clone() };
                this.tasks.apply_with_thread_agent(role, op, thread_agent.clone())
            };
            // The thread went on; its task follows whoever asked, as the app if they can't change it.
            match follow(role, self).or_else(|err| follow(&Role::App, self).map_err(|again| format!("{err}; {again}")))
            {
                Ok(applied) => {
                    // The handoff is already sent, but its routing pick is only committed now.
                    runner.update(cx, |runner, cx| runner.begin_routing_turn(true, cx));
                    self.applied_task(&applied, cx);
                }
                Err(err) => {
                    tracing::warn!("Couldn't move task {id} to the agent thread {} goes on with: {err}", thread.id);
                }
            }
        }
        Ok(mark)
    }

    /// Carries `runner`'s thread on with who takes over, its agent no longer
    /// offered and work there for it ([`crate::runner::PassOn`]).
    pub(super) fn pass_on(&mut self, runner: &Entity<ThreadRunner>, cx: &mut Context<Self>) {
        let to = match runner.update(cx, |runner, cx| runner.take_over(cx)) {
            Some(Ok(to)) => to,
            // It stays as it is, and what waits for it: another provider's model is for someone to pick.
            Some(Err(why)) => return runner.update(cx, |runner, cx| runner.show_error(why, cx)),
            None => return,
        };
        let thread = {
            let runner = runner.read(cx);
            ThreadRef { repo: runner.cwd().to_path_buf(), id: runner.id().to_owned() }
        };
        if let Err(err) = self.continue_thread(&thread, &to, &Role::App, cx) {
            tracing::warn!("Couldn't carry thread {} on with {}: {err}", thread.id, to.agent.name());
            runner.update(cx, |runner, cx| runner.show_error(err, cx));
        }
    }

    /// Carries thread `id` on with `to` for the agent of `caller`: refused
    /// unless `caller` may reach the thread and it works for them (they're
    /// its participant, or they run its task).
    pub(super) fn continue_thread_for(
        &mut self,
        caller: &ThreadRef,
        id: &str,
        to: &ContinueWith,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let target = self.reachable_thread(caller, id)?;
        let runner = self.load_runner(&target.repo, &target.id, cx).ok_or(format!("Thread {id} isn't there"))?;
        let role = self.caller_role(caller);
        let history = self.tasks.tasks().executed_by(&target).map_or_default(|task| self.tasks.history(task.id));
        if !participants::may_continue(&role, runner.read(cx).participants(), &history) {
            return Err(format!(
                "Thread {id} doesn't work for you: only its participant (the user, or the bot whose task it is) or whoever runs its task continues it with another model"
            ));
        }
        // The runner's refusal is the operator's: an agent can't message a done thread.
        if runner.read(cx).is_done() {
            return Err(done_refusal(id, self.tasks.tasks().executed_by(&target)));
        }
        let start = if runner.read(cx).keeps_conversation(to.agent) {
            "with the conversation as it is"
        } else {
            "starting from a summary of the work so far"
        };
        let mark = self.continue_thread(&target, to, &role, cx)?;
        tracing::info!(thread = %target.id, with = %mark.with, by = %caller.id, "Continued the thread with another agent");
        let task = self
            .tasks
            .tasks()
            .executed_by(&target)
            .map_or_default(|task| format!(" Task {} is its now.", task.known_key()));
        Ok(format!(
            "Thread {id} goes on with {} in place of {}, in the same folder, {start}.{task} thread_watch tells you when it ends its turn.",
            mark.with, mark.from
        ))
    }
}

/// Why `thread_continue_with` refuses done thread `id`, and what its caller can
/// do about the work on `ticket`, the one the thread executes: `thread_send`
/// refuses a done thread, so the way on is to start the ticket again.
fn done_refusal(id: &str, ticket: Option<&Task>) -> String {
    let Some(ticket) = ticket.filter(|ticket| ticket.no_agent_starts().is_none()) else {
        return format!(
            "Thread {id} is done and can't be continued: make a ticket for what's left (task_create) and start it"
        );
    };
    let key = ticket.known_key();
    // Only a move into in_development starts it.
    let back = if ticket.status == Status::InDevelopment { "to to_do and back " } else { "back " };
    format!(
        "Thread {id} is done and can't be continued as it is: to take up its work, move {key} {back}to \
         in_development (task_update). To hand it to another model, set that model first (task_assign): the move \
         then starts it in a thread of its own"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_tasks::{NewTask, Tasks};

    #[test]
    fn a_done_threads_refusal_says_what_an_agent_can_do() {
        let mut tasks = Tasks::default();
        let new = NewTask { title: "Work".into(), ..NewTask::default() };
        let id = tasks.apply(&Role::Operator, Op::Create(new), 1).unwrap().created.unwrap();
        tasks.apply(&Role::Operator, Op::SetStatus { id, status: Status::Done, comment: None }, 2).unwrap();
        let refusal = done_refusal("w1", tasks.get(id));
        assert!(refusal.contains(&format!("move {id} back to in_development")), "{refusal}");
        assert!(refusal.contains("task_assign") && !refusal.contains("send it a message"), "{refusal}");
        // Without a ticket to start again, the work gets a new one.
        assert!(done_refusal("w1", None).contains("task_create"));
    }
}
