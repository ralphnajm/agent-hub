//! A sidebar's headings and rows. Every row's text starts at the same edge, whatever leads it, and
//! ends at the same one. Nothing in a row moves as it's hovered, selected or read.

use gpui::{
    AnyElement, App, Div, ElementId, Hsla, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _,
    Pixels, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::state::{Selectable as _, muted_ink};
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Text, Type, space};

/// The square a heading's button takes.
const HEADING_BUTTON: Pixels = px(28.);

/// A section's name, with what makes one more of what it lists, or acts on it, at its end.
pub fn sidebar_heading(name: impl Into<SharedString>, button: Option<AnyElement>, cx: &App) -> Div {
    let name = name.into();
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
                .aria_label(name.clone())
                .flex_1()
                .min_w_0()
                .truncate()
                .child(name),
        )
        .children(button)
}

/// The button of a [`sidebar_heading`], for its click or menu.
pub fn heading_button(id: impl Into<ElementId>, glyph: IconName, name: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .with_size(HEADING_BUTTON)
        .size(HEADING_BUTTON)
        .p_0()
        .child(icon(glyph, IconSize::Md))
        .accessibility_label(name)
        .tooltip(name)
}

/// What a sidebar says where it has no rows.
pub fn sidebar_note(note: &'static str, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(note)
        .role(gpui::Role::Label)
        .aria_value(note)
        .flex_none()
        .h(RowHeight::Line.px(cx))
        .px(space::M)
        .typeset(Type::Body, cx)
        .text_color(cx.theme().muted_foreground)
        .child(note)
}

fn unread_dot(cx: &App) -> Div {
    div().size(px(6.)).flex_none().rounded_full().bg(cx.theme().primary)
}

/// A row of a sidebar. [`build`](Self::build) gives the element, for its click, name and menu.
#[must_use]
pub struct SidebarRow {
    id: ElementId,
    title: SharedString,
    field: Option<AnyElement>,
    selected: bool,
    unread: bool,
    color: Option<Hsla>,
    tab_stop: bool,
    depth: usize,
    leading: Option<AnyElement>,
    detail: Option<SharedString>,
    detail_mark: Option<AnyElement>,
    trailing: Vec<AnyElement>,
    detail_trailing: Vec<AnyElement>,
    time: Option<SharedString>,
}

impl SidebarRow {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            field: None,
            selected: false,
            unread: false,
            color: None,
            tab_stop: true,
            depth: 0,
            leading: None,
            detail: None,
            detail_mark: None,
            trailing: Vec::new(),
            detail_trailing: Vec::new(),
            time: None,
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// News in it: a stronger title, and a dot in the row's own inset, which takes no room.
    pub fn unread(mut self, unread: bool) -> Self {
        self.unread = unread;
        self
    }

    /// Its title's own color, where that says something.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    /// Leaves the keyboard to the list, which moves along its rows itself.
    pub fn keys_in_list(mut self) -> Self {
        self.tab_stop = false;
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

    /// A small field in its title's place, to name it. The row stays as it is around it.
    pub fn editing(mut self, field: impl IntoElement) -> Self {
        self.field = Some(field.into_any_element());
        self
    }

    /// A second line under the title, which makes the row a tall one.
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// A small mark that starts the second line.
    pub fn detail_mark(mut self, mark: impl IntoElement) -> Self {
        self.detail_mark = Some(mark.into_any_element());
        self
    }

    /// Its count or state, at the title's end.
    pub fn trailing(mut self, mark: impl IntoElement) -> Self {
        self.trailing.push(mark.into_any_element());
        self
    }

    /// A mark at the end of the second line, before the time.
    pub fn detail_trailing(mut self, mark: impl IntoElement) -> Self {
        self.detail_trailing.push(mark.into_any_element());
        self
    }

    /// When it last changed, at the end of its last line.
    pub fn time(mut self, time: impl Into<SharedString>) -> Self {
        self.time = Some(time.into());
        self
    }

    /// The row, named by its title.
    pub fn build(self, cx: &App) -> Stateful<Div> {
        let height = if self.detail.is_some() { RowHeight::Detail } else { RowHeight::Line };
        #[allow(clippy::cast_precision_loss, reason = "a tree is a few levels deep")]
        let indent = space::L * self.depth as f32;
        let muted = muted_ink(self.selected, cx);
        let line = Text::Sm.line(cx);
        let title = match self.field {
            // Taller than its line, it reaches over the rows' room above and below, and its text starts
            // where the title did.
            Some(field) => h_flex()
                .flex_1()
                .min_w_0()
                .h(line)
                .ml(-space::S)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(div().flex_none().w_full().child(field)),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(self.unread, |title| title.font_weight(Type::Section.weight()))
                .when_some(self.color, gpui::Styled::text_color)
                .child(self.title.clone()),
        };
        let time = self.time.map(|time| div().flex_none().typeset(Type::Meta, cx).text_color(muted).child(time));
        let (title_time, detail_time) = if self.detail.is_some() { (None, time) } else { (time, None) };
        h_flex()
            .id(self.id)
            .role(gpui::Role::ListItem)
            .aria_label(self.title)
            .aria_selected(self.selected)
            .relative()
            .flex_none()
            .mx(space::XS)
            .pl(space::S + indent)
            .pr(space::S)
            .h(height.px(cx))
            .gap(space::S)
            .rounded(cx.theme().radius)
            .when(self.tab_stop, |row| row.tab_index(0))
            .cursor_pointer()
            .typeset(Type::Body, cx)
            .selectable(self.selected, cx)
            .when(self.unread, |row| {
                let row = row.aria_description("Unread");
                let inset = h_flex().absolute().left_0().top_0().bottom_0().w(space::S).justify_center();
                row.child(inset.child(unread_dot(cx)))
            })
            .child(h_flex().flex_none().w(IconSize::Xl.px()).justify_center().text_color(muted).children(self.leading))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(space::XS)
                    .child(h_flex().h(line).gap(space::S).child(title).children(self.trailing).children(title_time))
                    .when_some(self.detail, |lines, detail| {
                        lines.child(
                            h_flex()
                                .h(Text::Xs.line(cx))
                                .gap(space::XS)
                                .typeset(Type::Meta, cx)
                                .text_color(muted)
                                .children(self.detail_mark)
                                .child(div().flex_1().min_w_0().truncate().child(detail))
                                .children(self.detail_trailing)
                                .children(detail_time),
                        )
                    }),
            )
    }
}
