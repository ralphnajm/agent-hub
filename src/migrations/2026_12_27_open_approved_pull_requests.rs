//! Local approvals with a separate branch still waiting to merge on an active ticket or
//! thread are open, not history. Apply after the branch-pair migrations, without raising news.

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Error, Refused, Tx};
use ar_store::thread_data::{StoredThread, repo_key};
use ar_store::threads::ThreadState;
use ar_tasks::{PullRequest, PullRequestOn, PullRequestStatus, Task};

pub const SCRIPT: Script = Script { name: "2026_12_27_open_approved_pull_requests", run: reopen };

fn reopen(run: &mut Run<'_>) -> Result<usize, Error> {
    let rows = run.read(|read| {
        let candidates = read.filter::<PullRequest>(
            "body ->> 'status' = 'closed' AND body ->> 'remote' IS NULL
             AND body ->> '$.request.merged' IS NULL
             AND body ->> '$.request.answer.verdict.type' IN ('approved', 'merge')
             AND body ->> '$.request.snapshot.branch' != body ->> '$.request.snapshot.base_branch'",
            &[],
        )?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let reviews = read.all::<PullRequest>()?;
        let mut open = Vec::new();
        for mut review in candidates {
            if reviews.iter().any(|other| other.on == review.on && (other.is_open() || other.id > review.id)) {
                continue;
            }
            let active = match &review.on {
                PullRequestOn::Ticket { ticket } => read.get::<Task>(&ticket.key())?.is_some_and(|task| task.is_open()),
                PullRequestOn::Thread { thread } => read.get::<StoredThread>(&thread.id)?.is_some_and(|stored| {
                    stored.repo_key == repo_key(&thread.repo) && stored.meta.state != ThreadState::Done
                }),
                PullRequestOn::Unlinked => false,
            };
            if active {
                review.status = PullRequestStatus::Open;
                open.push(review);
            }
        }
        Ok(open)
    })?;
    if !rows.is_empty() {
        run.apply(&Reopen(&rows))?;
    }
    Ok(rows.len())
}

struct Reopen<'a>(&'a [PullRequest]);

impl Action for Reopen<'_> {
    fn name(&self) -> &'static str {
        "review.migrate_open"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        for row in self.0 {
            tx.put_unobserved(row);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use ar_tasks::{NewTask, Op, Role, TaskAction};
    use serde_json::json;

    use super::*;

    #[test]
    fn reopens_only_approvals_for_active_work_once() {
        let hub = Hub::in_memory().unwrap();
        let ticket =
            TaskAction::new(Role::Operator, Op::Create(NewTask { title: "Open work".into(), ..NewTask::default() }));
        hub.apply(&Actor::Operator, &ticket).unwrap();
        let (_, tasks) = ticket.take().unwrap();
        let ticket = tasks.all().next().unwrap().id.key();
        let row = |n, ticket: &str| {
            serde_json::from_value::<PullRequest>(json!({
            "id": format!("r{n}"), "title": "Work", "created": 1, "updated": 2,
            "status": "closed", "on": {"type": "ticket", "ticket": ticket}, "created_by": {"type": "operator"},
            "request": {"answer": {"verdict": {"type": "approved"}},
                "snapshot": {"base": "a", "head": "b", "branch": "work", "base_branch": "main", "at": 1, "files": []}},
        })).unwrap()
        };
        hub.apply(&Actor::App, &Reopen(&[row(1, &ticket), row(2, "t2")])).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        hub.read(|read| {
            let reviews = read.all::<PullRequest>()?;
            assert!(reviews[0].awaits_agent_merge());
            assert!(!reviews[1].is_open());
            Ok(())
        })
        .unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
    }
}
