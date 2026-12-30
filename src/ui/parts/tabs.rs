//! A group of tabs: a label or an icon each, with a count where there's one. The keyboard is on the
//! group as a whole, and the arrows move between its tabs. On a track of their own they're the
//! choices of a setting ([`Segments`]).

use std::rc::Rc;

use gpui::{
    App, ElementId, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, RenderOnce,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex};

use super::state::{Selectable as _, muted_ink, ring, track};
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Type, space};

/// What a tab shows of itself.
#[derive(Clone)]
enum Face {
    Label(SharedString),
    Icon(IconName),
}

/// One tab of the group.
#[derive(Clone)]
pub struct Tab {
    id: ElementId,
    /// What screen readers call it, and the tooltip of an icon.
    name: SharedString,
    face: Face,
    count: Option<usize>,
}

#[allow(dead_code, reason = "whether the panels' tabs are icons or labels is decided with them")]
impl Tab {
    pub fn label(id: impl Into<ElementId>, name: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self { id: id.into(), name: name.into(), face: Face::Label(label.into()), count: None }
    }

    pub fn icon(id: impl Into<ElementId>, name: impl Into<SharedString>, glyph: IconName) -> Self {
        Self { id: id.into(), name: name.into(), face: Face::Icon(glyph), count: None }
    }

    /// How many there are of what it shows.
    pub fn count(mut self, count: Option<usize>) -> Self {
        self.count = count;
        self
    }
}

type OnPick = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// The group, with the tab at `selected` shown.
#[derive(IntoElement)]
pub struct Tabs {
    id: ElementId,
    focus: FocusHandle,
    tabs: Vec<Tab>,
    selected: usize,
    on_pick: OnPick,
    /// The choices of a setting, on a track that joins them.
    choices: bool,
}

impl Tabs {
    /// `focus` is kept by the page, so that the arrows go on in the group each tab draws again.
    pub fn new(
        id: impl Into<ElementId>,
        focus: FocusHandle,
        tabs: Vec<Tab>,
        selected: usize,
        on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self { id: id.into(), focus, tabs, selected, on_pick: Rc::new(on_pick), choices: false }
    }
}

/// One of a few, all in sight: an either-or choice, or one of three.
#[derive(IntoElement)]
pub struct Segments {
    id: SharedString,
    choices: Vec<Tab>,
    selected: usize,
    on_pick: OnPick,
}

impl Segments {
    pub fn new(
        id: impl Into<SharedString>,
        choices: Vec<Tab>,
        selected: usize,
        on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self { id: id.into(), choices, selected, on_pick: Rc::new(on_pick) }
    }
}

impl RenderOnce for Segments {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, choices, selected, on_pick } = self;
        let key = SharedString::from(format!("{id}-focus"));
        let focus = window.use_keyed_state(key, cx, |_, cx| cx.focus_handle()).read(cx).clone();
        Tabs { id: id.into(), focus, tabs: choices, selected, on_pick, choices: true }
    }
}

/// The tab `key` goes to from the one at `selected` of `count`, if it moves between tabs.
fn stepped(key: &str, selected: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    match key {
        "left" => Some(selected.saturating_sub(1)),
        "right" => Some((selected + 1).min(last)),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

impl RenderOnce for Tabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, focus, tabs, selected, on_pick, choices } = self;
        // The one shown stays in view where they don't all fit.
        let shown = window.use_keyed_state(id.clone(), cx, |_, _| (ScrollHandle::new(), usize::MAX));
        let scroll = shown.update(cx, |(scroll, last), _| {
            if *last != selected {
                *last = selected;
                scroll.scroll_to_item(selected);
            }
            scroll.clone()
        });
        let (count, step, handle) = (tabs.len(), on_pick.clone(), focus.clone());
        let (height, segment) = (RowHeight::Heading.px(cx), RowHeight::Heading.px(cx) - space::XS);
        let (group, one) = if choices {
            (gpui::Role::RadioGroup, gpui::Role::RadioButton)
        } else {
            (gpui::Role::TabList, gpui::Role::Tab)
        };
        h_flex()
            .id(id)
            .role(group)
            .track_focus(&focus.tab_index(0).tab_stop(true))
            .min_w_0()
            .h(height)
            // As far around the segments as over and under them.
            .when(choices, |this| this.flex_none().px((height - segment) / 2.).bg(track(cx)))
            .gap(space::XS)
            .overflow_x_scroll()
            .track_scroll(&scroll)
            .rounded(cx.theme().radius)
            .focus_visible(|style| style.shadow(ring(cx)))
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers != gpui::Modifiers::default() || !handle.is_focused(window) {
                    return;
                }
                let Some(to) = stepped(&event.keystroke.key, selected, count) else { return };
                cx.stop_propagation();
                if to != selected {
                    step(to, window, cx);
                    // A tab gives the keys to what it shows; the arrows keep them.
                    handle.focus(window, cx);
                }
            })
            .children(tabs.into_iter().enumerate().map(|(index, tab)| {
                let (here, pick) = (index == selected, on_pick.clone());
                let name = tab.name.clone();
                h_flex()
                    .id(tab.id)
                    .role(one)
                    .aria_label(tab.name)
                    .aria_selected(here)
                    .when(here, gpui::StatefulInteractiveElement::aria_active_descendant)
                    .flex_none()
                    .h(segment)
                    .px(space::S)
                    .gap(space::XS)
                    .rounded(cx.theme().radius)
                    .cursor_pointer()
                    .typeset(Type::Body, cx)
                    .text_color(cx.theme().muted_foreground)
                    .selectable(here, cx)
                    .on_click(move |_, window, cx| pick(index, window, cx))
                    .map(|this| match tab.face {
                        Face::Label(label) => this.child(label),
                        Face::Icon(glyph) => this
                            .child(icon(glyph, IconSize::Md))
                            .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx)),
                    })
                    .children(tab.count.map(|count| {
                        div()
                            .typeset(Type::Count, cx)
                            .text_color(muted_ink(here, cx))
                            .child(SharedString::from(count.to_string()))
                    }))
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::stepped;

    #[test]
    fn the_arrows_stop_at_the_ends() {
        assert_eq!(stepped("right", 0, 3), Some(1));
        assert_eq!(stepped("right", 2, 3), Some(2));
        assert_eq!(stepped("left", 0, 3), Some(0));
        assert_eq!(stepped("end", 0, 3), Some(2));
        assert_eq!(stepped("home", 2, 3), Some(0));
        assert_eq!(stepped("down", 0, 3), None);
        assert_eq!(stepped("right", 0, 0), None);
    }
}
