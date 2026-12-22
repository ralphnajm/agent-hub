//! Bots' task threads left the sidebar. A saved sidebar may still say which
//! bots' were unfolded (`{"bot": id}` among its open groups), which this
//! version can't read, and which of them was open (`bot_worker`): both are
//! dropped, and the rest stays.

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Entity, Error, Refused, Tx};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCRIPT: Script = Script { name: "2026_12_22_sidebar_without_bot_threads", run };

/// A row of the saved UI state, as stored.
#[derive(Deserialize, Serialize)]
struct UiRow {
    key: String,
    value: Value,
}

impl Entity for UiRow {
    const KIND: &'static str = ar_data::ui_state::KIND;

    fn id(&self) -> String {
        self.key.clone()
    }
}

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let Some(mut row) = run.read(|read| read.get::<UiRow>("sidebar"))? else { return Ok(0) };
    if !ar_data::ui_state::drop_bot_threads(&mut row.value) {
        return Ok(0);
    }
    run.apply(&Rewrite(row))?;
    Ok(1)
}

struct Rewrite(UiRow);

impl Action for Rewrite {
    fn name(&self) -> &'static str {
        "ui_state.sidebar_without_bot_threads"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        tx.put(&self.0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::ui_state::{SidebarGroup, SidebarSection};
    use ar_data::{Actor, Hub};
    use serde_json::json;

    use super::*;

    #[test]
    fn unfolded_bots_are_dropped_and_the_rest_of_the_sidebar_stays() {
        let hub = Hub::in_memory().unwrap();
        let sidebar = json!({
            "section": "reviews",
            "expanded": [{"bot": "scout"}, {"doc_folder": 2}, "docs_archived"],
            "bot_worker": ["/work/app", "t9"]
        });
        hub.apply(&Actor::App, &Rewrite(UiRow { key: "sidebar".into(), value: sidebar })).unwrap();
        assert!(hub.read(ar_data::ui_state::read).is_err(), "the old shape doesn't load");
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
        let sidebar = hub.read(ar_data::ui_state::read).unwrap().sidebar;
        assert_eq!(sidebar.section, SidebarSection::Reviews);
        assert_eq!(sidebar.expanded, [SidebarGroup::DocFolder(2), SidebarGroup::DocsArchived].into());
    }

    #[test]
    fn a_sidebar_saved_with_no_bots_thread_open_converts_once_too() {
        let hub = Hub::in_memory().unwrap();
        let sidebar = json!({"section": "tasks", "expanded": [], "bot_worker": null});
        hub.apply(&Actor::App, &Rewrite(UiRow { key: "sidebar".into(), value: sidebar })).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
    }
}
