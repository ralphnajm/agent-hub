//! The bar that finds text on a page, on Ctrl+F: a field, where it is among
//! the matches, the previous and the next one, and Close. It floats over the
//! page's top right corner, so nothing moves as it comes and goes. Each page
//! that has one (a chat, a process's output, a pull request's changes) looks
//! for the matches itself and tells the bar ([`FindBar::show`]).

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex};
use regex::{Regex, RegexBuilder};

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};

/// What the bar asks of its page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindEvent {
    /// What to find changed.
    Changed,
    Next,
    Previous,
    Close,
}

pub struct FindBar {
    input: Entity<InputState>,
    /// What had the keyboard as it opened.
    previous_focus: Option<FocusHandle>,
    /// The match the page is at, from 0, of how many; none while nothing is looked for.
    place: Option<(usize, usize)>,
    _input: Subscription,
}

impl EventEmitter<FindEvent> for FindBar {}

/// `query` as it's typed, whatever its case; none for nothing.
pub fn matcher(query: &str) -> Option<Regex> {
    if query.is_empty() {
        return None;
    }
    RegexBuilder::new(&regex::escape(query)).case_insensitive(true).build().ok()
}

/// What marks a match, stronger the `current` one.
pub fn mark(current: bool, cx: &App) -> Hsla {
    cx.theme().warning.opacity(if current { 0.55 } else { 0.26 })
}

impl FindBar {
    /// Opens it with the keyboard in its field, which says `placeholder`.
    pub fn open(placeholder: &'static str, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let previous_focus = window.focused(cx);
        let bar = cx.new(|cx| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let events = cx.subscribe(&input, |_, _, event, cx| match event {
                InputEvent::Change => cx.emit(FindEvent::Changed),
                InputEvent::PressEnter { shift, secondary: false } => {
                    cx.emit(if *shift { FindEvent::Previous } else { FindEvent::Next });
                }
                _ => {}
            });
            Self { input, previous_focus, place: None, _input: events }
        });
        Self::focus(&bar, window, cx);
        bar
    }

    /// Puts the keyboard in its field.
    pub fn focus(bar: &Entity<Self>, window: &mut Window, cx: &mut App) {
        bar.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// What to find.
    pub fn query(&self, cx: &App) -> SharedString {
        self.input.read(cx).value()
    }

    /// Says where the page is among its matches: at which, from 0, of how many.
    pub fn show(&mut self, place: Option<(usize, usize)>, cx: &mut Context<Self>) {
        if self.place != place {
            self.place = place;
            cx.notify();
        }
    }

    /// Gives the keyboard back to what had it as the bar opened; false if nothing did.
    pub fn give_back(bar: &Entity<Self>, window: &mut Window, cx: &mut App) -> bool {
        let Some(focus) = bar.read(cx).previous_focus.clone() else { return false };
        focus.focus(window, cx);
        true
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let none = self.place.is_none_or(|(_, count)| count == 0);
        let label = self.place.map(|(at, count)| match count {
            0 => "0 matches".to_owned(),
            _ => format!("{} of {count}", at + 1),
        });
        let button = |id, glyph, tooltip, event, cx: &mut Context<Self>| {
            Button::new(id)
                .icon(icon(glyph, IconSize::Sm))
                .small()
                .ghost()
                .tooltip(tooltip)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(event)))
        };
        h_flex()
            .id("find-bar")
            .occlude()
            .absolute()
            .top_1()
            .right_4()
            .left_4()
            .ml_auto()
            .max_w(px(380.))
            .p_1()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .text_color(theme.popover_foreground)
            .key_context("FindBar")
            .on_action(cx.listener(|_, _: &crate::ui::DismissFind, _, cx| cx.emit(FindEvent::Close)))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.input)
                        .small()
                        .prefix(icon(IconName::Search, IconSize::Sm).text_color(theme.muted_foreground)),
                ),
            )
            .children(label.map(|label| {
                div()
                    .id("find-count")
                    .role(gpui::Role::Label)
                    .aria_value(label.clone())
                    .flex_none()
                    .px_1()
                    .text(Text::Sm, cx)
                    .text_color(theme.muted_foreground)
                    .child(label)
            }))
            .child(
                button("previous-hit", IconName::ChevronUp, "Previous match (Shift+Enter)", FindEvent::Previous, cx)
                    .disabled(none),
            )
            .child(button("next-hit", IconName::ChevronDown, "Next match (Enter)", FindEvent::Next, cx).disabled(none))
            .child(button("close-find", IconName::X, "Close find (Esc)", FindEvent::Close, cx))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn matches_literal_unicode_text_with_original_byte_offsets() {
        let original = "A [Å] and [å]";
        let matcher = super::matcher("[å]").unwrap();
        let found: Vec<_> = matcher.find_iter(original).map(|hit| &original[hit.range()]).collect();
        assert_eq!(found, ["[Å]", "[å]"]);
        assert!(super::matcher("").is_none());
    }
}
