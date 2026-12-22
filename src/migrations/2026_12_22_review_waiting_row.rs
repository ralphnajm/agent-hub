//! The note of which reviews wait on the operator goes: that one starts to is an event raised with the change
//! itself now (`ar_tasks::events`), so nothing reads the `review_waiting` row any more.

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx};

pub const SCRIPT: Script = Script { name: "2026_12_22_review_waiting_row", run };

const KIND: &str = "review_waiting";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let rows = run.read(|read| EntityRow::matching(read, KIND, "1 = 1", &[]))?;
    if !rows.is_empty() {
        run.apply(&Remove(&rows))?;
    }
    Ok(rows.len())
}

struct Remove<'a>(&'a [EntityRow]);

impl Action for Remove<'_> {
    fn name(&self) -> &'static str {
        "review.forget_waiting"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.0.iter().for_each(|row| row.delete(tx, KIND));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use serde_json::json;

    use super::*;

    struct Put(EntityRow);

    impl Action for Put {
        fn name(&self) -> &'static str {
            "test.put"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            self.0.put(tx, KIND);
            Ok(())
        }
    }

    #[test]
    fn the_note_goes_once() {
        let hub = Hub::in_memory().unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
        let noted = EntityRow { id: "operator".into(), body: json!({ "reviews": ["r1", "q2"] }) };
        hub.apply(&Actor::App, &Put(noted)).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0, "once");
    }
}
