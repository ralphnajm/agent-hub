//! The usage of the providers' plans in the app: kept in the data layer
//! (`ar_data::usage`), which everything reads (the status bar, Settings, the
//! threads paused by a limit), and kept up to date by each turn's updates and
//! by the plans' connectors on the sync engine ([`crate::connectors`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, PoisonError};

use gpui::{App, AppContext as _, Context, Entity, Global};

use crate::clock::now;
use crate::connectors::{AgentConnector, PlanConnector, SharedAgent};
use crate::data::{self, Live};
use ar_agents::usage::{UsageStatus, UsageUpdate};
use ar_agents::{AgentKind, DetectedAgent, Provider, Readiness};
use ar_pi::account::Account as _;
use ar_tasks::routing::Vendor;

use crate::ui::workspace::Catalog;
use ar_data::usage::{self as stored, PlanUsage, ResetAttempt, UsageAction};
use ar_data::{Actor, Hub};
use ar_store::settings;
use ar_store::usage::UsageStore;

/// Every plan's usage, as last known; observe it to follow changes.
pub struct UsageBook {
    /// The usage as the data layer has it, copied from its live query as it changes.
    usage: Vec<PlanUsage>,
    agents: Vec<DetectedAgent>,
    /// The agents as their connectors see them.
    shared: BTreeMap<AgentKind, SharedAgent>,
    /// The live query the copy comes from, kept running.
    _usage: Entity<Live<Vec<PlanUsage>>>,
    /// Made-up usage for screenshots, which reads don't change.
    frozen: bool,
    /// Whether the sync engine was started with the agents' connectors.
    engine_started: bool,
    expanded_resets: BTreeSet<Provider>,
}

struct GlobalBook(Entity<UsageBook>);

impl Global for GlobalBook {}

impl UsageBook {
    /// Starts keeping the usage of the plans `agents` run on, from the data
    /// layer, and has their connectors read it again now.
    pub fn init(agents: Vec<DetectedAgent>, cx: &mut App) -> Entity<Self> {
        import(&data::hub(cx), &settings::usage_file(), &settings::data_dir());
        let book = Self::new_global(cx);
        book.update(cx, |book, cx| book.set_agents(agents, cx));
        book
    }

    /// The app's book, following the data layer, without the agents' connectors: for tests.
    #[cfg(all(test, unix))]
    pub fn init_without_connectors(cx: &mut App) -> Entity<Self> {
        Self::new_global(cx)
    }

    fn new_global(cx: &mut App) -> Entity<Self> {
        let usage = Live::new(&[<PlanUsage as ar_data::Entity>::KIND], stored::all, cx);
        let book = cx.new(|cx| {
            cx.observe(&usage, |this: &mut Self, usage, cx| {
                if !this.frozen {
                    this.usage.clone_from(usage.read(cx).get());
                    cx.notify();
                }
            })
            .detach();
            Self {
                usage: usage.read(cx).get().clone(),
                agents: Vec::new(),
                shared: BTreeMap::new(),
                _usage: usage.clone(),
                frozen: false,
                engine_started: false,
                expanded_resets: BTreeSet::new(),
            }
        });
        cx.set_global(GlobalBook(book.clone()));
        book
    }

    /// The app's book, once [`Self::init`] made it.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalBook>().map(|global| global.0.clone())
    }

    /// What's known of the usage of `provider`'s plan.
    pub fn status(&self, provider: Provider) -> Option<&UsageStatus> {
        self.usage(provider).map(|usage| &usage.status)
    }

    fn usage(&self, provider: Provider) -> Option<&PlanUsage> {
        self.usage.iter().find(|usage| usage.status.provider == provider)
    }

    /// The providers whose plans' usage shows, in order: `ChatGPT` with Codex
    /// on, or Hub signed in to it; Claude with Claude Code on, or with only Hub
    /// to run on it, once there's something of it.
    pub fn plans(&self) -> impl Iterator<Item = Provider> + '_ {
        let has = |kind| self.agents.iter().any(|agent| agent.kind == kind);
        let shown = move |provider: &Provider| match provider {
            Provider::ChatGpt => has(AgentKind::Codex) || (has(AgentKind::Hub) && crate::chatgpt::ACCOUNT.signed_in()),
            Provider::Claude => {
                has(AgentKind::Claude)
                    && (data::settings().read(|settings| settings.agent_enabled(AgentKind::Claude))
                        || self.status(Provider::Claude).is_some_and(|status| !status.windows.is_empty()))
            }
        };
        Provider::ALL.into_iter().filter(shown)
    }

    /// Until when Agent Hub's own agent starts no turn on `provider`'s plan.
    pub fn held_until(&self, provider: Provider) -> Option<i64> {
        self.usage(provider).and_then(|usage| usage.held_until).filter(|until| *until > now())
    }

    /// Holds Agent Hub's own agent off `provider`'s plan until `until`.
    pub fn hold(&mut self, provider: Provider, until: i64, cx: &mut Context<Self>) {
        // Shown here at once: the next turn may start before the data's copy follows.
        if let Some(usage) = self.usage.iter_mut().find(|usage| usage.status.provider == provider) {
            usage.held_until = usage.held_until.max(Some(until));
        } else {
            self.usage.push(PlanUsage { held_until: Some(until), ..PlanUsage::new(provider) });
        }
        data::apply(connector(provider), UsageAction::Hold { provider, until }, cx);
    }

    /// Whether the CLI it's read from doesn't answer usage reads.
    pub fn is_unsupported(&self, provider: Provider) -> bool {
        self.usage(provider).is_some_and(|usage| usage.unsupported)
    }

    /// Why reading the usage of `provider`'s plan failed last, if it did.
    pub fn error(&self, provider: Provider) -> Option<&str> {
        self.usage(provider).and_then(|usage| usage.error.as_deref())
    }

    pub fn reset_attempt(&self, provider: Provider) -> Option<&ResetAttempt> {
        self.usage(provider).and_then(|usage| usage.reset_attempt.as_ref())
    }

    pub fn resets_expanded(&self, provider: Provider) -> bool {
        self.expanded_resets.contains(&provider)
    }

    pub fn toggle_resets(&mut self, provider: Provider, cx: &mut Context<Self>) {
        if !self.expanded_resets.remove(&provider) {
            self.expanded_resets.insert(provider);
        }
        cx.notify();
    }

    /// Takes in what an agent said of the usage of `provider`'s plan, such as during a turn.
    pub fn record(&mut self, provider: Provider, update: UsageUpdate, cx: &mut Context<Self>) {
        if !self.frozen {
            data::apply(connector(provider), UsageAction::Record { provider, update }, cx);
        }
    }

    /// Keeps the usage of the plans `agents` run on, the ones the user has on:
    /// the sync engine runs their connectors, and the plans', which read it at once.
    pub fn set_agents(&mut self, agents: Vec<DetectedAgent>, cx: &mut Context<Self>) {
        let kinds = |agents: &[DetectedAgent]| agents.iter().map(|agent| agent.kind).collect::<Vec<_>>();
        // A running connector sees at once what changed, such as its CLI's version.
        let shared: Vec<SharedAgent> = agents
            .iter()
            .map(|agent| {
                let shared = self.shared.entry(agent.kind).or_insert_with(|| Arc::new(agent.clone().into()));
                shared.lock().unwrap_or_else(PoisonError::into_inner).clone_from(agent);
                shared.clone()
            })
            .collect();
        // The engine runs from the start, with no agents too: the app's own connectors (git) are on it.
        if kinds(&agents) != kinds(&self.agents) || !self.engine_started {
            self.engine_started = true;
            data::run_connectors(
                move || {
                    let plans = PlanConnector::all(&shared);
                    AgentConnector::all(shared).into_iter().chain(plans).collect()
                },
                cx,
            );
        }
        self.agents = agents;
        cx.notify();
    }

    /// Asks the connector to read the usage of `provider`'s plan in the background.
    pub fn refresh(&mut self, provider: Provider, cx: &mut Context<Self>) {
        // Claude's is read through Claude Code: not while its sign-in is being renewed by another run.
        if self.frozen || (provider == Provider::Claude && crate::sign_in::closed(AgentKind::Claude, cx)) {
            return;
        }
        data::apply(Actor::App, UsageAction::Refresh { provider }, cx);
    }

    /// Shows `update` as the usage of `provider`'s plan, without saving it, for screenshots.
    #[cfg(debug_assertions)]
    fn test_status(&mut self, provider: Provider, update: UsageUpdate, cx: &mut Context<Self>) {
        let mut usage = self.usage(provider).cloned().unwrap_or_else(|| PlanUsage::new(provider));
        usage.status.apply(update, now());
        self.usage.retain(|known| known.status.provider != provider);
        self.usage.push(usage);
        self.usage.sort_by_key(|usage| usage.status.provider);
        cx.notify();
    }
}

/// Who writes what's said of `provider`'s plan.
fn connector(provider: Provider) -> Actor {
    Actor::Connector { name: stored::connector(provider).to_owned() }
}

/// Brings in the usage `file` (`usage.json`) kept, once, after copying it to
/// `backup-<date>/` in `data_dir`; the file itself is left as it was.
fn import(hub: &Hub, file: &Path, data_dir: &Path) {
    if hub.read(stored::imported).unwrap_or(true) {
        return;
    }
    if file.exists() {
        let date =
            jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d").to_string();
        let backup = data_dir.join(format!("backup-{date}"));
        let copied = std::fs::create_dir_all(&backup).and_then(|()| std::fs::copy(file, backup.join("usage.json")));
        if let Err(err) = copied {
            tracing::error!("Could not back up {}, so it's not imported: {err}", file.display());
            return;
        }
    }
    let statuses = UsageStore::new(file.to_path_buf()).load().all().to_vec();
    match hub.apply(&Actor::App, &UsageAction::Import(statuses)) {
        Ok(_) => tracing::info!("Imported the plans' usage into the data layer"),
        Err(err) => tracing::error!("Could not import the plans' usage: {err}"),
    }
}

/// What a thread paused at a limit could go on with: the enabled agents, each
/// on the plan it runs on with its usage. Hub is there once for each provider
/// whose models it lists.
pub fn vendors(kinds: impl IntoIterator<Item = AgentKind>, catalog: &Catalog, cx: &App) -> Vec<Vendor> {
    let book = UsageBook::global(cx);
    let book = book.as_ref().map(|book| book.read(cx));
    let vendor = |agent, model, provider| Vendor {
        agent,
        model,
        provider,
        usage: book.and_then(|book| book.status(provider)).cloned(),
    };
    kinds
        .into_iter()
        .filter(|kind| {
            !matches!(catalog.readiness.get(kind), Some(Readiness::SignedOut { .. } | Readiness::Unsupported { .. }))
        })
        .flat_map(|agent| {
            if agent != AgentKind::Hub {
                return agent.plan(None).map(|provider| vendor(agent, None, provider)).into_iter().collect();
            }
            let models = catalog.models.get(&agent).map_or(&[][..], Vec::as_slice);
            // The first listed is the provider's newest, or its own default.
            let first = |provider| models.iter().find(|model| agent.plan(Some(&model.id)) == Some(provider));
            Provider::ALL
                .into_iter()
                .filter_map(|provider| Some(vendor(agent, Some(first(provider)?.id.clone()), provider)))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Made-up usage for screenshots: Claude with room, `ChatGPT` limited.
#[cfg(debug_assertions)]
pub fn test_usage(cx: &mut App) {
    use ar_agents::usage::{Credits, UsageWindow};
    let Some(book) = UsageBook::global(cx) else { return };
    let now = now();
    let window = |id: &str, label: &str, used, reset| UsageWindow {
        id: id.into(),
        label: label.into(),
        used_percent: used,
        resets_at: Some(now + reset),
    };
    let claude = UsageUpdate {
        plan: Some("team".into()),
        windows: vec![
            window("five_hour", "5-hour", 44., 2 * 3600 + 10 * 60),
            window("seven_day", "Weekly", 31., 3 * 86_400 + 4 * 3600),
            window("model:Fable", "Weekly Fable", 22., 3 * 86_400 + 4 * 3600),
        ],
        complete: true,
        limited: Some(false),
        credits: Some(Credits {
            enabled: true,
            used: Some(10.97),
            limit: Some(20.),
            currency: Some("USD".into()),
            used_percent: Some(54.85),
            ..Credits::default()
        }),
        ..UsageUpdate::default()
    };
    let chatgpt = UsageUpdate {
        plan: Some("team".into()),
        windows: vec![window("primary", "5-hour", 100., 47 * 60), window("secondary", "Weekly", 26., 5 * 86_400)],
        complete: true,
        limited: Some(true),
        reason: Some(ar_agents::usage::limit_text(Provider::ChatGpt, "5-hour", Some(now + 47 * 60), |at| {
            clock_time(at, now)
        })),
        ..UsageUpdate::default()
    };
    book.update(cx, |book, cx| {
        book.test_status(Provider::Claude, claude, cx);
        book.test_status(Provider::ChatGpt, chatgpt, cx);
        book.frozen = true;
    });
}

pub use ar_agents::usage::clock_time;

/// A span of `seconds` in words: `2h 10m`, `3d 4h`, `5m`, `<1m`.
pub fn span(seconds: i64) -> String {
    let minutes = seconds.max(0) / 60;
    let (days, hours, minutes) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    match (days, hours, minutes) {
        (0, 0, 0) => "<1m".to_owned(),
        (0, 0, minutes) => format!("{minutes}m"),
        (0, hours, minutes) => format!("{hours}h {minutes}m"),
        (days, hours, _) => format!("{days}d {hours}h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_json_is_imported_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("usage.json");
        let mut usage = ar_store::usage::Usage::default();
        usage.record(Provider::Claude, UsageUpdate { plan: Some("team".into()), ..UsageUpdate::default() }, 10);
        UsageStore::new(file.clone()).save(&usage).unwrap();
        let before = std::fs::read(&file).unwrap();
        let hub = Hub::in_memory().unwrap();
        import(&hub, &file, dir.path());
        let all = hub.read(stored::all).unwrap();
        assert_eq!(all[0].status.plan.as_deref(), Some("team"));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let backups: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|entry| entry.path()).collect();
        assert!(backups.iter().any(|path| path.join("usage.json").is_file()));
        // A later change to the file isn't imported again.
        std::fs::remove_file(&file).unwrap();
        import(&hub, &file, dir.path());
        assert_eq!(hub.read(stored::all).unwrap().len(), 1);
    }

    #[test]
    fn spans_read_briefly() {
        assert_eq!(span(30), "<1m");
        assert_eq!(span(5 * 60), "5m");
        assert_eq!(span(2 * 3600 + 10 * 60 + 5), "2h 10m");
        assert_eq!(span(3 * 86_400 + 4 * 3600), "3d 4h");
        assert_eq!(span(-10), "<1m");
    }

    #[test]
    fn times_today_show_only_the_clock() {
        let now = 1_796_131_652;
        assert_eq!(clock_time(now, now).len(), 5);
        assert!(clock_time(now + 3 * 86_400, now).contains(' '));
    }
}
