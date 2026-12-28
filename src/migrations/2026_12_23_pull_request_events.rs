//! Automations wait for `pull request` events now, where they were `review` ones: `review.answered` is
//! `pull_request.reviewed`, the others keep what follows the dot, and the `review:CR-3` filter is
//! `pull_request:PR-3`. The events waiting to run an automation are renamed the same way, so none is
//! lost, and name a local pull request by its new key.

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Entity, Error, Refused, Tx};
use ar_tasks::PullRequestId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCRIPT: Script = Script { name: "2026_12_23_pull_request_events", run };

const AUTOMATIONS: &str = "json_extract(body, '$.trigger.event') GLOB 'review.*'";
const PENDING: &str = "EXISTS (SELECT 1 FROM json_each(body, '$.events') \
     WHERE json_extract(value, '$.event') GLOB 'review.*')";

/// A row as stored, read in full so every field survives.
macro_rules! row {
    ($name:ident, $kind:literal, $id:literal) => {
        #[derive(Deserialize, Serialize)]
        #[serde(transparent)]
        struct $name(Value);

        impl Entity for $name {
            const KIND: &'static str = $kind;

            fn id(&self) -> String {
                let text = |key: &str| self.0[key].as_str().unwrap_or_default();
                format!("{}/{}", text("bot"), text($id))
            }
        }
    };
}

row!(Automation, "automation", "id");
row!(Pending, "automation_pending", "automation");

/// The name of the event `old`, if it was a review's.
fn renamed(old: &str) -> Option<String> {
    let what = old.strip_prefix("review.")?;
    Some(format!("pull_request.{}", if what == "answered" { "reviewed" } else { what }))
}

/// `key` as a local pull request is keyed now; a host's key stays.
fn key(key: &str) -> String {
    key.parse::<PullRequestId>().ok().filter(|id| !id.is_hosted()).map_or_else(|| key.to_owned(), |id| id.to_string())
}

/// Renames the string at `value`, if `new` has a name for it.
fn rename(value: &mut Value, new: impl Fn(&str) -> Option<String>) {
    if let Some(name) = value.as_str().and_then(new) {
        *value = Value::String(name);
    }
}

fn convert_automation(row: &mut Automation) {
    let Some(trigger) = row.0.get_mut("trigger") else { return };
    if let Some(event) = trigger.get_mut("event") {
        rename(event, renamed);
    }
    if let Some(filters) = trigger.get_mut("filters").and_then(Value::as_object_mut)
        && let Some(value) = filters.remove("review")
    {
        let value = value.as_str().map_or(value.clone(), |value| Value::String(key(value)));
        filters.insert("pull_request".to_owned(), value);
    }
}

fn convert_pending(row: &mut Pending) {
    for event in row.0.get_mut("events").and_then(Value::as_array_mut).into_iter().flatten() {
        if event["event"].as_str().and_then(renamed).is_none() {
            continue;
        }
        rename(&mut event["event"], renamed);
        rename(&mut event["item"], |item| Some(format!("pull_request:{}", key(item.strip_prefix("review:")?))));
        rename(&mut event["review"], |review| Some(key(review)));
    }
}

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let (mut automations, mut pending) =
        run.read(|read| Ok((read.filter::<Automation>(AUTOMATIONS, &[])?, read.filter::<Pending>(PENDING, &[])?)))?;
    automations.iter_mut().for_each(convert_automation);
    pending.iter_mut().for_each(convert_pending);
    let count = automations.len() + pending.len();
    if count > 0 {
        run.apply(&Rewrite { automations, pending })?;
    }
    Ok(count)
}

struct Rewrite {
    automations: Vec<Automation>,
    pending: Vec<Pending>,
}

impl Action for Rewrite {
    fn name(&self) -> &'static str {
        "automation.pull_request_events"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.automations.iter().for_each(|row| tx.put(row));
        self.pending.iter().for_each(|row| tx.put(row));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use ar_store::automation_events::Event;
    use ar_store::automation_pending::Pending as Waiting;
    use ar_store::automations::{describe_trigger, of};
    use serde_json::json;

    use super::*;

    #[test]
    fn old_triggers_and_waiting_events_are_renamed_once() {
        let hub = Hub::in_memory().unwrap();
        let cases = [
            (
                json!({"event": "review.answered", "filters": {"review": "CR-3"}}),
                "on pull request reviewed pull_request:PR-3",
            ),
            (
                json!({"event": "review.waiting", "filters": {"review": "demo#19"}}),
                "on pull request waiting pull_request:demo#19",
            ),
            (json!({"event": "review.opened", "filters": {}}), "on pull request opened"),
            (json!({"event": "ticket.status", "filters": {"to": "done"}}), "on ticket status to:done"),
        ];
        let automations = cases
            .iter()
            .enumerate()
            .map(|(n, (trigger, _))| {
                let mut trigger = trigger.clone();
                trigger["type"] = json!("on");
                Automation(json!({
                    "bot": "hubie", "id": format!("a{}", n + 1), "name": "Watch", "trigger": trigger,
                    "action": {"type": "message", "text": "Look"}, "enabled": true, "runs": 2, "created": 1,
                }))
            })
            .collect();
        let waiting = Pending(json!({
            "bot": "hubie", "automation": "a1", "events": [
                {"event": "review.answered", "item": "review:CR-3", "review": "CR-3", "at": 5, "text": "Approved."},
                {"event": "review.waiting", "item": "review:q1", "review": "demo#19", "at": 6, "text": "Waits."},
            ],
        }));
        hub.apply(&Actor::App, &Rewrite { automations, pending: vec![waiting] }).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 4);
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0, "once");

        let lines: Vec<String> = hub
            .read(|read| of(read, "hubie"))
            .unwrap()
            .iter()
            .map(|automation| describe_trigger(&automation.trigger, &jiff::tz::TimeZone::UTC))
            .collect();
        assert_eq!(lines, cases.map(|(_, line)| line));
        let waiting = hub.read(|read| read.get::<Waiting>("hubie/a1")).unwrap().unwrap();
        let of = |event: &Event| (event.event.clone(), event.pull_request_key().map(str::to_owned), event.at);
        assert_eq!(
            waiting.events.iter().map(of).collect::<Vec<_>>(),
            [
                ("pull_request.reviewed".to_owned(), Some("PR-3".to_owned()), 5),
                ("pull_request.waiting".to_owned(), Some("demo#19".to_owned()), 6),
            ]
        );
    }
}
