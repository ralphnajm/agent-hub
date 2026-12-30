//! Whether a comment on an item that lives on GitHub or Linear goes there or stays in Agent Hub: the choice in
//! a comment's box, and the mark by the time of one that stayed.

use gpui::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex};

use crate::ui::assets::host_icon;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_tasks::{Host, Op};

const ONLY_HERE: &str = "Only in Agent Hub, for you and your bots";

/// The choice's width, whichever it says: "Private" is the longest.
const CHOICE_WIDTH: f32 = 92.;

/// What shows by the time of something said on an item of a host: where it stands there, or that it doesn't go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Sending,
    NotSent,
    /// A bot's or agent's words, posted as the operator at their request.
    Posted(Host),
    Private,
}

impl Mark {
    fn label(self) -> SharedString {
        match self {
            Self::Sending => "Sending…".into(),
            Self::NotSent => "Not sent".into(),
            Self::Posted(host) => format!("Posted to {} for you", host.label()).into(),
            Self::Private => "Private".into(),
        }
    }
}

/// The lock and "Private", to put by a comment that stayed here. `id` is one of its own.
pub fn private_mark(id: &str, cx: &App) -> impl IntoElement + use<> {
    private_lock(id, cx).child("Private")
}

/// [`private_mark`] without the word, for a narrow row that quotes the comment.
pub fn private_lock(id: &str, cx: &App) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(gpui::ElementId::Name(format!("private-{id}").into()))
        .role(gpui::Role::Label)
        .aria_value("Private: only in Agent Hub")
        .tooltip(|window, cx| Tooltip::new(ONLY_HERE).build(window, cx))
        .flex_none()
        .gap_1()
        .text(Text::Xs, cx)
        .text_color(cx.theme().muted_foreground)
        .child(icon(IconName::Lock, IconSize::Sm))
}

/// `when` something was said, with its `mark`, as the metadata beside who said it.
pub fn time_and_mark(id: &str, when: &str, mark: Option<Mark>, cx: &App) -> gpui::Div {
    let row = h_flex().flex_none().gap_1().text(Text::Xs, cx).text_color(cx.theme().muted_foreground);
    match mark {
        None => row.child(SharedString::from(when.to_owned())),
        Some(Mark::Private) => row.child(SharedString::from(format!("{when} ·"))).child(private_mark(id, cx)),
        Some(mark) => row.child(SharedString::from(format!("{when} · {}", mark.label()))),
    }
}

/// Where `what` is written in a box ("Comment", "Reply") goes, for its bottom row: to `host`, or nowhere when it's `private`. A click changes
/// it, but for a box where it's `fixed`, as a reply in a private thread.
pub fn choice(
    id: SharedString,
    what: &str,
    host: Host,
    private: bool,
    fixed: bool,
    change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> Button {
    let name = host.label();
    let (label, says, tip) = if private {
        ("Private", format!("{what} stays private"), ONLY_HERE.to_owned())
    } else {
        (name, format!("{what} goes to {name}"), format!("Posted on {name} as you"))
    };
    let mark = if private { icon(IconName::Lock, IconSize::Sm) } else { host_icon(host).size(IconSize::Sm.px()) };
    Button::new(gpui::ElementId::Name(id))
        .icon(mark)
        .label(label)
        .accessibility_label(says)
        .tooltip(tip)
        .ghost()
        .small()
        .w(px(CHOICE_WIDTH))
        .disabled(fixed)
        .on_click(move |_, window, cx| change(!private, window, cx))
}

/// `op`, whose words stay in Agent Hub if they're `private`.
pub fn kept(op: Op, private: bool) -> Op {
    if private { Op::Private(Box::new(op)) } else { op }
}
