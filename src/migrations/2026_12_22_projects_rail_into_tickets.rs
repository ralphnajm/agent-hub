//! The Projects rail entry became part of Tickets. A saved sidebar that was on Projects opens
//! Tickets on the project that was open, or on the list of every project with none. The fold of
//! the archived projects, which the old Projects sidebar had, is dropped: they're a tab of that
//! list now. Both are values this version no longer reads.

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Entity, Error, Refused, Tx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SCRIPT: Script = Script { name: "2026_12_22_projects_rail_into_tickets", run };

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

/// Converts the `sidebar` row; whether it was in the old shape.
fn convert(sidebar: &mut Value) -> bool {
    let mut changed = false;
    if sidebar.get("section").and_then(Value::as_str) == Some("projects") {
        let page = if sidebar.get("project").is_some_and(Value::is_string) { "project" } else { "projects" };
        sidebar["section"] = json!("tasks");
        sidebar["tickets_page"] = json!(page);
        changed = true;
    }
    if let Some(expanded) = sidebar.get_mut("expanded").and_then(Value::as_array_mut) {
        let before = expanded.len();
        expanded.retain(|group| group.as_str() != Some("projects_archived"));
        changed |= expanded.len() != before;
    }
    changed
}

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let Some(mut row) = run.read(|read| read.get::<UiRow>("sidebar"))? else { return Ok(0) };
    if !convert(&mut row.value) {
        return Ok(0);
    }
    run.apply(&Rewrite(row))?;
    Ok(1)
}

struct Rewrite(UiRow);

impl Action for Rewrite {
    fn name(&self) -> &'static str {
        "ui_state.projects_rail_into_tickets"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        tx.put(&self.0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::ui_state::{SidebarSection, SidebarState, TicketsPage};
    use ar_data::{Actor, Hub};

    use super::*;

    fn converted(sidebar: Value) -> SidebarState {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Rewrite(UiRow { key: "sidebar".into(), value: sidebar })).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
        hub.read(ar_data::ui_state::read).unwrap().sidebar
    }

    #[test]
    fn a_sidebar_on_projects_opens_tickets_on_the_project() {
        let sidebar = converted(json!({"section": "projects", "project": "p3", "expanded": ["projects_archived"]}));
        assert_eq!((sidebar.section, sidebar.tickets_page), (SidebarSection::Tasks, TicketsPage::Project));
        assert_eq!(sidebar.project.as_deref(), Some("p3"));
        assert!(sidebar.expanded.is_empty());
    }

    #[test]
    fn a_sidebar_on_projects_with_none_open_lists_them() {
        let sidebar = converted(json!({"section": "projects", "project": null}));
        assert_eq!((sidebar.section, sidebar.tickets_page), (SidebarSection::Tasks, TicketsPage::Projects));
    }

    #[test]
    fn a_fold_of_archived_projects_is_dropped_elsewhere_too() {
        let sidebar = converted(json!({"section": "reviews", "expanded": ["projects_archived", "docs_archived"]}));
        assert_eq!((sidebar.section, sidebar.tickets_page), (SidebarSection::Reviews, TicketsPage::All));
        assert_eq!(sidebar.expanded.len(), 1);
    }
}
