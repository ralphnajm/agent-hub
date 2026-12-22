//! The sign-in gate, the app's part: while an agent's stored sign-in is about
//! to expire, one of its starts or turns goes through at a time, so that
//! several processes don't renew it at once and fail each other's turns
//! (`ar_agents::sign_in::Gate` has the rule). The app never touches the
//! agent's files or the renewal itself: the one let through renews it under
//! the agent's own lock, and those after it find it fresh.

use std::collections::HashMap;
use std::time::Duration;

use ar_agents::AgentKind;
use ar_agents::sign_in::{Admit, Gate};
use gpui::{App, Global, Task, WeakEntity};

use crate::clock::now;
use crate::runner::ThreadRunner;

/// How often what waits looks at the gate again.
const TICK: Duration = Duration::from_secs(2);
/// How long a read of the stored expiry is kept, in seconds.
const EXPIRY_KEPT: i64 = 5;

#[derive(Default)]
pub struct SignInGate {
    gates: HashMap<AgentKind, Gate>,
    waiting: Vec<(AgentKind, WeakEntity<ThreadRunner>)>,
    expiries: HashMap<AgentKind, (i64, Option<i64>)>,
    timer: Option<Task<()>>,
    /// Where the expiry comes from; tests give their own.
    source: Option<fn(AgentKind) -> Option<i64>>,
}

impl Global for SignInGate {}

/// The stored sign-in's expiry as the agent's adapter reads it from the user's home.
fn stored_expiry(kind: AgentKind) -> Option<i64> {
    let home = std::env::home_dir()?;
    crate::agents::adapter(kind)?.sign_in_expiry(&home)
}

impl SignInGate {
    fn expiry(&mut self, kind: AgentKind) -> Option<i64> {
        let now = now();
        if let Some((read, expiry)) = self.expiries.get(&kind)
            && now - read < EXPIRY_KEPT
        {
            return *expiry;
        }
        let expiry = self.source.unwrap_or(stored_expiry)(kind);
        self.expiries.insert(kind, (now, expiry));
        expiry
    }

    #[cfg(all(test, unix))]
    pub fn set_source(cx: &mut App, source: fn(AgentKind) -> Option<i64>) {
        let gate = cx.default_global::<Self>();
        gate.source = Some(source);
        gate.expiries.clear();
        gate.gates.clear();
        gate.waiting.clear();
    }
}

/// Whether something of `kind`'s agent may start a session or send a turn now.
/// When it may, the caller tells the gate when it reached the API ([`reached_api`]).
pub fn admit(kind: AgentKind, cx: &mut App) -> bool {
    let gate = cx.default_global::<SignInGate>();
    let expiry = gate.expiry(kind);
    gate.gates.entry(kind).or_default().admit(now(), expiry) == Admit::Go
}

/// What went through reached the agent's API: the next waits no longer.
pub fn reached_api(kind: AgentKind, cx: &mut App) {
    if let Some(gate) = cx.default_global::<SignInGate>().gates.get_mut(&kind) {
        gate.reached_api();
    }
}

/// Whether a start or turn of `kind`'s agent would wait now, for what the app
/// can do later (such as reading its usage).
pub fn closed(kind: AgentKind, cx: &mut App) -> bool {
    let gate = cx.default_global::<SignInGate>();
    let expiry = gate.expiry(kind);
    gate.gates.get(&kind).is_some_and(|gate| gate.closed(now(), expiry))
}

/// Has `runner` told when the gate lets it go: its [`ThreadRunner::release_gated`].
pub fn wait(kind: AgentKind, runner: WeakEntity<ThreadRunner>, cx: &mut App) {
    let gate = cx.default_global::<SignInGate>();
    if !gate.waiting.iter().any(|(_, waiting)| *waiting == runner) {
        gate.waiting.push((kind, runner));
    }
    if gate.timer.is_none() {
        let timer = cx.spawn(async |cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if cx.update(wake) {
                    break;
                }
            }
        });
        cx.default_global::<SignInGate>().timer = Some(timer);
    }
}

/// Wakes those the gate lets go, one at a time while it's closed. True once nothing waits.
fn wake(cx: &mut App) -> bool {
    loop {
        let gate = cx.default_global::<SignInGate>();
        gate.waiting.retain(|(_, runner)| runner.upgrade().is_some());
        if gate.waiting.is_empty() {
            gate.timer = None;
            return true;
        }
        let now = now();
        let ready = gate.waiting.clone().into_iter().position(|(kind, _)| {
            let expiry = gate.expiry(kind);
            gate.gates.entry(kind).or_default().tick(now, expiry)
        });
        let Some(at) = ready else { return false };
        let (_, runner) = cx.default_global::<SignInGate>().waiting.remove(at);
        if let Some(runner) = runner.upgrade() {
            runner.update(cx, ThreadRunner::release_gated);
        }
    }
}
