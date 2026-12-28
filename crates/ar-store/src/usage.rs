//! The plans' usage as the app kept it before the data layer: one status per
//! provider, in `usage.json` under the data folder. It's imported once.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use ar_agents::Provider;
use ar_agents::usage::{UsageStatus, UsageUpdate};

use crate::durable::{self, Migration};

/// The current version of the file.
const VERSION: u64 = 2;
/// Version 0 never existed, so the first migration is the identity.
const MIGRATIONS: &[Migration] = &[identity, by_provider];

fn identity(value: Value) -> Value {
    value
}

/// Version 1 had a status per agent: Claude Code's was Claude's plan's, Codex's `ChatGPT`'s.
fn by_provider(mut value: Value) -> Value {
    let Some(mut statuses) = value.as_object_mut().and_then(|file| file.remove("agents")) else { return value };
    for status in statuses.as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
        if let Some(agent) = status.remove("agent") {
            status.insert("provider".into(), if agent == "codex" { "chatgpt".into() } else { agent });
        }
    }
    value["plans"] = statuses;
    value
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct UsageFile {
    version: u64,
    plans: Vec<UsageStatus>,
}

/// Every plan's usage, as known.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    statuses: Vec<UsageStatus>,
}

impl Usage {
    /// What's known of the usage of `provider`'s plan.
    pub fn get(&self, provider: Provider) -> Option<&UsageStatus> {
        self.statuses.iter().find(|status| status.provider == provider)
    }

    /// Every plan's, in the order of [`Provider::ALL`].
    pub fn all(&self) -> &[UsageStatus] {
        &self.statuses
    }

    /// Takes in what was said of the usage of `provider`'s plan at `now`; returns its status after.
    pub fn record(&mut self, provider: Provider, update: UsageUpdate, now: i64) -> &UsageStatus {
        if !self.statuses.iter().any(|status| status.provider == provider) {
            self.statuses.push(UsageStatus::new(provider));
            self.statuses.sort_by_key(|status| status.provider);
        }
        let index = self.statuses.iter().position(|status| status.provider == provider).unwrap_or_default();
        self.statuses[index].apply(update, now);
        &self.statuses[index]
    }
}

/// Where the usage is kept.
#[derive(Debug, Clone)]
pub struct UsageStore {
    path: PathBuf,
}

impl UsageStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The usage as last saved; nothing when there's none yet or it can't be read.
    pub fn load(&self) -> Usage {
        let file: UsageFile = durable::read_versioned(&self.path, MIGRATIONS).or_default();
        let mut statuses = file.plans;
        statuses.sort_by_key(|status| status.provider);
        statuses.dedup_by_key(|status| status.provider);
        Usage { statuses }
    }

    pub fn save(&self, usage: &Usage) -> std::io::Result<()> {
        let file = UsageFile { version: VERSION, plans: usage.statuses.clone() };
        let json = serde_json::to_vec_pretty(&file).map_err(std::io::Error::other)?;
        durable::write_atomic(&self.path, &json)
    }
}

#[cfg(test)]
mod tests {
    use ar_agents::usage::UsageWindow;

    use super::*;

    fn update(used: f64, limited: bool) -> UsageUpdate {
        UsageUpdate {
            plan: Some("team".into()),
            windows: vec![UsageWindow {
                id: "five_hour".into(),
                label: "5-hour".into(),
                used_percent: used,
                resets_at: Some(5000),
            }],
            complete: true,
            limited: Some(limited),
            ..UsageUpdate::default()
        }
    }

    #[test]
    fn keeps_one_status_per_plan_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::new(dir.path().join("usage.json"));
        assert_eq!(store.load().all(), []);
        let mut usage = Usage::default();
        usage.record(Provider::ChatGpt, update(100.0, true), 10);
        usage.record(Provider::Claude, update(40.0, false), 11);
        let claude = usage.record(Provider::Claude, update(41.0, false), 12);
        assert_eq!(claude.read_at, 12);
        store.save(&usage).unwrap();
        let loaded = store.load();
        assert_eq!(loaded, usage);
        assert_eq!(
            loaded.all().iter().map(|status| status.provider).collect::<Vec<_>>(),
            [Provider::Claude, Provider::ChatGpt]
        );
        let codex = loaded.get(Provider::ChatGpt).unwrap();
        assert!(codex.is_limited(10));
        assert_eq!(codex.limited_until(10), Some(5000));
        let text = std::fs::read_to_string(dir.path().join("usage.json")).unwrap();
        assert!(text.contains(r#""version": 2"#));
    }

    #[test]
    fn a_status_per_agent_becomes_its_plans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        let old = r#"{"version":1,"agents":[{"agent":"claude","windows":[],"read_at":3},
            {"agent":"codex","plan":"pro","windows":[],"read_at":4}]}"#;
        std::fs::write(&path, old).unwrap();
        let usage = UsageStore::new(path).load();
        assert_eq!(usage.all().len(), 2);
        assert_eq!(usage.get(Provider::Claude).unwrap().read_at, 3);
        assert_eq!(usage.get(Provider::ChatGpt).unwrap().plan.as_deref(), Some("pro"));
    }

    #[test]
    fn sets_an_unreadable_file_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        std::fs::write(&path, "{ nope").unwrap();
        assert_eq!(UsageStore::new(path.clone()).load().all(), []);
        assert!(!path.exists());
    }
}
