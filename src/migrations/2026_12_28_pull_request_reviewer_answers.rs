//! Keep the last answer of each local reviewer. Before this it was only in
//! the timeline; GitHub's answers are read from the host at the next sync.

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Error, Refused, Tx};
use ar_tasks::PullRequest;
use ar_tasks::model::PullRequestChange;

pub const SCRIPT: Script = Script { name: "2026_12_28_pull_request_reviewer_answers", run };

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let rows = run.read(|read| {
        read.filter::<PullRequest>(
            "body ->> 'remote' IS NULL AND EXISTS (
                SELECT 1 FROM json_each(body, '$.request.timeline') WHERE value ->> 'event' = 'submitted'
            )",
            &[],
        )
    })?;
    let changed = rows.into_iter().filter_map(backfill).collect::<Vec<_>>();
    if !changed.is_empty() {
        run.apply(&Keep(&changed))?;
    }
    Ok(changed.len())
}

fn backfill(mut review: PullRequest) -> Option<PullRequest> {
    let before = review.reviewers.clone();
    let timeline = std::mem::take(&mut review.request.timeline);
    let round = timeline.iter().rposition(|event| matches!(event.what, PullRequestChange::Updated { .. })).unwrap_or(0);
    for event in &timeline[round..] {
        match &event.what {
            PullRequestChange::Submitted { verdict, .. } => review.record_reviewer_answer(&event.by, verdict),
            PullRequestChange::ReviewerAdded { party, .. } => {
                // An earlier answer didn't answer a request the reviewer hadn't received yet.
                if let Some(reviewer) = review.reviewers.iter_mut().find(|r| r.party == *party) {
                    reviewer.answer = None;
                }
            }
            _ => {}
        }
    }
    review.request.timeline = timeline;
    (before != review.reviewers).then_some(review)
}

struct Keep<'a>(&'a [PullRequest]);

impl Action for Keep<'_> {
    fn name(&self) -> &'static str {
        "review.migrate_reviewer_answers"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        for review in self.0 {
            tx.put_unobserved(review);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use ar_tasks::model::Verdict;
    use ar_tasks::{Party, Reviewer};
    use serde_json::json;

    use super::*;

    #[test]
    fn backfills_only_answers_to_the_current_round_once() {
        let hub = Hub::in_memory().unwrap();
        let review: PullRequest = serde_json::from_value(json!({
            "id": "r1", "title": "Work", "created": 1, "updated": 5,
            "on": {"type": "ticket", "ticket": "t1"}, "created_by": {"type": "app"},
            "request": {"timeline": [
                {"at": 2, "by": {"type": "operator"}, "event": "submitted", "verdict": {"type": "approved"}},
                {"at": 3, "by": {"type": "app"}, "event": "updated"},
                {"at": 4, "by": {"type": "bot", "id": "helper"}, "event": "submitted", "verdict": {"type": "approved"}},
            ]},
        }))
        .unwrap();
        let bot = Party::Bot { id: "helper".into() };
        let review =
            PullRequest { reviewers: vec![Reviewer::first(Party::operator()), Reviewer::first(bot)], ..review };
        hub.apply(&Actor::App, &Keep(&[review])).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        let saved = hub.read(|read| read.get::<PullRequest>("r1")).unwrap().unwrap();
        assert_eq!(saved.reviewers[0].answer, None);
        assert_eq!(saved.reviewers[1].answer, Some(Verdict::Approved));
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
    }
}
