//! Repos' sidebar lists a repo's files only: its branches are in the dropdown beside its name, so whether
//! it listed them, and which of their sections were folded, is no longer kept in the sidebar's state.

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx, ui_state};
use serde_json::Value;

pub const SCRIPT: Script = Script { name: "2026_12_29_repo_views_without_branches", run };

const DROPPED: [&str; 2] = ["branches", "toggled"];

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let mut rows = run.read(|read| EntityRow::matching(read, ui_state::KIND, "id = 'sidebar'", &[]))?;
    let mut converted = 0;
    let views = rows.iter_mut().filter_map(|row| row.body.pointer_mut("/value/repo_views")?.as_object_mut());
    for view in views.flat_map(|views| views.values_mut()).filter_map(Value::as_object_mut) {
        let dropped = DROPPED.iter().filter(|field| view.remove(**field).is_some()).count();
        converted += usize::from(dropped > 0);
    }
    if converted > 0 {
        run.apply(&Put(&rows))?;
    }
    Ok(converted)
}

struct Put<'a>(&'a [EntityRow]);

impl Action for Put<'_> {
    fn name(&self) -> &'static str {
        "ui_state.repo_views_without_branches"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.0.iter().for_each(|row| row.put(tx, ui_state::KIND));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use serde_json::json;

    use super::*;

    #[test]
    fn a_repos_branches_go_and_where_its_graph_was_stays() {
        let hub = Hub::in_memory().unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
        let body = |view: Value, other: Value| {
            let views = json!({"/work/demo": view, "/work/other": other});
            json!({"key": "sidebar", "value": {"visible": false, "repo_views": views}})
        };
        let old = body(json!({"branches": true, "toggled": ["tags"], "commit": "1a2b"}), json!({"commit": "3c4d"}));
        hub.apply(&Actor::App, &Put(&[EntityRow { id: "sidebar".into(), body: old }])).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0, "once");
        let rows = hub.read(|read| EntityRow::matching(read, ui_state::KIND, "id = 'sidebar'", &[])).unwrap();
        assert_eq!(rows[0].body, body(json!({"commit": "1a2b"}), json!({"commit": "3c4d"})));
    }
}
