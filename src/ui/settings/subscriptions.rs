//! A subscription's row, as an integration's: its logo, name and how it
//! stands, with Sign in, Cancel or Sign out. A state stays one line and the
//! buttons sit at the row's end, so nothing moves as it changes.

use ar_agents::AgentKind;
use gpui::{AnyElement, App, Context, IntoElement, ParentElement as _, Styled as _};
use gpui_component::h_flex;

use super::page::SettingsPage;
use crate::ui::subscriptions::{self, Provider, Tone};
use ar_store::settings::schema::{Def, Kind};

/// The subscription a row is for.
pub(super) fn of(kind: &Kind) -> Option<Provider> {
    match kind {
        Kind::Subscription("chatgpt") => Some(Provider::ChatGpt),
        Kind::Subscription("claude") => Some(Provider::Claude),
        _ => None,
    }
}

impl SettingsPage {
    /// Whether signing in to `which` leads anywhere: `ChatGPT`'s goes through Hub's helper.
    fn can_sign_in(&self, which: Provider) -> bool {
        which == Provider::Claude || self.detected.iter().any(|agent| agent.kind == AgentKind::Hub)
    }

    /// What the row of `which` says: how the subscription stands.
    pub(super) fn subscription_line(&self, which: Provider, cx: &App) -> (String, Tone) {
        if !self.can_sign_in(which) {
            return ("This build came without Hub".to_owned(), Tone::Plain);
        }
        let (line, tone) = subscriptions::line(which, cx);
        // Claude's sign-in names its plan; ChatGPT's comes with its usage.
        let signed_in = which == Provider::ChatGpt && line.starts_with("Signed in");
        match Self::plan_of(which, cx).filter(|_| signed_in) {
            Some(plan) => (format!("{line} · {plan} plan"), tone),
            None => (line, tone),
        }
    }

    pub(super) fn render_subscription_control(&self, def: &Def, which: Provider, cx: &mut Context<Self>) -> AnyElement {
        let place = subscriptions::Spot::Row { id: &def.id, usable: self.can_sign_in(which) };
        h_flex().gap_1().children(subscriptions::buttons(which, place, cx)).into_any_element()
    }
}
