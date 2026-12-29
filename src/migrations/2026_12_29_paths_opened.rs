//! What's open over a section's own page is a path now, in the UI state's `trails`: the ticket open over
//! the tickets (`task`) and the file open in the chat open last become one each. Files left open in
//! other chats close, and the width of what was read beside a chat (`review_side`) goes.

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx, ui_state};
use serde_json::{Map, Value, json};

pub const SCRIPT: Script = Script { name: "2026_12_29_paths_opened", run };

const TASK: &str = "task";
/// The rows it reads or changes.
const ROWS: &str =
    "id IN ('task', 'chat', 'bot', 'board', 'sidebar', 'repos', 'pane_widths', 'hidden_panes', 'trails')";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let rows = run.read(|read| EntityRow::matching(read, ui_state::KIND, ROWS, &[]))?;
    let before: Map<String, Value> =
        rows.into_iter().filter_map(|mut row| Some((row.id, row.body.get_mut("value")?.take()))).collect();
    let mut after = before.clone();
    if !ui_state::open_as_paths(&mut after) {
        return Ok(0);
    }
    let changed = after
        .into_iter()
        .filter(|(key, value)| before.get(key) != Some(value))
        .map(|(key, value)| EntityRow { body: json!({"key": key.clone(), "value": value}), id: key })
        .collect();
    run.apply(&Paths(changed))?;
    Ok(1)
}

struct Paths(Vec<EntityRow>);

impl Action for Paths {
    fn name(&self) -> &'static str {
        "ui_state.paths_opened"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.0.iter().for_each(|row| row.put(tx, ui_state::KIND));
        EntityRow { id: TASK.into(), body: Value::Null }.delete(tx, ui_state::KIND);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::ui_state::{PageStep, Pane, SectionPage, SidebarSection};
    use ar_data::{Actor, Hub};

    use super::*;

    /// Writes rows as they were.
    struct Old(Vec<(&'static str, Value)>);

    impl Action for Old {
        fn name(&self) -> &'static str {
            "test.old"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            for (key, value) in &self.0 {
                EntityRow { id: (*key).into(), body: json!({"key": key, "value": value}) }.put(tx, ui_state::KIND);
            }
            Ok(())
        }
    }

    #[test]
    fn what_was_open_becomes_a_path_once() {
        let hub = Hub::in_memory().unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
        let files = |path: &str| json!({"files": {"tab": "changes", "path": path, "mode": "file"}});
        let old = vec![
            (TASK, json!(12)),
            ("chat", json!(["/work/app", "t1"])),
            ("bot", Value::Null),
            ("repos", json!({"/work/app": files("src/a.rs"), "/work/other": files("b.rs")})),
            ("pane_widths", json!({"regular": {"review_side": 560.0, "chat_panel": 420.0}})),
            ("hidden_panes", json!(["review_side", "bot_upcoming"])),
        ];
        hub.apply(&Actor::App, &Old(old)).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0, "once");
        let state = hub.read(ui_state::read).unwrap();
        let tickets = &state.trails[&SidebarSection::Tasks];
        assert_eq!(
            (&tickets.page, tickets.steps.as_slice()),
            (&SectionPage::Tickets, &[PageStep::Ticket { id: 12 }][..])
        );
        let chat = &state.trails[&SidebarSection::Conversations];
        assert!(matches!(&chat.steps[..], [PageStep::File { path, .. }] if path == "src/a.rs"));
        assert_eq!(state.trails.len(), 2);
        assert!(state.repos.values().all(|repo| repo.files.as_ref().is_some_and(|files| files.mode == "file")));
        assert_eq!(state.hidden_panes, [Pane::BotUpcoming].into());
        assert_eq!(state.pane_widths.values().map(std::collections::BTreeMap::len).sum::<usize>(), 1);
    }

    #[test]
    fn with_nothing_open_only_the_old_row_goes() {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Old(vec![(TASK, Value::Null)])).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 1);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
        assert!(hub.read(ui_state::read).unwrap().trails.is_empty());
    }
}
