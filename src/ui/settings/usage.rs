//! A provider's usage in Settings > Models, under its account: a meter for each of its plan's periods,
//! its credits, and whether it's limited; read from the app's local copy ([`UsageBook`]).

use gpui::{AnyElement, App, IntoElement, ParentElement as _, SharedString, Styled as _, div};
use gpui_component::{ActiveTheme as _, v_flex};

use super::page::SettingsPage;
use crate::clock::now;
use crate::ui::parts::settings_note;
use crate::ui::sizes::space;
use crate::ui::usage_meter::meters;
use crate::usage::{UsageBook, clock_time};
use ar_agents::Provider;
use ar_agents::usage::Credits;

impl SettingsPage {
    /// The usage of `provider`'s plan, under its sign-in; none while there's nothing of it.
    pub(super) fn render_usage(provider: Provider, cx: &App) -> Option<AnyElement> {
        let book = UsageBook::global(cx)?;
        let book = book.read(cx);
        if !book.plans().any(|plan| plan == provider) {
            return None;
        }
        let (now, status) = (now(), book.status(provider));
        let missing = match status {
            _ if book.is_unsupported(provider) => Some("Usage not available for this CLI version"),
            None => Some("Usage not read yet"),
            Some(status) if status.windows.is_empty() => Some("No plan limits reported"),
            Some(_) => None,
        };
        let limited = status.filter(|status| status.is_limited(now)).map(|status| {
            let until = status.limited_until(now).map_or_else(
                || "Limited until it resets".to_owned(),
                |until| format!("Limited until {}", clock_time(until, now)),
            );
            div().text_color(cx.theme().danger).child(until)
        });
        let shown = status.filter(|_| missing.is_none());
        let credits = status.and_then(|status| status.credits.as_ref()).filter(|credits| credits.enabled);
        let error = book.error(provider).map(|error| format!("Couldn't read the usage: {error}"));
        // As far under the account as from each other.
        let usage = v_flex()
            .pt(space::XS)
            .gap(space::M)
            .children(limited)
            .children(shown.into_iter().flat_map(|status| meters(status, now, cx)))
            .children(crate::ui::usage_resets::section(provider, status, now, cx))
            .children(missing.map(|missing| settings_note(missing, cx)))
            .children(credits.map(|credits| settings_note(credits_words(credits), cx)))
            .children(error.map(|error| settings_note(SharedString::from(error), cx).text_color(cx.theme().danger)));
        Some(usage.into_any_element())
    }

    /// The plan `provider`'s usage is of, as it was read.
    pub(super) fn plan_of(provider: Provider, cx: &App) -> Option<String> {
        UsageBook::global(cx)?.read(cx).status(provider)?.plan.clone()
    }
}

fn credits_words(credits: &Credits) -> String {
    match (credits.used, credits.limit) {
        (Some(used), Some(limit)) => {
            let currency = credits.currency.as_deref().unwrap_or_default();
            format!("Credits: {used:.2} of {limit:.2} {currency} used").replace("  ", " ")
        }
        _ => credits.balance.map_or_else(|| "Credits on".to_owned(), |balance| format!("Credits: {balance:.2} left")),
    }
}
