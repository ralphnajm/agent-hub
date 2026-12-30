//! The column beside a page with what's known of it: sections of rows, all on one left edge.

use gpui::{
    App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::ui::sizes::{RowHeight, SizeExt as _, Type, space};
use crate::ui::task_picker::mark_slot;

/// How wide the names of properties are, so that their values line up.
const LABEL: Pixels = px(88.);

/// The column itself, on the page's own color with a line to its left.
pub fn property_column(id: impl Into<ElementId>, width: Pixels, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    div().id(id).w(width).flex_none().h_full().bg(theme.background).border_l_1().border_color(theme.border)
}

/// What the column holds: its sections, one under the other. Rows reach past the text on both sides,
/// for their fill under the pointer.
pub fn facts(cx: &App) -> Div {
    v_flex().px(space::S).py(space::XL).gap(space::XL).typeset(Type::Body, cx)
}

/// A section: its heading, then the rows given to it.
pub fn property_section(title: &'static str, cx: &App) -> Div {
    v_flex().child(property_heading(title, cx))
}

/// A section that lists several of one thing, with `add` at the end of its heading, which adds one.
pub fn property_list(title: &'static str, add: impl IntoElement, cx: &App) -> Div {
    let heading = property_heading(title, cx).pr_0().justify_between().child(add);
    v_flex().child(heading)
}

/// A section's heading: muted and medium weight, starting where the rows' marks do.
pub fn property_heading(title: &'static str, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(SharedString::from(format!("property-heading-{title}")))
        .role(gpui::Role::Heading)
        .aria_label(title)
        .flex_none()
        .h(RowHeight::Heading.px(cx) - space::XS)
        .mb(space::XS)
        .px(space::S)
        .typeset(Type::Label, cx)
        .text_color(cx.theme().muted_foreground)
        .child(title)
}

/// A row led by its mark, whose text says by itself what it is: a person, a ticket, an event.
pub fn property_row(mark: impl IntoElement, cx: &App) -> Div {
    property_row_of(cx).child(mark_slot(mark))
}

/// The same for what brings its mark along, as [`named`] does.
pub fn property_row_of(cx: &App) -> Div {
    h_flex().h_8().px(space::S).gap(space::S).rounded(cx.theme().radius)
}

/// A face or another mark with the name beside it, in one, such as for a hover card over both.
pub fn named(mark: impl IntoElement, name: impl Into<SharedString>) -> Div {
    h_flex().min_w_0().gap(space::S).child(mark_slot(mark)).child(div().min_w_0().truncate().child(name.into()))
}

/// A property by its name, for the caller to add its value to: an icon in a
/// [`mark_slot`](crate::ui::task_picker::mark_slot) where it has one, then what gives way as it narrows.
pub fn fact(name: &'static str, cx: &App) -> Div {
    h_flex()
        .h(RowHeight::Fact.px(cx))
        .px(space::S)
        .gap(space::S)
        .rounded(cx.theme().radius)
        .typeset(Type::Body, cx)
        .child(
            fact_name(name, cx).id(SharedString::from(format!("fact-{name}"))).role(gpui::Role::Label).aria_value(name),
        )
}

/// A property that is only read, in a preview: as a [`fact`], in less room and without an inset.
pub fn preview_fact(name: &'static str, cx: &App) -> Div {
    h_flex().h(RowHeight::Preview.px(cx)).gap(space::S).typeset(Type::Body, cx).child(fact_name(name, cx))
}

/// The name that leads a [`fact`], as wide in every row.
pub fn fact_name(name: &'static str, cx: &App) -> Div {
    div()
        .flex_none()
        .w(LABEL)
        .truncate()
        .font_weight(Type::Body.weight())
        .text_color(cx.theme().muted_foreground)
        .child(name)
}
