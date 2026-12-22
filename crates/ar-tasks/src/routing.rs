//! Usage information for manual continuation offers on paused threads.

use ar_agents::AgentKind;
use ar_agents::usage::{UsageStatus, UsageWindow};

/// How much of its tightest window an agent may have used and still be offered.
const NEAR_LIMIT: f64 = 85.0;

/// The windows that limit all of an agent's work: Claude Code's 5-hour and
/// weekly ones, Codex's primary and secondary ones. Others limit one model
/// (such as Claude Code's weekly Opus window) and don't decide the vendor.
const PLAN_WINDOWS: [&str; 4] = ["five_hour", "seven_day", "primary", "secondary"];

/// An agent the user has on (installed, signed in, turned on), with what's
/// known of its usage.
#[derive(Debug, Clone, PartialEq)]
pub struct Vendor {
    pub agent: AgentKind,
    pub usage: Option<UsageStatus>,
}

impl Vendor {
    /// Its plan windows as of `now`.
    fn windows(&self) -> impl Iterator<Item = &UsageWindow> {
        self.usage.iter().flat_map(|usage| &usage.windows).filter(|window| PLAN_WINDOWS.contains(&window.id.as_str()))
    }

    /// The plan window with the least left at `now`.
    fn tightest(&self, now: i64) -> Option<&UsageWindow> {
        self.windows().max_by(|a, b| a.used_at(now).total_cmp(&b.used_at(now)))
    }

    /// The limit that paused this agent, if known.
    pub fn limit(&self, now: i64) -> Option<Limit> {
        let usage = self.usage.as_ref().filter(|usage| usage.is_limited(now))?;
        let until = usage.limited_until(now);
        let window = self.windows().filter(|window| window.used_at(now) >= 100.0).max_by(|a, b| {
            (a.resets_at == until).cmp(&(b.resets_at == until)).then_with(|| a.used_at(now).total_cmp(&b.used_at(now)))
        });
        let reason =
            usage.limited.as_ref().and_then(|limit| limit.reason.clone()).filter(|_| self.agent == AgentKind::Codex);
        Some(Limit { window: window.map(|window| window.label.clone()), until, reason })
    }

    fn has_room(&self, now: i64) -> bool {
        self.usage.as_ref().is_none_or(|usage| !usage.is_limited(now))
            && self.tightest(now).is_none_or(|window| window.used_at(now) < NEAR_LIMIT)
    }
}

/// The usage limit holding a thread.
pub struct Limit {
    window: Option<String>,
    until: Option<i64>,
    reason: Option<String>,
}

impl Limit {
    /// Describes the limit, including its reset time when known.
    pub fn text(&self, agent: AgentKind, clock: impl Fn(i64) -> String) -> String {
        if let Some(reason) = self.reason.as_ref().filter(|_| self.window.is_none()) {
            return reason.trim_end_matches('.').to_owned();
        }
        ar_agents::usage::limit_text(agent, self.window.as_deref().unwrap_or("usage"), self.until, clock)
    }
}

/// An alternative for a paused thread, when the other enabled agent has room.
pub fn offer(from: AgentKind, vendors: &[Vendor], now: i64) -> Option<AgentKind> {
    vendors.iter().find(|vendor| vendor.agent != from && vendor.has_room(now)).map(|vendor| vendor.agent)
}

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;
