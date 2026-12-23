//! What an automation waits for is an event by its name with filters, where it was one of six fixed
//! kinds: `{"event": {"type": "task_status", "status": "done"}}` → `{"event": "ticket.status", "filters":
//! {"to": "done", "author": "me", "by": "anyone"}}`. Each keeps matching what it matched: "one of the bot's
//! tasks" was one it created, whoever it's assigned to, and its own changes counted.
//!
//! The import of a bot's old `automations.json` converts them the same way
//! (`ar_store::automation_events::convert_old_trigger`).

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Entity, Error, Refused, Tx};
use ar_store::automation_events::convert_old_trigger;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCRIPT: Script = Script { name: "2026_12_22_automation_events_with_filters", run };

const OLD: &str = "json_type(body, '$.trigger.event') = 'object'";

/// An automation as stored, read in full so every field survives.
#[derive(Deserialize, Serialize)]
#[serde(transparent)]
struct Row(Value);

impl Entity for Row {
    const KIND: &'static str = "automation";

    fn id(&self) -> String {
        let text = |key: &str| self.0[key].as_str().unwrap_or_default();
        format!("{}/{}", text("bot"), text("id"))
    }
}

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let mut rows = run.read(|read| read.filter::<Row>(OLD, &[]))?;
    rows.retain_mut(|row| row.0.get_mut("trigger").is_some_and(convert_old_trigger));
    if !rows.is_empty() {
        run.apply(&Rewrite(&rows))?;
    }
    Ok(rows.len())
}

struct Rewrite<'a>(&'a [Row]);

impl Action for Rewrite<'_> {
    fn name(&self) -> &'static str {
        "automation.events_with_filters"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.0.iter().for_each(|row| tx.put(row));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use ar_store::automations::{describe_trigger, of};
    use serde_json::json;

    use super::*;

    #[test]
    fn every_old_event_converts_once_and_the_rest_stays() {
        let hub = Hub::in_memory().unwrap();
        let on = |event: Value| json!({ "type": "on", "event": event });
        let cases = [
            (on(json!({"type": "worker_finished"})), "on thread finished by:anyone author:me"),
            (on(json!({"type": "task_status", "status": "done"})), "on ticket status to:done by:anyone author:me"),
            (on(json!({"type": "review_answered"})), "on pull request reviewed by:anyone author:me"),
            (on(json!({"type": "review_waiting"})), "on pull request waiting waiting_on:operator by:anyone"),
            (
                on(json!({"type": "files_changed", "repo": "/p", "pattern": "docs/**"})),
                "on files changed repo:/p path:docs/**",
            ),
            (on(json!({"type": "app_started"})), "on app started"),
            (json!({"type": "every", "minutes": 30}), "every 30m"),
            (json!({"type": "on", "event": "pull_request.waiting", "filters": {}}), "on pull request waiting"),
        ];
        let rows: Vec<Row> = cases
            .iter()
            .enumerate()
            .map(|(n, (trigger, _))| {
                Row(json!({
                    "bot": "hubie", "id": format!("a{}", n + 1), "name": "Watch", "trigger": trigger,
                    "action": {"type": "message", "text": "Look"}, "enabled": n != 1, "max_runs": 9, "runs": 4,
                    "last_run": 50, "created": 1,
                }))
            })
            .collect();
        hub.apply(&Actor::App, &Rewrite(&rows)).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 6);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0, "once");
        let automations = hub.read(|read| of(read, "hubie")).unwrap();
        let lines: Vec<String> =
            automations.iter().map(|a| describe_trigger(&a.trigger, &jiff::tz::TimeZone::UTC)).collect();
        assert_eq!(lines, cases.map(|(_, line)| line));
        let paused = &automations[1];
        assert_eq!((paused.enabled, paused.runs, paused.last_run, paused.max_runs), (false, 4, Some(50), Some(9)));
    }
}
