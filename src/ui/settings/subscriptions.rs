//! A subscription's row, as an integration's: its logo, name and how it
//! stands, with Sign in, Cancel or Sign out. A state stays one line and the
//! buttons sit at the row's end, so nothing moves as it changes.

use ar_agents::AgentKind;
use gpui::{AnyElement, App, Context, Hsla, IntoElement, ParentElement as _, Styled as _};
use gpui_component::{Theme, h_flex};

use super::page::SettingsPage;
use super::store;
use crate::ui::subscriptions::{self, ClaudeAccount, Subscription};
use ar_pi::account::Account as _;
use ar_store::settings::schema::{Def, Kind};

/// How a state reads.
#[derive(Clone, Copy)]
pub(super) enum Tone {
    Plain,
    Warning,
    Error,
}

impl Tone {
    pub(super) fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Plain => theme.muted_foreground,
            Self::Warning => theme.warning,
            Self::Error => theme.danger,
        }
    }
}

/// The subscription a row is for.
pub(super) fn of(kind: &Kind) -> Option<Subscription> {
    match kind {
        Kind::Subscription("chatgpt") => Some(Subscription::ChatGpt),
        Kind::Subscription("claude") => Some(Subscription::Claude),
        _ => None,
    }
}

pub(super) fn logo(which: Subscription) -> gpui_component::Icon {
    match which {
        Subscription::ChatGpt => crate::ui::assets::agent_icon(AgentKind::Codex),
        Subscription::Claude => crate::ui::assets::agent_icon(AgentKind::Claude),
    }
}

fn hub_is_on() -> bool {
    store().read(|settings| settings.agent_enabled(AgentKind::Hub))
}

impl SettingsPage {
    /// What the row of `def` says: how the subscription stands.
    pub(super) fn subscription_line(&self, def: &Def, which: Subscription, cx: &mut App) -> (String, Tone) {
        let shared = subscriptions::global(cx);
        let this = shared.read(cx);
        let state = this.state(which);
        let plain = |line: &str| (line.to_owned(), Tone::Plain);
        let has_hub = self.detected.iter().any(|agent| agent.kind == AgentKind::Hub);
        if which == Subscription::ChatGpt && !has_hub {
            return plain("This build came without Hub");
        }
        if let Some((line, warn)) = subscriptions::waiting(which, cx) {
            return (line, if warn { Tone::Warning } else { Tone::Plain });
        }
        if state.signing_out {
            return plain("Signing out…");
        }
        if which == Subscription::ChatGpt && !hub_is_on() {
            return plain("Enable Hub to sign in");
        }
        if state.confirming {
            return ("Signs out Claude Code everywhere on this computer".to_owned(), Tone::Warning);
        }
        let failed = || state.failed.as_ref().map(|why| (format!("Error: {why}"), Tone::Error));
        let as_whom =
            |email: Option<&str>| email.map_or_else(|| "Signed in".to_owned(), |email| format!("Signed in as {email}"));
        match which {
            Subscription::ChatGpt => {
                let account = &crate::chatgpt::ACCOUNT;
                if account.signed_in() {
                    return (as_whom(account.email().as_deref()), Tone::Plain);
                }
                failed().unwrap_or_else(|| {
                    let line = if account.ran_out() { "Needs sign-in: it ran out" } else { "Needs sign-in" };
                    (line.to_owned(), Tone::Warning)
                })
            }
            Subscription::Claude => match &this.account {
                ClaudeAccount::Unread => plain("Checking…"),
                ClaudeAccount::Missing => ("Claude Code isn't installed".to_owned(), Tone::Warning),
                ClaudeAccount::Unknown => ("Error: couldn't ask Claude Code".to_owned(), Tone::Error),
                ClaudeAccount::SignedOut => failed().unwrap_or(("Needs sign-in".to_owned(), Tone::Warning)),
                // Hub runs Claude on a plan alone.
                ClaudeAccount::SignedIn { plan: None, .. } if def.id == "agents.hub.claude" => {
                    ("Signed in without a Claude plan, which Hub needs".to_owned(), Tone::Warning)
                }
                ClaudeAccount::SignedIn { email, plan } => {
                    let mut line = as_whom(email.as_deref());
                    if let Some(plan) = plan {
                        line = format!("{line} · {plan} plan");
                    }
                    (line, Tone::Plain)
                }
            },
        }
    }

    pub(super) fn render_subscription_control(
        &self,
        def: &Def,
        which: Subscription,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let usable = which == Subscription::Claude
            || (hub_is_on() && self.detected.iter().any(|agent| agent.kind == AgentKind::Hub));
        let place = subscriptions::Spot::Row { id: &def.id, usable };
        h_flex().gap_1().children(subscriptions::buttons(which, place, cx)).into_any_element()
    }
}
