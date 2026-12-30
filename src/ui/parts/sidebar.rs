//! A sidebar's headings and rows. Every row's text starts at the same edge, whatever leads it, and
//! ends at the same one.

use gpui::{
    AnyElement, App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::state::{Selectable as _, muted_ink};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Type, space};

/// A section's name, with what makes one more of what it lists at its end.
pub fn sidebar_heading(name: &'static str, new: Option<AnyElement>, cx: &App) -> Div {
    h_flex()
        .flex_none()
        .h(RowHeight::Heading.px(cx))
        .pl(space::M)
        .pr(space::S)
        .gap(space::S)
        .typeset(Type::Label, cx)
        .text_color(cx.theme().muted_foreground)
        .child(
            div()
                .id(SharedString::from(format!("sidebar-heading-{name}")))
                .role(gpui::Role::Heading)
                .aria_label(name)
                .flex_1()
                .min_w_0()
                .truncate()
                .child(name),
        )
        .children(new)
}

/// A row of a sidebar. [`build`](Self::build) gives the element, for its click, name and menu.
#[must_use]
pub struct SidebarRow {
    id: ElementId,
    title: SharedString,
    selected: bool,
    depth: usize,
    leading: Option<AnyElement>,
    detail: Option<SharedString>,
    trailing: Vec<AnyElement>,
}

#[allow(dead_code, reason = "the other sidebars move to it one by one")]
impl SidebarRow {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            selected: false,
            depth: 0,
            leading: None,
            detail: None,
            trailing: Vec::new(),
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// How many levels of a tree it's under.
    pub fn depth(mut self, depth: usize) -> Self {
        self.depth = depth;
        self
    }

    /// Its icon or avatar, centered in a slot that's there without one too.
    pub fn leading(mut self, mark: impl IntoElement) -> Self {
        self.leading = Some(mark.into_any_element());
        self
    }

    /// A second line under the title, which makes the row a tall one.
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Its time, count or state, at the end.
    pub fn trailing(mut self, mark: impl IntoElement) -> Self {
        self.trailing.push(mark.into_any_element());
        self
    }

    /// The row, named by its title.
    pub fn build(self, cx: &App) -> Stateful<Div> {
        let height = if self.detail.is_some() { RowHeight::Detail } else { RowHeight::Line };
        #[allow(clippy::cast_precision_loss, reason = "a tree is a few levels deep")]
        let indent = space::L * self.depth as f32;
        h_flex()
            .id(self.id)
            .role(gpui::Role::ListItem)
            .aria_label(self.title.clone())
            .aria_selected(self.selected)
            .flex_none()
            .mx(space::XS)
            .pl(space::S + indent)
            .pr(space::S)
            .h(height.px(cx))
            .gap(space::S)
            .rounded(cx.theme().radius)
            .tab_index(0)
            .cursor_pointer()
            .typeset(Type::Body, cx)
            .selectable(self.selected, cx)
            .child(
                h_flex()
                    .flex_none()
                    .w(IconSize::Xl.px())
                    .justify_center()
                    .text_color(muted_ink(self.selected, cx))
                    .children(self.leading),
            )
            .child(v_flex().flex_1().min_w_0().gap(space::XS).child(div().truncate().child(self.title)).when_some(
                self.detail,
                |lines, detail| {
                    lines.child(
                        div().truncate().typeset(Type::Meta, cx).text_color(muted_ink(self.selected, cx)).child(detail),
                    )
                },
            ))
            .children(self.trailing)
    }
}
