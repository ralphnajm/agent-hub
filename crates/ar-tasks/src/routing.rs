//! Usage information for manual continuation offers on paused threads.

use ar_agents::usage::{UsageStatus, UsageWindow};
use ar_agents::{AgentKind, Provider};

/// How much of its tightest window a plan may have used and still be offered.
const NEAR_LIMIT: f64 = 85.0;

/// An agent the user has on (installed, signed in, turned on), running on one
/// provider's plan, with what's known of that plan's usage.
#[derive(Debug, Clone, PartialEq)]
pub struct Vendor {
    pub agent: AgentKind,
    /// The model that puts it on the plan, for an agent that runs on several.
    pub model: Option<String>,
    pub provider: Provider,
    pub usage: Option<UsageStatus>,
}

impl Vendor {
    fn has_room(&self, now: i64) -> bool {
        self.usage.as_ref().is_none_or(|usage| {
            !usage.is_limited(now) && plan_windows(usage).all(|window| window.used_at(now) < NEAR_LIMIT)
        })
    }
}

fn plan_windows(usage: &UsageStatus) -> impl Iterator<Item = &UsageWindow> {
    usage.windows.iter().filter(|window| window.is_plans())
}

/// The usage limit holding a thread.
pub struct Limit {
    provider: Provider,
    window: Option<String>,
    until: Option<i64>,
    reason: Option<String>,
}

impl Limit {
    /// The limit that holds the plan of `usage` at `now`, if one does.
    pub fn of(usage: &UsageStatus, now: i64) -> Option<Self> {
        if !usage.is_limited(now) {
            return None;
        }
        let until = usage.limited_until(now);
        let window = plan_windows(usage).filter(|window| window.used_at(now) >= 100.0).max_by(|a, b| {
            (a.resets_at == until).cmp(&(b.resets_at == until)).then_with(|| a.used_at(now).total_cmp(&b.used_at(now)))
        });
        let said = usage.limited.as_ref().and_then(|limit| limit.reason.clone());
        Some(Self {
            provider: usage.provider,
            window: window.map(|window| window.label.clone()),
            until,
            reason: said.filter(|_| usage.provider == Provider::ChatGpt),
        })
    }

    /// Describes the limit, including its reset time when known.
    pub fn text(&self, clock: impl Fn(i64) -> String) -> String {
        if let Some(reason) = self.reason.as_ref().filter(|_| self.window.is_none()) {
            return reason.trim_end_matches('.').to_owned();
        }
        ar_agents::usage::limit_text(self.provider, self.window.as_deref().unwrap_or("usage"), self.until, clock)
    }
}

/// An alternative for a thread of agent `from`, paused at the limit of
/// `limited`'s plan: an agent on another plan, which has room. The thread's own
/// agent comes first, as it keeps the conversation as it is.
pub fn offer(from: AgentKind, limited: Provider, vendors: &[Vendor], now: i64) -> Option<&Vendor> {
    let mut others = vendors.iter().filter(|vendor| vendor.provider != limited && vendor.has_room(now));
    others.clone().find(|vendor| vendor.agent == from).or_else(|| others.next())
}

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;
