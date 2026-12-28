//! The plans' usage: one entity per provider, whichever agents run on its
//! plan, written by the plans' connectors (the background reads) and by each
//! turn's updates, and read by everything that shows or uses usage (the status bar, Settings, the
//! threads paused by a limit, the app's tools).

use serde::{Deserialize, Serialize};

use ar_agents::usage::{ResetRequest, UsageStatus, UsageUpdate};
use ar_agents::{AgentKind, Provider};

use crate::{Action, Actor, Entity, Reader, Refused, Tx};

/// Outbox effect for a reset the operator confirmed.
pub const APPLY_RESET: &str = "apply_limit_reset";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetAttempt {
    pub idempotency_key: String,
    /// None while the connector is working.
    pub result: Option<Result<(), String>>,
    pub at: i64,
}

/// What's known of the usage of one provider's plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanUsage {
    pub status: UsageStatus,
    /// Why reading it failed last, until a read works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The CLI it's read from doesn't answer usage reads (too old or too new).
    #[serde(default)]
    pub unsupported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_attempt: Option<ResetAttempt>,
    /// Until when (Unix seconds) Agent Hub's own agent starts no turn on this
    /// plan, having had a request charged to usage credits. Kept apart from
    /// the status: a read saying there's room doesn't lift it, and Claude
    /// Code's own threads aren't held by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_until: Option<i64>,
}

impl PlanUsage {
    pub fn new(provider: Provider) -> Self {
        Self {
            status: UsageStatus::new(provider),
            error: None,
            unsupported: false,
            reset_attempt: None,
            held_until: None,
        }
    }
}

impl Entity for PlanUsage {
    const KIND: &'static str = "plan_usage";
    fn id(&self) -> String {
        self.status.provider.id().to_owned()
    }
}

/// The name of the connector that reads `provider`'s plan.
pub fn connector(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "claude-plan",
        Provider::ChatGpt => "chatgpt-plan",
    }
}

/// An agent's id in the data: its name as the settings write it (`claude`).
pub fn key(agent: AgentKind) -> String {
    serde_json::to_value(agent).ok().and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default()
}

/// That usage was imported from `usage.json`, so it isn't again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Imported {
    pub domain: String,
    pub at: i64,
}

impl Entity for Imported {
    const KIND: &'static str = "imported";
    fn id(&self) -> String {
        self.domain.clone()
    }
}

/// The changes to usage.
#[derive(Debug, Clone, PartialEq)]
pub enum UsageAction {
    /// What was said of the usage of `provider`'s plan, such as during a turn or a read.
    Record {
        provider: Provider,
        update: UsageUpdate,
    },
    /// Reading its usage failed.
    ReadFailed {
        provider: Provider,
        error: String,
    },
    /// The CLI it's read from doesn't answer usage reads.
    Unsupported {
        provider: Provider,
    },
    /// Usage as `usage.json` kept it, once: none is replaced.
    Import(Vec<UsageStatus>),
    /// Read this plan's usage again now ([`UsageRefresh`]).
    Refresh {
        provider: Provider,
    },
    /// Holds Agent Hub's own agent off `provider`'s plan until `until` ([`PlanUsage::held_until`]).
    Hold {
        provider: Provider,
        until: i64,
    },
    ApplyReset {
        provider: Provider,
        request: ResetRequest,
        expected_count: u64,
    },
    ResetFinished {
        provider: Provider,
        idempotency_key: String,
        result: Result<(), String>,
    },
}

/// The plan's connector reads its usage again when this counter changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRefresh {
    pub provider: Provider,
    pub generation: u64,
}

impl Entity for UsageRefresh {
    const KIND: &'static str = "plan_usage_refresh";
    fn id(&self) -> String {
        self.provider.id().to_owned()
    }
}

impl Action for UsageAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Record { .. } => "usage.record",
            Self::ReadFailed { .. } => "usage.read_failed",
            Self::Unsupported { .. } => "usage.unsupported",
            Self::Import(_) => "usage.import",
            Self::Refresh { .. } => "usage.refresh",
            Self::Hold { .. } => "usage.hold",
            Self::ApplyReset { .. } => "usage.apply_reset",
            Self::ResetFinished { .. } => "usage.reset_finished",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let current = |tx: &Tx<'_>, provider: Provider| {
            tx.read().get::<PlanUsage>(provider.id()).ok().flatten().unwrap_or_else(|| PlanUsage::new(provider))
        };
        match self {
            Self::Record { provider, update } => {
                let mut usage = current(tx, *provider);
                usage.status.apply(update.clone(), tx.now());
                usage.error = None;
                usage.unsupported = false;
                tx.put(&usage);
            }
            Self::Hold { provider, until } => {
                let mut usage = current(tx, *provider);
                usage.held_until = usage.held_until.max(Some(*until));
                tx.put(&usage);
            }
            Self::ReadFailed { provider, error } => {
                let mut usage = current(tx, *provider);
                usage.error = Some(error.clone());
                tx.put(&usage);
            }
            Self::Unsupported { provider } => {
                let mut usage = current(tx, *provider);
                usage.unsupported = true;
                usage.error = None;
                usage.status.limit_resets = None;
                tx.put(&usage);
            }
            Self::Import(statuses) => {
                if tx.read().get::<Imported>("usage").ok().flatten().is_some() {
                    return Ok(());
                }
                for status in statuses {
                    if tx.read().get::<PlanUsage>(status.provider.id()).ok().flatten().is_none() {
                        tx.put(&PlanUsage { status: status.clone(), ..PlanUsage::new(status.provider) });
                    }
                }
                tx.put(&Imported { domain: "usage".into(), at: tx.now() });
            }
            Self::Refresh { provider } => {
                let previous =
                    tx.read().get::<UsageRefresh>(provider.id()).map_err(|err| Refused::Invalid(err.to_string()))?;
                let generation = previous.map_or(1, |refresh| refresh.generation.wrapping_add(1));
                tx.put(&UsageRefresh { provider: *provider, generation });
            }
            Self::ApplyReset { provider, request, expected_count } => {
                if *tx.actor() != Actor::Operator || *provider != Provider::ChatGpt {
                    return Err(Refused::NotAllowed("Only the user can apply a ChatGPT reset.".into()));
                }
                let mut usage = current(tx, *provider);
                if usage.reset_attempt.as_ref().is_some_and(|attempt| attempt.result.is_none()) {
                    return Err(Refused::Invalid("A limit reset is already in progress.".into()));
                }
                let available = usage.error.is_none()
                    && !usage.unsupported
                    && usage.status.limit_resets.as_ref().is_some_and(|resets| {
                        resets.account_id == request.account_id
                            && *expected_count > 0
                            && resets.remaining(tx.now()) == *expected_count
                            && resets.can_apply(request.credit_id.as_deref(), tx.now())
                    });
                if !available {
                    return Err(Refused::Invalid("Limit resets changed. Review usage and try again.".into()));
                }
                let payload = serde_json::to_value(request).map_err(|err| Refused::Invalid(err.to_string()))?;
                usage.reset_attempt =
                    Some(ResetAttempt { idempotency_key: request.idempotency_key.clone(), result: None, at: tx.now() });
                tx.put(&usage);
                tx.effect(connector(*provider), APPLY_RESET, payload);
            }
            Self::ResetFinished { provider, idempotency_key, result } => {
                if !matches!(tx.actor(), Actor::Connector { name } if *name == connector(*provider)) {
                    return Err(Refused::NotAllowed("Only the plan's connector can finish a reset.".into()));
                }
                let mut usage = current(tx, *provider);
                if let Some(attempt) = &mut usage.reset_attempt
                    && attempt.idempotency_key == *idempotency_key
                    && attempt.result.is_none()
                {
                    attempt.result = Some(result.clone());
                    attempt.at = tx.now();
                    tx.put(&usage);
                }
            }
        }
        Ok(())
    }
}

/// Every plan's usage, in the providers' order.
pub fn all(read: &Reader<'_>) -> Result<Vec<PlanUsage>, crate::Error> {
    let mut usage = read.all::<PlanUsage>()?;
    usage.sort_by_key(|usage| usage.status.provider);
    Ok(usage)
}

/// Whether usage was imported already.
pub fn imported(read: &Reader<'_>) -> Result<bool, crate::Error> {
    Ok(read.get::<Imported>("usage")?.is_some())
}

#[cfg(test)]
mod tests {
    use ar_agents::usage::UsageWindow;

    use super::*;
    use crate::{Actor, Hub};

    fn update(used: f64) -> UsageUpdate {
        UsageUpdate {
            plan: Some("team".into()),
            windows: vec![UsageWindow {
                id: "five_hour".into(),
                label: "5-hour".into(),
                used_percent: used,
                resets_at: None,
            }],
            complete: true,
            ..UsageUpdate::default()
        }
    }

    fn claude(read: &Reader<'_>) -> PlanUsage {
        read.get::<PlanUsage>("claude").unwrap().unwrap()
    }

    #[test]
    fn readings_failures_and_unsupported_clis_are_kept_per_plan() {
        let hub = Hub::in_memory().unwrap();
        let connector = Actor::Connector { name: "claude-plan".into() };
        hub.apply(&connector, &UsageAction::ReadFailed { provider: Provider::Claude, error: "timed out".into() })
            .unwrap();
        assert_eq!(hub.read(|read| Ok(claude(read))).unwrap().error.as_deref(), Some("timed out"));
        hub.apply(&connector, &UsageAction::Record { provider: Provider::Claude, update: update(42.) }).unwrap();
        let usage = hub.read(|read| Ok(claude(read))).unwrap();
        assert_eq!((usage.error, usage.status.windows[0].used_percent), (None, 42.));
        hub.apply(&connector, &UsageAction::Unsupported { provider: Provider::ChatGpt }).unwrap();
        let all = hub.read(all).unwrap();
        assert_eq!(
            all.iter().map(|usage| usage.status.provider).collect::<Vec<_>>(),
            [Provider::Claude, Provider::ChatGpt]
        );
        assert!(all[1].unsupported);
    }

    #[test]
    fn the_import_runs_once_and_keeps_what_was_read_since() {
        let hub = Hub::in_memory().unwrap();
        let mut old = UsageStatus::new(Provider::Claude);
        old.plan = Some("old".into());
        let mut chatgpt = UsageStatus::new(Provider::ChatGpt);
        chatgpt.plan = Some("pro".into());
        hub.apply(
            &Actor::Connector { name: "claude-plan".into() },
            &UsageAction::Record { provider: Provider::Claude, update: update(10.) },
        )
        .unwrap();
        hub.apply(&Actor::App, &UsageAction::Import(vec![old.clone(), chatgpt])).unwrap();
        let all = hub.read(all).unwrap();
        // The fresher reading stays; the plan it hadn't read comes in.
        assert_eq!(all[0].status.plan.as_deref(), Some("team"));
        assert_eq!(all[1].status.plan.as_deref(), Some("pro"));
        assert!(hub.read(imported).unwrap());
        // Again, it does nothing.
        let applied = hub.apply(&Actor::App, &UsageAction::Import(vec![old])).unwrap();
        assert_eq!(applied.changes.changes.len(), 0);
    }

    fn chatgpt_resets() -> UsageUpdate {
        UsageUpdate {
            limit_resets: Some(ar_agents::usage::LimitResets {
                available_count: 2,
                resets: ["one", "two"]
                    .map(|id| ar_agents::usage::LimitReset {
                        id: Some(id.into()),
                        windows: vec!["Full reset (Weekly + 5 hr)".into()],
                        expires_at: None,
                        count: 1,
                        can_apply: true,
                    })
                    .into(),
                account_id: Some("account".into()),
                apply_next: false,
            }),
            ..update(100.)
        }
    }

    fn apply(credit: &str, expected_count: u64, key: &str) -> UsageAction {
        UsageAction::ApplyReset {
            provider: Provider::ChatGpt,
            request: ResetRequest {
                account_id: Some("account".into()),
                credit_id: Some(credit.into()),
                idempotency_key: key.into(),
            },
            expected_count,
        }
    }

    fn chatgpt(read: &Reader<'_>) -> PlanUsage {
        read.get::<PlanUsage>("chatgpt").unwrap().unwrap()
    }

    #[test]
    fn a_confirmed_reset_goes_out_once_and_its_outcome_is_kept() {
        let hub = Hub::in_memory().unwrap();
        let connector = Actor::Connector { name: "chatgpt-plan".into() };
        hub.apply(&connector, &UsageAction::Record { provider: Provider::ChatGpt, update: chatgpt_resets() }).unwrap();
        // Only the user spends a reset, and only one the plan still lists, as many as the dialog said.
        assert!(hub.apply(&Actor::App, &apply("one", 2, "a")).is_err());
        assert!(hub.apply(&Actor::Operator, &apply("gone", 2, "a")).is_err());
        assert!(hub.apply(&Actor::Operator, &apply("one", 3, "a")).is_err());
        assert_eq!(hub.pending_effects("chatgpt-plan").unwrap().len(), 0);
        hub.apply(&Actor::Operator, &apply("one", 2, "a")).unwrap();
        let effects = hub.pending_effects("chatgpt-plan").unwrap();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].kind, APPLY_RESET);
        assert_eq!(effects[0].payload["credit_id"], "one");
        // A second click while it's applying is refused.
        assert!(hub.apply(&Actor::Operator, &apply("two", 2, "b")).is_err());
        let attempt = hub.read(|read| Ok(chatgpt(read))).unwrap().reset_attempt.unwrap();
        assert_eq!((attempt.idempotency_key.as_str(), attempt.result), ("a", None));
        // Only the connector finishes it, and only the attempt it took.
        let finished = |key: &str| UsageAction::ResetFinished {
            provider: Provider::ChatGpt,
            idempotency_key: key.into(),
            result: Err("No ChatGPT usage window is eligible for a reset.".into()),
        };
        assert!(hub.apply(&Actor::Operator, &finished("a")).is_err());
        hub.apply(&connector, &finished("b")).unwrap();
        assert_eq!(hub.read(|read| Ok(chatgpt(read))).unwrap().reset_attempt.unwrap().result, None);
        hub.apply(&connector, &finished("a")).unwrap();
        let attempt = hub.read(|read| Ok(chatgpt(read))).unwrap().reset_attempt.unwrap();
        assert_eq!(attempt.result, Some(Err("No ChatGPT usage window is eligible for a reset.".into())));
        // Then another one can go.
        hub.apply(&Actor::Operator, &apply("two", 2, "b")).unwrap();
    }
}
