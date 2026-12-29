//! Gives each thread the time it last moved in the list of chats (`moved`),
//! which went by `updated`: every save set that, so chats traded places while
//! their agents worked. It starts as `updated`, for the order they were in.

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx};

pub const SCRIPT: Script = Script { name: "2026_12_29_threads_moved", run };
const KIND: &str = "thread";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    // 0 too: a script before this one that saved a thread it read typed wrote that.
    let mut rows =
        run.read(|read| EntityRow::matching(read, KIND, "COALESCE(json_extract(body, '$.moved'), 0) = 0", &[]))?;
    for row in &mut rows {
        row.body["moved"] = row.body["updated"].clone();
    }
    if !rows.is_empty() {
        run.apply(&Moved(&rows))?;
    }
    Ok(rows.len())
}

struct Moved<'a>(&'a [EntityRow]);

impl Action for Moved<'_> {
    fn name(&self) -> &'static str {
        "thread.migrate_moved"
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
    use ar_store::thread_data::StoredThread;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_thread_keeps_its_place_and_converts_once() {
        let hub = Hub::in_memory().unwrap();
        let row = |id: &str, more: serde_json::Value| {
            let mut body = json!({
                "id": id, "repo_key": "r", "agent": "claude", "title": id, "created": 1, "updated": 7
            });
            body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            EntityRow { id: id.into(), body }
        };
        hub.apply(
            &Actor::App,
            &Moved(&[row("old", json!({})), row("typed", json!({"moved": 0})), row("new", json!({"moved": 3}))]),
        )
        .unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 2);
        let moved = |id: &str| hub.read(|read| read.get::<StoredThread>(id)).unwrap().unwrap().meta.moved;
        assert_eq!((moved("old"), moved("typed"), moved("new")), (7, 7, 3));
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
    }
}
