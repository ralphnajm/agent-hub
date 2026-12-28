//! A pull request cancelled with its ticket is closed. Keep the reason in its timeline,
//! without announcing a new closure. Run before the older scripts read the rows typed.

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx};
use serde_json::json;

pub const SCRIPT: Script = Script { name: "2026_12_27_close_cancelled_pull_requests", run: close };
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

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use ar_tasks::PullRequest;

    use super::*;

    #[test]
    fn keeps_the_reason_for_closing_and_converts_once() {
        let hub = Hub::in_memory().unwrap();
        let row = EntityRow {
            id: "r1".into(),
            body: json!({
                "id": "r1", "title": "Work", "created": 1, "updated": 2,
                "status": "cancelled", "on": {"type": "ticket", "ticket": "t2"},
                "created_by": {"type": "operator"},
            }),
        };
        hub.apply(&Actor::App, &Close(&[row])).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        let review = hub.read(|read| read.get::<PullRequest>("r1")).unwrap().unwrap();
        assert!(review.closed_with_ticket());
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
    }
}
