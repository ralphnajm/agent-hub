//! A subscription's row, as an integration's: its logo, name and how it
//! stands, with Sign in, Cancel or Sign out. A state stays one line and the
//! buttons sit at the row's end, so nothing moves as it changes.

use ar_agents::AgentKind;
use gpui::{AnyElement, App, Context, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _};
use gpui_component::button::Button;
use gpui_component::{Disableable as _, Sizable as _, Theme, h_flex};

use super::page::SettingsPage;
use super::store;
use crate::ui::subscriptions::{self, Subscription};
use ar_pi::account::Account as _;
use ar_store::settings::schema::Kind;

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
        _ => None,
    }
}

pub(super) fn logo(which: Subscription) -> gpui_component::Icon {
    match which {
        Subscription::ChatGpt => crate::ui::assets::agent_icon(AgentKind::Codex),
    }
}

fn hub_is_on() -> bool {
    store().read(|settings| settings.agent_enabled(AgentKind::Hub))
}

impl SettingsPage {
    /// What the row says: how the subscription stands.
    pub(super) fn subscription_line(&self, which: Subscription, cx: &mut App) -> (String, Tone) {
        let shared = subscriptions::global(cx);
        let state = shared.read(cx).state(which);
        if !self.detected.iter().any(|agent| agent.kind == AgentKind::Hub) {
            return ("This build came without Hub".to_owned(), Tone::Plain);
        }
        if let Some(flow) = &state.flow {
            let line = if flow.paste {
                format!("Port {} is busy: sign in, then paste the address you land on", ar_pi::account::CALLBACK_PORT)
            } else {
                "Waiting for the browser. Didn't open? Copy the link".to_owned()
            };
            return (line, if flow.paste { Tone::Warning } else { Tone::Plain });
        }
        if state.signing_out {
            return ("Signing out…".to_owned(), Tone::Plain);
        }
        if !hub_is_on() {
            return ("Enable Hub to sign in".to_owned(), Tone::Plain);
        }
        let account = &crate::chatgpt::ACCOUNT;
        if account.signed_in() {
            let line = account.email().map_or_else(|| "Signed in".to_owned(), |email| format!("Signed in as {email}"));
            return (line, Tone::Plain);
        }
        if let Some(why) = &state.failed {
            return (format!("Error: {why}"), Tone::Error);
        }
        if account.ran_out() {
            return ("Needs sign-in: it ran out".to_owned(), Tone::Warning);
        }
        ("Needs sign-in".to_owned(), Tone::Warning)
    }

    pub(super) fn render_subscription_control(&self, which: Subscription, cx: &mut Context<Self>) -> AnyElement {
        let shared = subscriptions::global(cx);
        let name = which.name();
        let button = |id: &str, label: &'static str, accessible: String| {
            Button::new(SharedString::from(format!("subscription-{id}-{name}")))
                .label(label)
                .accessibility_label(accessible)
                .small()
                .outline()
        };
        let state = shared.read(cx).state(which);
        let mut row = h_flex().gap_1();
        if let Some(flow) = &state.flow {
            let linked = flow.link.is_some();
            if flow.paste {
                let shared = shared.clone();
                row = row.child(
                    button("paste", "Paste", format!("Paste {name} address"))
                        .on_click(move |_, _, cx| shared.update(cx, |this, cx| this.paste(which, cx))),
                );
            }
            let copy = shared.clone();
            return row
                .child(
                    button("copy", "Copy link", format!("Copy {name} sign-in link"))
                        .disabled(!linked)
                        .on_click(move |_, _, cx| copy.update(cx, |this, cx| this.copy_link(which, cx))),
                )
                .child(
                    button("cancel", "Cancel", format!("Cancel {name} sign-in"))
                        .on_click(move |_, _, cx| shared.update(cx, |this, _| this.cancel(which))),
                )
                .into_any_element();
        }
        let usable = hub_is_on() && self.detected.iter().any(|agent| agent.kind == AgentKind::Hub);
        let signed_in = usable && crate::chatgpt::ACCOUNT.signed_in();
        let signing_out = state.signing_out;
        let control = if signed_in || signing_out {
            button("out", "Sign out", format!("Sign out of {name}"))
                .disabled(signing_out)
                .on_click(move |_, _, cx| shared.update(cx, |this, cx| this.sign_out(which, cx)))
        } else {
            button("in", "Sign in", format!("Sign in to {name}"))
                .disabled(!usable)
                .on_click(move |_, _, cx| shared.update(cx, |this, cx| this.sign_in(which, cx)))
        };
        row.child(control).into_any_element()
    }
}
