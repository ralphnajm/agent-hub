//! The empty state of a panel or list: a muted icon, what's missing, and at most one line that helps.
//! The same everywhere, centred in its space.

use gpui::{AnyElement, App, IntoElement, ParentElement as _, Pixels, SharedString, Styled as _, div, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Type, space};

/// The widest its lines get.
const WIDTH: Pixels = px(320.);

/// `title`, with `hint` below it where there's something worth adding and, if given, the branch
/// it's about.
pub fn empty_state(
    glyph: IconName,
    title: &'static str,
    hint: impl Into<Option<&'static str>>,
    branch: Option<String>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let words = v_flex()
        .w_full()
        .items_center()
        .gap(space::S)
        .child(div().typeset(Type::EmptyTitle, cx).text_color(theme.foreground).child(title))
        .children(hint.into().map(|hint| div().typeset(Type::Body, cx).child(hint)))
        .children(branch.map(|branch| {
            h_flex()
                .max_w_full()
                .gap(space::XS)
                .typeset(Type::Body, cx)
                .child(icon(IconName::GitBranch, IconSize::Sm).flex_none())
                .child(div().min_w_0().truncate().child(SharedString::from(branch)))
        }));
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p(space::L)
        .child(
            v_flex()
                .w_full()
                .max_w(WIDTH)
                .items_center()
                .gap(space::M)
                .text_center()
                .text_color(theme.muted_foreground)
                .child(icon(glyph, IconSize::Xl))
                .child(words),
        )
        .into_any_element()
}
