//! A bot's thread as the operator sees it: read, never written in. Only its
//! bot takes part in it; reassigning its ticket makes it the operator's, and
//! this chat with it, in place.

use gpui::{
    AnyElement, App, Context, Focusable as _, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex};

use super::ChatView;
use crate::ui::avatar::{BotAvatar, bot_name};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};

impl ChatView {
    /// Whether the operator only reads this thread: it's a bot's.
    pub fn read_only(&self, cx: &App) -> bool {
        self.thread(cx).works_for().is_some()
    }

    /// The name of the bot whose thread this is, which it waits on for what it asks.
    pub(super) fn asks_whom(&self, cx: &App) -> Option<SharedString> {
        self.thread(cx).works_for().map(|bot| bot_name(bot, cx).into())
    }

    /// Follows the thread as it becomes a bot's, or the operator's again.
    pub(super) fn ownership_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read_only = self.read_only(cx);
        if std::mem::replace(&mut self.was_read_only, read_only) == read_only {
            return;
        }
        if read_only {
            self.voice_cancel(cx);
            self.mention = None;
            self.switch_to = None;
            // The box is gone; the conversation keeps its keys.
            self.refocus_input = self.input.read(cx).focus_handle(cx).contains_focused(window, cx);
        } else {
            self.restore_draft(window, cx);
            self.refocus_input = self.body_focus.contains_focused(window, cx);
        }
        // Its messages and calls gain or lose their buttons, and its errors their hints.
        self.refresh_find(false, cx);
        self.scroller.update(cx, |scroller, cx| {
            let count = scroller.item_count();
            scroller.remeasure_items(0..count, cx);
        });
    }

    /// Whose thread it is, in the message box's place, and the way to that bot's chat.
    pub(super) fn render_reader_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let bot = self.thread(cx).works_for()?.to_owned();
        let name = bot_name(&bot, cx);
        let theme = cx.theme().clone();
        let has_bot = self
            .workspace
            .as_ref()
            .and_then(gpui::WeakEntity::upgrade)
            .is_some_and(|workspace| workspace.read(cx).has_bot(&bot));
        let open = bot.clone();
        Some(
            h_flex()
                .gap_2()
                .px_3()
                .py_1()
                // As tall for a deleted bot, which has no button.
                .min_h_9()
                .rounded_md()
                .bg(theme.muted)
                .text(Text::Sm, cx)
                .text_color(theme.muted_foreground)
                .child(BotAvatar::new(bot, IconSize::Lg.px()))
                .child(
                    h_flex()
                        .id("works-for")
                        .role(gpui::Role::Status)
                        .aria_label(SharedString::from(format!("Works for {name}")))
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(div().flex_none().child("Works for"))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(SharedString::from(name.clone())),
                        ),
                )
                .when(has_bot, |bar| {
                    bar.child(
                        Button::new("open-its-bot")
                            .ghost()
                            .small()
                            .label(SharedString::from(format!("Open {name}")))
                            .on_click(cx.listener(move |this, _, window, cx| this.open_its_bot(&open, window, cx))),
                    )
                })
                .into_any_element(),
        )
    }

    fn open_its_bot(&self, bot: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else { return };
        let bot = bot.to_owned();
        // After this event: the workspace draws this chat.
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_bot(&bot, window, cx));
        });
    }
}
