//! What Agent Hub downloads to run Claude Code, in a row of Claude's group: only while it's downloaded or
//! couldn't be, and until the tab closes, so that nothing moves as it's done.

use ar_agents::AgentKind;
use gpui::{AnyElement, App, Context, IntoElement as _, Styled as _, px};
use gpui_component::button::Button;
use gpui_component::{ActiveTheme as _, Sizable as _};

use super::page::SettingsPage;
use crate::claude_sdk::{self, Pending};
use crate::ui::outcomes::{Outcome, say};
use crate::ui::parts::{SettingRow, settings_line};

const LABEL: &str = "Claude Code add-on";

impl SettingsPage {
    /// What Claude Code still needs; nothing where it isn't installed.
    pub(super) fn sdk_pending(&self, cx: &App) -> Option<Pending> {
        let installed = self.detected.iter().any(|agent| agent.kind == AgentKind::Claude && !agent.is_missing());
        self.sdk.read(cx).get().clone().filter(|_| installed)
    }

    pub(super) fn render_sdk(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pending = self.sdk_pending(cx);
        self.sdk_shown |= pending.is_some();
        if !self.sdk_shown {
            return None;
        }
        let failed = pending.as_ref().and_then(|pending| pending.failed.as_deref());
        let hint = match (&pending, failed) {
            (_, Some(reason)) => claude_sdk::failure(reason),
            (Some(_), None) => "Downloading from Anthropic, through npm".to_owned(),
            (None, None) => "Downloaded from Anthropic, through npm".to_owned(),
        };
        let mut row = SettingRow::new("claude-sdk", LABEL).hint(hint).one_line();
        if failed.is_some() {
            row = row.hint_color(cx.theme().danger);
        }
        if pending.is_some() {
            let downloading = failed.is_none();
            let button = Button::new("claude-sdk-retry")
                .small()
                .outline()
                .w(px(136.))
                .label(if downloading { "Downloading" } else { "Try again" })
                .accessibility_label(if downloading { "Downloading the add-on" } else { "Try the add-on again" })
                .loading(downloading)
                .on_click(cx.listener(|_, _, _, cx| try_again(cx)));
            row = row.control(button);
        }
        Some(settings_line(row.build(cx)).into_any_element())
    }
}

/// Downloads it now, and says how that went.
fn try_again(cx: &mut Context<SettingsPage>) {
    let ready = claude_sdk::ready(crate::data::hub(cx));
    cx.spawn(async move |_, cx| {
        let outcome = match ready.await {
            Ok(_) => Outcome::success(format!("{LABEL} downloaded")),
            Err(problem) => {
                Outcome::error(claude_sdk::failure(&problem.to_string())).title(format!("{LABEL} not downloaded"))
            }
        };
        cx.update(|cx| say(outcome.about(LABEL), cx));
    })
    .detach();
}
