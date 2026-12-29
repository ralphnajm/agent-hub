//! Everything that would start on Claude Code or Codex starts on Hub, on the
//! same provider's nearest model and effort (`agents::nearest`): bots, open
//! tickets no thread works on yet, and the default agent of earlier versions.
//! The two agents go off, and saved ticket views that filter by them filter by
//! provider instead.
//!
//! Threads, their transcripts and their waiting messages stay as they are, and
//! so do closed tickets and those with a thread: a thread goes on with Hub when
//! it's next written to, and its ticket with it. The shapes are those the build
//! before reads too, so it can still open the data and turn Claude Code on again.
//!
//! What a provider that isn't signed in should run, or anything before Hub's
//! models are known, is left for a later start. It starts on Hub all the same
//! (`agents::moved`).

use serde_json::{Value, json};

use ar_agents::{AgentKind, ModelOption, PermissionMode};
use ar_data::catalog::AgentOffer;
use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Reader, Refused, Tx};

use crate::agents::{Use, nearest, old_agent_hook};

pub const SCRIPT: Script = Script { name: "2026_12_29_all_work_on_hub", run };

const BOT: &str = "bot";
const TASK: &str = "task";
const SETTINGS: &str = ar_data::settings::KIND;
const UI_STATE: &str = ar_data::ui_state::KIND;

const OLD_BOTS: &str = "json_extract(body, '$.agent') IN ('claude', 'codex')";
/// Open tickets with no thread working on them, a deleted one left out.
const OLD_TICKETS: &str = "json_extract(body, '$.status') NOT IN ('done', 'cancelled') \
     AND json_extract(body, '$.agent.kind') IN ('claude', 'codex') \
     AND json_extract(body, '$.threads.executing') IS NULL AND NOT IFNULL(json_extract(body, '$.deleted'), 0)";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    // The checks of what threads from before still do have those agents on.
    if old_agent_hook().is_some() {
        return Ok(0);
    }
    let count = run.read(changes)?.len();
    if count > 0 {
        run.apply(&AllWorkOnHub)?;
    }
    Ok(count)
}

#[derive(Debug)]
struct AllWorkOnHub;

impl Action for AllWorkOnHub {
    fn name(&self) -> &'static str {
        "agents.all_work_on_hub"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let changed = changes(&tx.read()).map_err(|err| Refused::Invalid(err.to_string()))?;
        for (kind, row) in changed {
            row.put(tx, kind);
        }
        Ok(())
    }
}

/// The rows to write, as they become.
fn changes(read: &Reader<'_>) -> Result<Vec<(&'static str, EntityRow)>, Error> {
    let models = read.get::<AgentOffer>(AgentKind::Hub.id())?.map_or_default(|offer| offer.models);
    let mut changed = Vec::new();
    for mut row in EntityRow::matching(read, BOT, OLD_BOTS, &[])? {
        let Some((model, effort)) = on_hub(&row.body["agent"], &row.body, &models, Use::Chat) else { continue };
        row.body["agent"] = AgentKind::Hub.id().into();
        row.body["model"] = model;
        row.body["effort"] = effort;
        changed.push((BOT, row));
    }
    for mut row in EntityRow::matching(read, TASK, OLD_TICKETS, &[])? {
        let work = Use::Ticket { strongest: row.body["strongest"].as_bool().unwrap_or(false) };
        let agent = &row.body["agent"];
        let Some((model, effort)) = on_hub(&agent["kind"], agent, &models, work) else { continue };
        row.body["agent"] = json!({"kind": AgentKind::Hub, "model": model, "effort": effort});
        changed.push((TASK, row));
    }
    let settings = settings(read, &models)?;
    // Until now those agents asked first, which Hub never does: the app says so once.
    if !settings.is_empty() && ar_data::settings::read(read)?.permission_mode != PermissionMode::FullAccess {
        changed.push((UI_STATE, section("full_access_notice", &true.into())));
    }
    changed.extend(settings.into_iter().map(|row| (SETTINGS, row)));
    changed.extend(views(read)?.into_iter().map(|row| (UI_STATE, row)));
    Ok(changed)
}

/// The model and effort that what `named` names for `agent` is on Hub.
fn on_hub(agent: &Value, named: &Value, models: &[ModelOption], work: Use) -> Option<(Value, Value)> {
    let agent = serde_json::from_value(agent.clone()).ok()?;
    let (spec, _) = nearest(agent, named["model"].as_str(), named["effort"].as_str(), models, work)?;
    Some((spec.model.into(), spec.effort.into()))
}

/// A row of the settings or the UI state, which keep one a field.
fn section(key: &str, value: &Value) -> EntityRow {
    EntityRow { id: key.to_owned(), body: json!({"key": key, "value": value}) }
}

fn settings(read: &Reader<'_>, models: &[ModelOption]) -> Result<Vec<EntityRow>, Error> {
    let now = ar_data::settings::read(read)?;
    let mut rows = Vec::new();
    if now.agents.iter().any(|agent| *agent != AgentKind::Hub) {
        rows.push(section("agents", &json!([AgentKind::Hub])));
    }
    if let Some(chosen) = now.default_agent.filter(|agent| *agent != AgentKind::Hub) {
        rows.push(section("default_agent", &json!(AgentKind::Hub)));
        // Without one, the default is the newest Sol by itself.
        let known = nearest(chosen, None, None, models, Use::Chat).and_then(|(spec, _)| spec.model);
        let model = known.or_else(|| (chosen == AgentKind::Claude).then(|| "claude-code/default".to_owned()));
        if let Some(model) = model.filter(|_| now.default_model.is_none()) {
            rows.push(section("default_model", &model.into()));
        }
    }
    Ok(rows)
}

/// The saved filters, and the views' own, that name an agent.
fn views(read: &Reader<'_>) -> Result<Vec<EntityRow>, Error> {
    let mut rows = EntityRow::matching(read, UI_STATE, "id IN ('filters', 'quick_filters')", &[])?;
    rows.retain_mut(|row| by_provider(&mut row.body));
    Ok(rows)
}

/// Turns the agents of every filter in `value` into their providers; whether it had one.
fn by_provider(value: &mut Value) -> bool {
    match value {
        Value::Array(items) => each_by_provider(items.iter_mut()),
        Value::Object(fields) => {
            if fields.get("field").is_some_and(|field| field == "agent")
                && let Some(values) = fields.get_mut("values").and_then(Value::as_array_mut)
            {
                let mut now: Vec<Value> = Vec::new();
                for provider in values.iter().flat_map(providers_of) {
                    if !now.contains(&provider) {
                        now.push(provider);
                    }
                }
                let changed = *values != now;
                *values = now;
                return changed;
            }
            each_by_provider(fields.values_mut())
        }
        _ => false,
    }
}

/// [`by_provider`] of every one of `values`, not only up to the first that had one.
fn each_by_provider<'a>(values: impl Iterator<Item = &'a mut Value>) -> bool {
    let mut changed = false;
    for value in values {
        changed |= by_provider(value);
    }
    changed
}

/// What a filter's `value` is by provider: an agent, one of its models, or anything else as it is.
fn providers_of(value: &Value) -> Vec<Value> {
    let Some(named) = value.as_str() else { return vec![value.clone()] };
    let (agent, model) = named.split_once('/').unwrap_or((named, ""));
    match (agent, model) {
        ("codex", "") => vec!["chatgpt".into()],
        ("codex", model) => vec![format!("chatgpt/{model}").into()],
        // With the tickets on Hub that name no model.
        ("hub", "") => vec!["claude".into(), "chatgpt".into(), "default".into()],
        ("hub", model) => match AgentKind::Hub.plan(Some(model)) {
            Some(provider) => vec![format!("{}/{model}", provider.id()).into()],
            None => vec![value.clone()],
        },
        _ => vec![value.clone()],
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};

    use super::*;
    use crate::migrations::run_one;

    #[derive(Debug)]
    struct Before(Vec<(&'static str, &'static str, Value)>);

    impl Action for Before {
        fn name(&self) -> &'static str {
            "test.before_hub"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            for (kind, id, body) in &self.0 {
                EntityRow { id: (*id).to_owned(), body: body.clone() }.put(tx, kind);
            }
            Ok(())
        }
    }

    fn offer(ids: &[&str]) -> (&'static str, &'static str, Value) {
        let model = |id: &&str| json!({"id": id, "name": id, "efforts": ["low", "medium", "high", "xhigh", "max"]});
        let models: Vec<Value> = ids.iter().map(model).collect();
        ("agent_offer", "hub", json!({"agent": "hub", "models": models}))
    }

    fn all_models() -> (&'static str, &'static str, Value) {
        offer(&[
            "openai-codex/gpt-6.2-sol",
            "openai-codex/gpt-6.3-astra",
            "claude-code/default",
            "claude-code/claude-opus-5-6",
            "claude-code/claude-fable-5-2",
            "claude-code/claude-sonnet-5-6",
        ])
    }

    fn set(key: &'static str, value: &Value) -> (&'static str, &'static str, Value) {
        (SETTINGS, key, json!({"key": key, "value": value}))
    }

    fn body(hub: &Hub, kind: &str, id: &str) -> Value {
        let rows = hub.read(|read| EntityRow::matching(read, kind, "id = ?2", &[&id])).unwrap();
        rows.into_iter().next().map_or(Value::Null, |row| row.body)
    }

    fn hub_with(rows: Vec<(&'static str, &'static str, Value)>) -> Hub {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Before(rows)).unwrap();
        hub
    }

    #[test]
    fn bots_and_tickets_not_started_keep_their_provider() {
        let ticket = |kind: &str, model: Value, more: &Value| {
            let mut body = json!({"status": "to_do", "threads": {"executing": null}, "title": "Work",
                "agent": {"kind": kind, "model": model, "effort": "high"}});
            for (key, value) in more.as_object().unwrap() {
                body[key] = value.clone();
            }
            body
        };
        let executing = json!({"threads": {"executing": {"repo": "/r", "id": "w"}}});
        let untouched = [
            ("t4", ticket("claude", Value::Null, &executing)),
            ("t5", ticket("claude", "opus".into(), &json!({"status": "done"}))),
            ("t6", ticket("codex", Value::Null, &json!({"deleted": true}))),
            ("t7", json!({"status": "backlog", "title": "No agent"})),
        ];
        let thread = json!({"agent": "claude", "session_id": "s"});
        let mut rows = vec![
            all_models(),
            (BOT, "hubie", json!({"agent": "claude", "model": null, "effort": null, "thread": "b"})),
            (BOT, "gone", json!({"agent": "codex", "effort": "ultra", "deleted": 5})),
            (BOT, "trial", json!({"agent": "hub", "model": "openai-codex/gpt-6.2-sol"})),
            (TASK, "t1", ticket("claude", Value::Null, &json!({}))),
            (TASK, "t2", ticket("claude", Value::Null, &json!({"strongest": true}))),
            (TASK, "t3", ticket("codex", "gpt-5-astra".into(), &json!({"status": "backlog"}))),
            ("thread", "w", thread.clone()),
        ];
        rows.extend(untouched.iter().map(|(id, body)| (TASK, *id, body.clone())));
        let hub = hub_with(rows);
        assert_eq!(run_one(&hub, SCRIPT), 5);
        assert_eq!(run_one(&hub, SCRIPT), 0);
        let hubie = json!({"agent": "hub", "model": "claude-code/default", "effort": null, "thread": "b"});
        assert_eq!(body(&hub, BOT, "hubie"), hubie);
        let gone = json!({"agent": "hub", "model": "openai-codex/gpt-6.2-sol", "effort": "max", "deleted": 5});
        assert_eq!(body(&hub, BOT, "gone"), gone);
        for (id, model) in [
            ("t1", "claude-code/claude-sonnet-5-6"),
            ("t2", "claude-code/claude-fable-5-2"),
            ("t3", "openai-codex/gpt-6.3-astra"),
        ] {
            let ticket = body(&hub, TASK, id);
            assert_eq!(ticket["agent"], json!({"kind": "hub", "model": model, "effort": "high"}), "{id}");
            assert_eq!(ticket["title"], "Work");
        }
        for (id, before) in untouched {
            assert_eq!(body(&hub, TASK, id), before);
        }
        assert_eq!(body(&hub, "thread", "w"), thread);
    }

    #[test]
    fn a_signed_out_providers_work_waits_for_a_later_start() {
        let bot = |agent: &str| json!({"agent": agent});
        let hub = hub_with(vec![
            offer(&["openai-codex/gpt-6.2-sol"]),
            (BOT, "a", bot("claude")),
            (BOT, "b", bot("codex")),
            set("agents", &json!(["claude", "hub"])),
        ]);
        // The bot on Codex, the agents and the notice.
        assert_eq!(run_one(&hub, SCRIPT), 3);
        assert_eq!(body(&hub, BOT, "a"), bot("claude"));
        assert_eq!(run_one(&hub, SCRIPT), 0);
        hub.apply(&Actor::App, &Before(vec![all_models()])).unwrap();
        assert_eq!(run_one(&hub, SCRIPT), 1);
        assert_eq!(body(&hub, BOT, "a")["model"], "claude-code/default");
    }

    #[test]
    fn the_default_agent_becomes_its_model_unless_one_is_set() {
        for (default, set_model, expected) in [
            ("claude", None, "claude-code/default".into()),
            ("codex", None, "openai-codex/gpt-6.2-sol".into()),
            ("claude", Some("openai-codex/gpt-6.2-sol"), "openai-codex/gpt-6.2-sol".into()),
            ("hub", None, Value::Null),
        ] {
            let mut rows = vec![
                all_models(),
                set("agents", &json!(["claude", "codex", "hub"])),
                set("default_agent", &default.into()),
                set("permission_mode", &"full_access".into()),
            ];
            rows.extend(set_model.map(|model| set("default_model", &model.into())));
            let hub = hub_with(rows);
            run_one(&hub, SCRIPT);
            assert_eq!(body(&hub, SETTINGS, "agents")["value"], json!(["hub"]));
            assert_eq!(body(&hub, SETTINGS, "default_agent")["value"], "hub");
            assert_eq!(body(&hub, SETTINGS, "default_model")["value"], expected, "{default}");
            // Whoever is in Full access agreed to it already.
            assert_eq!(body(&hub, UI_STATE, "full_access_notice"), Value::Null);
            assert_eq!(run_one(&hub, SCRIPT), 0);
        }
        // In Auto, Hub's full access is news.
        let hub = hub_with(vec![set("agents", &json!(["claude"])), set("permission_mode", &"auto".into())]);
        run_one(&hub, SCRIPT);
        assert!(hub.read(ar_data::ui_state::read).unwrap().full_access_notice);
        assert_eq!(body(&hub, SETTINGS, "permission_mode")["value"], "auto");
    }

    #[test]
    fn saved_views_filter_by_provider() {
        let view = |values: Value| {
            json!({"key": "quick_filters", "value": {"tasks": {"items": [{"id": "pin-1", "filters": {"clauses": [
                {"field": "agent", "values": values}, {"field": "status", "values": ["codex"]}]}}]}}})
        };
        let before = json!(["claude/opus", "codex", "codex/gpt-6", "hub", "hub/claude-code/default", "none"]);
        let hub = hub_with(vec![(UI_STATE, "quick_filters", view(before))]);
        assert_eq!(run_one(&hub, SCRIPT), 1);
        let after = json!([
            "claude/opus",
            "chatgpt",
            "chatgpt/gpt-6",
            "claude",
            "default",
            "claude/claude-code/default",
            "none"
        ]);
        assert_eq!(body(&hub, UI_STATE, "quick_filters"), view(after));
        assert_eq!(run_one(&hub, SCRIPT), 0);
    }

    /// Every script on a copy of a real database, which it changes, printing
    /// what this one did to each row:
    /// `AGENT_HUB_DB_COPY=<copy> cargo test --bin agent-hub all_work_of_a_real -- --ignored --nocapture`.
    /// Never the live one, and never open the app on the copy: it names real
    /// repos and automations.
    #[test]
    #[ignore = "changes the copy of a real database it's given"]
    #[expect(clippy::print_stdout, reason = "a dry run says what changed, run by hand with --nocapture")]
    fn all_work_of_a_real_database_moves() {
        use crate::migrations::SCRIPTS;

        const KINDS: [&str; 7] = [BOT, TASK, SETTINGS, UI_STATE, "thread", "thread_queue", "automation"];
        let path = std::path::PathBuf::from(std::env::var_os("AGENT_HUB_DB_COPY").expect("names a copy"));
        let live = ar_store::settings::data_dir().canonicalize();
        let parent = path.parent().unwrap().canonicalize().unwrap();
        assert!(live.is_err() || live.unwrap() != parent, "that's the live database");
        let hub = Hub::open(&path).unwrap();
        let rows = || {
            let read = |kind| hub.read(|read| EntityRow::matching(read, kind, "1 = 1", &[])).unwrap();
            let of = |kind: &'static str| read(kind).into_iter().map(move |row| ((kind, row.id), row.body));
            KINDS.into_iter().flat_map(of).collect::<std::collections::BTreeMap<_, _>>()
        };
        let items = || {
            let threads = hub.read(ar_store::thread_data::all).unwrap();
            let read = |id: &str| {
                let all = hub.read(|read| ar_store::thread_data::transcript(read, id, 0..1_000_000_000)).unwrap();
                (id.to_owned(), all.len(), serde_json::to_string(&all).unwrap())
            };
            threads.iter().map(|thread| read(&thread.meta.id)).collect::<Vec<_>>()
        };
        // What the scripts before this one do isn't this move's.
        let (this, others) = SCRIPTS.split_last().unwrap();
        ar_data::data_migrations::run(&hub, others);
        let (before, said) = (rows(), items());
        let count = run_one(&hub, *this);
        let after = rows();
        let mut changed = 0;
        for key in before.keys().chain(after.keys().filter(|key| !before.contains_key(*key))) {
            let (was, is) = (before.get(key).unwrap_or(&Value::Null), &after[key]);
            if was == is {
                continue;
            }
            changed += 1;
            let agent = |body: &Value| match key.0 {
                BOT => json!([body["agent"], body["model"], body["effort"]]),
                TASK => body["agent"].clone(),
                _ => body["value"].clone(),
            };
            println!("{} {}: {} -> {}", key.0, key.1, agent(was), agent(is));
            // Only what it runs on.
            let without = |body: &Value| {
                let mut body = body.clone();
                let fields = body.as_object_mut().unwrap();
                let own: &[&str] = if key.0 == BOT { &["agent", "model", "effort"] } else { &["agent"] };
                for field in own {
                    fields.remove(*field);
                }
                body
            };
            match key.0 {
                BOT | TASK => assert_eq!(without(was), without(is), "{key:?}"),
                SETTINGS => assert!(["agents", "default_agent", "default_model"].contains(&key.1.as_str()), "{key:?}"),
                UI_STATE => {}
                _ => panic!("{key:?} changed"),
            }
        }
        assert_eq!(changed, count);
        assert!(items() == said, "a transcript changed");
        assert_eq!(run_one(&hub, *this), 0, "once");
        let left = |kind, old| hub.read(|read| EntityRow::matching(read, kind, old, &[])).unwrap().len();
        assert_eq!((left(BOT, OLD_BOTS), left(TASK, OLD_TICKETS)), (0, 0));
        println!("{count} rows changed; {} threads read the same", said.len());
    }
}
