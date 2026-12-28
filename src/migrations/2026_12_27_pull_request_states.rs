//! Ticket cancellation closes its pull request. Approvals with a separate branch still waiting
//! to merge on an active ticket or thread are open, not history. Neither conversion is news.

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx};
use ar_store::thread_data::{StoredThread, repo_key};
use ar_store::threads::ThreadState;
use ar_tasks::{CodeReview, ReviewOn, ReviewStatus, Task};
use serde_json::json;

pub const CLOSED: Script = Script { name: "2026_12_27_close_cancelled_pull_requests", run: close };
pub const OPEN: Script = Script { name: "2026_12_27_open_approved_pull_requests", run: reopen };
const KIND: &str = "review";

fn close(run: &mut Run<'_>) -> Result<usize, Error> {
    let mut rows = run.read(|read| EntityRow::matching(read, KIND, "body ->> 'status' = 'cancelled'", &[]))?;
    for row in &mut rows {
        let updated = row.body["updated"].clone();
        row.body["status"] = json!("closed");
        row.body["request"]["answer"] = json!(null);
        let timeline = &mut row.body["request"]["timeline"];
        if !timeline.is_array() {
            *timeline = json!([]);
        }
        let timeline = timeline.as_array_mut().expect("an array");
        if !timeline.iter().any(|event| event["event"] == "cancelled") {
            timeline.push(json!({"at": updated, "by": {"type": "app"}, "event": "cancelled"}));
        }
    }
    if !rows.is_empty() {
        run.apply(&Close(&rows))?;
    }
    Ok(rows.len())
}

struct Close<'a>(&'a [EntityRow]);

impl Action for Close<'_> {
    fn name(&self) -> &'static str {
        "review.migrate_closed"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        tx.unobserved();
        for row in self.0 {
            row.put(tx, KIND);
        }
        Ok(())
    }
}

fn reopen(run: &mut Run<'_>) -> Result<usize, Error> {
    let rows = run.read(|read| {
        let candidates = read.filter::<CodeReview>(
            "body ->> 'status' = 'closed' AND body ->> 'remote' IS NULL
             AND body ->> '$.request.merged' IS NULL
             AND body ->> '$.request.answer.verdict.type' IN ('approved', 'merge')
             AND body ->> '$.request.snapshot.branch' != body ->> '$.request.snapshot.base_branch'",
            &[],
        )?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let reviews = read.all::<CodeReview>()?;
        let mut open = Vec::new();
        for mut review in candidates {
            if reviews.iter().any(|other| other.on == review.on && (other.is_open() || other.id > review.id)) {
                continue;
            }
            let active = match &review.on {
                ReviewOn::Ticket { ticket } => read.get::<Task>(&ticket.key())?.is_some_and(|task| task.is_open()),
                ReviewOn::Thread { thread } => read.get::<StoredThread>(&thread.id)?.is_some_and(|stored| {
                    stored.repo_key == repo_key(&thread.repo) && stored.meta.state != ThreadState::Done
                }),
                ReviewOn::Unlinked => false,
            };
            if active {
                review.status = ReviewStatus::Open;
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

struct Reopen<'a>(&'a [CodeReview]);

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

    use super::*;

    #[test]
    fn closed_and_approved_rows_convert_once_without_news() {
        let hub = Hub::in_memory().unwrap();
        let ticket =
            TaskAction::new(Role::Operator, Op::Create(NewTask { title: "Open work".into(), ..NewTask::default() }));
        hub.apply(&Actor::Operator, &ticket).unwrap();
        let (_, tasks) = ticket.take().unwrap();
        let ticket = tasks.all().next().unwrap().id;
        let row = |n, status, on| EntityRow {
            id: format!("r{n}"),
            body: json!({
                "id": format!("r{n}"), "title": "Work", "created": 1, "updated": 2,
                "status": status, "on": on, "created_by": {"type": "operator"},
                "request": {"answer": {"verdict": {"type": "approved"}},
                    "snapshot": {"base": "a", "head": "b", "branch": "work", "base_branch": "main", "at": 1, "files": []}},
            }),
        };
        let rows = [
            row(1, "cancelled", json!({"type": "ticket", "ticket": "t2"})),
            row(2, "closed", json!({"type": "ticket", "ticket": ticket})),
            row(3, "closed", json!({"type": "ticket", "ticket": "t2"})),
        ];
        hub.apply(&Actor::App, &Close(&rows)).unwrap();
        assert_eq!(super::super::run_one(&hub, CLOSED), 1);
        assert_eq!(super::super::run_one(&hub, OPEN), 1);
        let reviews = hub.read(|read| read.all::<CodeReview>()).unwrap();
        assert!(reviews[0].closed_with_ticket());
        assert!(reviews[1].awaits_agent_merge());
        assert!(!reviews[2].is_open());
        assert_eq!(super::super::run_one(&hub, CLOSED), 0);
        assert_eq!(super::super::run_one(&hub, OPEN), 0);
    }
}
