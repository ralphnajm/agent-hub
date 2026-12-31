//! The box to write in, wherever something is said: a chat, a ticket, a pull request.

use gpui::{
    App, Div, ElementId, InteractiveElement as _, ParentElement as _, Pixels, SharedString, Stateful, Styled as _, div,
    px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Textarea;
use gpui_component::{ActiveTheme as _, Sizable as _, Size, v_flex};

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, space};

/// What a comment's box says while it's empty.
pub const PLACEHOLDER: &str = "Leave a comment…";
/// What a reply's says, and the line it opens from.
pub const REPLY_PLACEHOLDER: &str = "Leave a reply…";
/// The box's height with one line in it: the insets, the text, a gap and the row of buttons.
const LEAST: f32 = 88.;

/// What gpui-component puts around the text of a large `Textarea`, at its sides and over and under it.
const WIDGET_INSET: (Pixels, Pixels) = (px(12.), px(10.));

/// What the edge of the box says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxState {
    /// Ready to write in; `focused` while the keyboard is in it.
    Ready { focused: bool },
    /// The agent it writes to is working.
    #[allow(dead_code, reason = "the chat's box moves to it")]
    Running,
    /// Something waits on the user's word.
    #[allow(dead_code, reason = "the chat's box moves to it")]
    Asks,
    /// What it says stops something: a ticket that will wait on someone.
    Blocks,
}

/// The box: the text goes in it, then a row with what's added on the left and [`send_button`] at the
/// right.
pub fn message_box(id: impl Into<ElementId>, state: BoxState, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let edge = match state {
        // The border is drawn over a ring, so it takes its color instead: nothing moves either way.
        BoxState::Ready { focused: true } => theme.ring,
        BoxState::Ready { focused: false } => theme.input,
        BoxState::Running => theme.primary,
        BoxState::Asks => theme.warning,
        BoxState::Blocks => theme.danger.opacity(0.6),
    };
    v_flex()
        .id(id)
        .min_h(px(LEAST))
        // The border is part of the inset.
        .p(space::M - px(1.))
        .gap(space::S)
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(edge)
        .bg(theme.muted)
}

/// The text of the box, starting where the box's inset ends: the widget has an inset of its own.
pub fn message_text(text: Textarea) -> Div {
    div().flex_grow_1().flex_shrink_0().mx(-WIDGET_INSET.0).my(-WIDGET_INSET.1).child(text.appearance(false).large())
}

/// The text of a reply inside a comment's card, at the size of what's said there and starting at the inset too.
pub fn reply_text(text: Textarea) -> Div {
    let (x, y) = (Size::Medium.input_px(), Size::Medium.input_py());
    div().flex_shrink_0().mx(-x).my(-y).child(text.appearance(false))
}

/// The round Send of every message box, the caller's to disable while there's nothing to send.
/// `name` is what it does, and `keys` do the same from the keyboard.
pub fn send_button(id: impl Into<ElementId>, name: impl Into<SharedString>, keys: &str) -> Button {
    let name = name.into();
    Button::new(id)
        .icon(icon(IconName::ArrowUp, IconSize::Md))
        .primary()
        .rounded_full()
        .tooltip(format!("{name} ({keys})"))
        .accessibility_label(name)
}

/// The keys that send where Enter starts a new line.
pub const fn send_keys() -> &'static str {
    if cfg!(target_os = "macos") { "⌘Enter" } else { "Ctrl+Enter" }
}
