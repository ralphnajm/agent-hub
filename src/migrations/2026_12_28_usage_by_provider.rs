//! Usage is a plan's, not an agent's: one `plan_usage` for Claude and one for
//! `ChatGPT`, in place of a `usage` row for each of Claude Code, Codex and Hub,
//! two of which were the same `ChatGPT` plan read at different times.
//!
//! Claude's stays as it was, with until when Hub is held off it. `ChatGPT`'s is
//! the newer of Codex's and Hub's rows, with Codex's banked resets and its last
//! reset, which only Codex's had. The new rows are of a kind of their own, so
//! the build before still opens the data: it finds no usage and reads it again.

use serde_json::Value;

use ar_agents::Provider;
use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::usage::PlanUsage;
use ar_data::{Action, Error, Refused, Tx};

pub const SCRIPT: Script = Script { name: "2026_12_28_usage_by_provider", run };

const USAGE: &str = "usage";
/// Counters that had an agent's usage read again.
const REFRESH: &str = "usage_refresh";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let count = run.read(|read| {
        Ok(EntityRow::matching(read, USAGE, "1 = 1", &[])?.len()
            + EntityRow::matching(read, REFRESH, "1 = 1", &[])?.len())
    })?;
    if count > 0 {
        run.apply(&UsageByProvider)?;
    }
    Ok(count)
}

#[derive(Debug)]
struct UsageByProvider;

/// An agent's row as `provider`'s; none for one that can't be read, whose usage is read again anyway.
fn as_plan(row: &EntityRow, provider: Provider) -> Option<PlanUsage> {
    let mut body = row.body.clone();
    let status = body.get_mut("status")?.as_object_mut()?;
    status.remove("agent");
    status.insert("provider".into(), Value::from(provider.id()));
    serde_json::from_value(body)
        .inspect_err(|err| tracing::warn!("Left out the usage of {}, which can't be read: {err}", row.id))
        .ok()
}

impl Action for UsageByProvider {
    fn name(&self) -> &'static str {
        "usage.by_provider"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let invalid = |err: Error| Refused::Invalid(err.to_string());
        let rows = EntityRow::matching(&tx.read(), USAGE, "1 = 1", &[]).map_err(invalid)?;
        for provider in Provider::ALL {
            let agents: &[&str] = match provider {
                Provider::Claude => &["claude"],
                Provider::ChatGpt => &["codex", "hub"],
            };
            let old = |agent: &str| rows.iter().find(|row| row.id == agent).and_then(|row| as_plan(row, provider));
            // There's one already after a while on the build before, which wrote its own again.
            let kept = tx.read().get::<PlanUsage>(provider.id()).ok().flatten();
            let known: Vec<PlanUsage> = agents.iter().filter_map(|agent| old(agent)).chain(kept).collect();
            // Signed out, Hub's says nothing, however new it is.
            let newest = known.iter().max_by_key(|usage| (!usage.status.windows.is_empty(), usage.status.read_at));
            let Some(mut usage) = newest.cloned() else { continue };
            usage.held_until = known.iter().filter_map(|usage| usage.held_until).max();
            usage.status.limit_resets = known.iter().find_map(|usage| usage.status.limit_resets.clone());
            usage.reset_attempt = known.iter().find_map(|usage| usage.reset_attempt.clone());
            // What was to redeem it went with the agent's connector: it can't end by itself any more.
            if let Some(attempt) = usage.reset_attempt.as_mut().filter(|attempt| attempt.result.is_none()) {
                let why = "Agent Hub was updated before the reset was confirmed. Check your usage before trying again.";
                attempt.result = Some(Err(why.into()));
            }
            tx.put(&usage);
        }
        for row in rows {
            row.delete(tx, USAGE);
        }
        for row in EntityRow::matching(&tx.read(), REFRESH, "1 = 1", &[]).map_err(invalid)? {
            row.delete(tx, REFRESH);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use serde_json::json;

    use super::*;
    use crate::migrations::run_one;

    #[derive(Debug)]
    struct Before(Vec<(&'static str, &'static str, Value)>);

    impl Action for Before {
        fn name(&self) -> &'static str {
            "test.usage_by_agent"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            for (kind, id, body) in &self.0 {
                EntityRow { id: (*id).to_owned(), body: body.clone() }.put(tx, kind);
            }
            Ok(())
        }
    }

    fn usage(agent: &str, used: f64, read_at: i64, more: &Value) -> Value {
        let mut body = json!({"unsupported": false, "status": {"agent": agent, "plan": "team", "read_at": read_at,
            "windows": [{"id": "primary", "label": "5-hour", "used_percent": used, "resets_at": 9000}]}});
        for (key, value) in more.as_object().unwrap() {
            if key == "limit_resets" { body["status"][key] = value.clone() } else { body[key] = value.clone() }
        }
        body
    }

    fn codexs() -> Value {
        json!({
            "limit_resets": {"available_count": 1, "resets": [], "account_id": "a"},
            "reset_attempt": {"idempotency_key": "k", "result": {"Ok": null}, "at": 5},
        })
    }

    /// The plans' usage after the script ran on `rows`, which it does once.
    fn migrated(rows: Vec<(&'static str, &'static str, Value)>) -> Vec<PlanUsage> {
        let hub = Hub::in_memory().unwrap();
        let count = rows.iter().filter(|(kind, ..)| *kind != "plan_usage").count();
        hub.apply(&Actor::App, &Before(rows)).unwrap();
        assert_eq!(run_one(&hub, SCRIPT), count);
        assert_eq!(run_one(&hub, SCRIPT), 0);
        hub.read(ar_data::usage::all).unwrap()
    }

    #[test]
    fn both_agents_of_a_chatgpt_plan_become_one_with_the_newer_reading() {
        let held = json!({"held_until": 7000});
        for (codex_at, hub_at, used) in [(20, 30, 83.0), (30, 20, 82.0)] {
            let plans = migrated(vec![
                (USAGE, "claude", usage("claude", 14.0, 10, &held)),
                (USAGE, "codex", usage("codex", 82.0, codex_at, &codexs())),
                (USAGE, "hub", usage("hub", 83.0, hub_at, &json!({}))),
                (REFRESH, "claude", json!({"agent": "claude", "generation": 3})),
                (REFRESH, "all", json!({"at": 1})),
            ]);
            let [claude, chatgpt] = &plans[..] else { panic!("{plans:?}") };
            assert_eq!((claude.status.provider, claude.held_until), (Provider::Claude, Some(7000)));
            assert_eq!((claude.status.windows[0].used_percent, claude.status.read_at), (14.0, 10));
            assert_eq!((chatgpt.status.provider, chatgpt.held_until), (Provider::ChatGpt, None));
            assert_eq!((chatgpt.status.windows[0].used_percent, chatgpt.status.read_at), (used, 30));
            // Only Codex's had these.
            assert_eq!(chatgpt.status.limit_resets.as_ref().unwrap().available_count, 1);
            assert_eq!(chatgpt.reset_attempt.as_ref().unwrap().result, Some(Ok(())));
        }
    }

    #[test]
    fn one_agents_row_or_none_is_enough() {
        for agent in ["codex", "hub"] {
            let plans = migrated(vec![(USAGE, agent, usage(agent, 50.0, 10, &json!({})))]);
            assert_eq!(plans.len(), 1);
            assert_eq!((plans[0].status.provider, plans[0].status.read_at), (Provider::ChatGpt, 10));
        }
        assert_eq!(migrated(Vec::new()), []);
        // One that can't be read is left out, not in the way.
        assert_eq!(migrated(vec![(USAGE, "codex", json!({"status": {"agent": "codex"}}))]), []);
    }

    #[test]
    fn a_signed_out_hub_a_cut_off_reset_and_a_build_gone_back_to_lose_nothing() {
        let mut signed_out = usage("hub", 0.0, 99, &json!({}));
        signed_out["status"]["windows"] = json!([]);
        let mut codex = codexs();
        codex["reset_attempt"]["result"] = Value::Null;
        let plans = migrated(vec![(USAGE, "codex", usage("codex", 82.0, 20, &codex)), (USAGE, "hub", signed_out)]);
        assert_eq!(plans[0].status.windows[0].used_percent, 82.0);
        let attempt = plans[0].reset_attempt.as_ref().unwrap();
        assert!(matches!(&attempt.result, Some(Err(why)) if why.contains("Check your usage")));

        let mut since = usage("", 40.0, 10, &json!({"held_until": 8000}));
        since["status"]["provider"] = "claude".into();
        let plans =
            migrated(vec![("plan_usage", "claude", since), (USAGE, "claude", usage("claude", 60.0, 50, &json!({})))]);
        assert_eq!((plans[0].status.windows[0].used_percent, plans[0].held_until), (60.0, Some(8000)));
    }
}
