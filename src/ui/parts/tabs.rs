//! A group of tabs: a label or an icon each, with a count where there's one. The keyboard is on the
//! group as a whole, and the arrows move between its tabs. Those that can be closed keep a slot for
//! it, and in a group that knows its room, those there's none for are in More at its end. On a track
//! of their own they're the choices of a setting ([`Segments`]).

use std::rc::Rc;

use gpui::{
    App, ElementId, FocusHandle, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    ParentElement as _, Pixels, RenderOnce, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    TextRun, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_base::A11yDisabledExt as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex};

use super::state::{Selectable as _, muted_ink, ring, track};
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Type, space};

/// The widest a label gets before it's cut short.
const LABEL_MOST: Pixels = px(220.);
/// How a tab that can't be shown now looks.
const OFF: f32 = 0.5;
/// The slot of what closes a tab.
const CLOSE: Pixels = px(28.);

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
    /// The icon before its label.
    glyph: Option<IconName>,
    /// Its icon's own color, where that says something.
    color: Option<Hsla>,
    closes: bool,
    /// Why it can't be shown now.
    off: Option<SharedString>,
}

impl Tab {
    pub fn label(id: impl Into<ElementId>, name: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            face: Face::Label(label.into()),
            count: None,
            glyph: None,
            color: None,
            closes: false,
            off: None,
        }
    }

    pub fn icon(id: impl Into<ElementId>, name: impl Into<SharedString>, glyph: IconName) -> Self {
        let face = Face::Icon(glyph);
        Self { id: id.into(), name: name.into(), face, count: None, glyph: None, color: None, closes: false, off: None }
    }

    /// How many there are of what it shows.
    pub fn count(mut self, count: Option<usize>) -> Self {
        self.count = count;
        self
    }

    /// Leads its label with an icon.
    pub fn led(mut self, glyph: IconName) -> Self {
        self.glyph = Some(glyph);
        self
    }

    /// Gives an icon's tab the color of what it stands for.
    pub fn colored(mut self, color: Option<Hsla>) -> Self {
        self.color = color;
        self
    }

    /// Has it close, by the button at its end or a middle click ([`Tabs::on_close`]).
    pub fn closes(mut self) -> Self {
        self.closes = true;
        self
    }

    /// Has it say why it can't be shown, and do nothing.
    pub fn off(mut self, why: Option<impl Into<SharedString>>) -> Self {
        self.off = why.map(Into::into);
        self
    }

    /// The width of what it shows of itself: the same shown as not, so the tabs stay where they are.
    fn face_width(&self, window: &Window, cx: &App) -> Pixels {
        match &self.face {
            Face::Label(label) => text_width(label, Type::Label, window, cx).min(LABEL_MOST),
            Face::Icon(_) => IconSize::Md.px(),
        }
    }

    fn width(&self, window: &Window, cx: &App) -> Pixels {
        let glyph = self.glyph.map_or(px(0.), |_| IconSize::Sm.px() + space::S);
        let count = self
            .count
            .map_or(px(0.), |count| space::XS + text_width(&count.to_string().into(), Type::Count, window, cx));
        let end = if self.closes { CLOSE } else { space::S };
        space::S + glyph + self.face_width(window, cx) + count + end
    }
}

/// How wide `text` is on one line, as what it is.
pub fn text_width(text: &SharedString, what: Type, window: &Window, cx: &App) -> Pixels {
    text_width_in(text, cx.theme().font_family.clone(), what, window, cx)
}

/// [`text_width`], in the font `family`.
pub fn text_width_in(text: &SharedString, family: SharedString, what: Type, window: &Window, cx: &App) -> Pixels {
    let theme = cx.theme();
    let run = TextRun {
        len: text.len(),
        font: gpui::Font { weight: what.weight(), ..gpui::font(family) },
        color: theme.foreground,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(text.clone(), what.text().px(cx), &[run], None).width.ceil()
}

/// How many of the tabs, by their `widths`, fit in `room`. When not all do, the More button after
/// them fits too: `more` wide or as wide as a tab it holds, whose name it takes, and its `caret`.
pub fn tabs_that_fit(widths: &[Pixels], more: Pixels, caret: Pixels, room: Pixels) -> usize {
    let taken = |count: usize| widths[..count].iter().fold(px(0.), |sum, width| sum + *width + space::XS);
    if taken(widths.len()) - space::XS <= room {
        return widths.len();
    }
    let button = |count: usize| widths[count..].iter().fold(more, |widest, width| widest.max(*width)) + caret;
    (0..widths.len()).rev().find(|count| taken(*count) + button(*count) <= room).unwrap_or(0)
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
    on_close: Option<OnPick>,
    room: Option<Pixels>,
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
        Self {
            id: id.into(),
            focus,
            tabs,
            selected,
            on_pick: Rc::new(on_pick),
            on_close: None,
            room: None,
            choices: false,
        }
    }

    /// Closes the tab at the index it's given.
    pub fn on_close(mut self, close: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(close));
        self
    }

    /// Keeps the group in `room`: the tabs past it are in More, which takes the name of the one shown.
    /// The first always has its place.
    pub fn within(mut self, room: Pixels) -> Self {
        self.room = Some(room);
        self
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
        Tabs { id: id.into(), focus, tabs: choices, selected, on_pick, on_close: None, room: None, choices: true }
    }
}

/// The tab `key` goes to from the one at `selected` of those that are `on`, if it moves between tabs.
fn stepped(key: &str, selected: usize, on: &[bool]) -> Option<usize> {
    let mut to = (0..on.len()).filter(|at| on[*at]);
    match key {
        "left" => to.rfind(|at| *at < selected).or(Some(selected)),
        "right" => to.find(|at| *at > selected).or(Some(selected)),
        "home" => to.next(),
        "end" => to.next_back(),
        _ => None,
    }
}

/// What closes the tab at `index`, in its slot.
fn close_button(name: &SharedString, index: usize, close: OnPick) -> impl IntoElement + use<> {
    h_flex().flex_none().size(CLOSE).justify_center().child(
        Button::new(("close-tab", index))
            .icon(icon(IconName::X, IconSize::Sm))
            .ghost()
            .small()
            .tooltip("Close")
            .accessibility_label(format!("Close {name}"))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                close(index, window, cx);
            }),
    )
}

/// The tabs from `first` on, those there's no room for, behind one button. While one of them is shown
/// it has that one's name, and what closes it.
fn more(
    tabs: Vec<Tab>,
    first: usize,
    selected: usize,
    pick: OnPick,
    close: Option<OnPick>,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let shown = selected.checked_sub(first).and_then(|at| tabs.get(at)).cloned();
    let theme = cx.theme();
    let ink = if shown.is_some() { theme.foreground } else { theme.muted_foreground };
    let label = shown.as_ref().map(|tab| match &tab.face {
        Face::Label(label) => label.clone(),
        Face::Icon(_) => tab.name.clone(),
    });
    let name = shown.as_ref().map(|tab| tab.name.clone());
    let width = shown.as_ref().map(|tab| tab.face_width(window, cx));
    let button = Button::new("more-tabs")
        .ghost()
        .small()
        .h(RowHeight::Heading.px(cx) - space::XS)
        .px(space::S)
        .accessibility_label("More tabs")
        .child(
            h_flex()
                .gap(space::S)
                .typeset(if shown.is_some() { Type::Label } else { Type::Body }, cx)
                .text_color(ink)
                .children(shown.as_ref().and_then(|tab| tab.glyph).map(|glyph| icon(glyph, IconSize::Sm)))
                .child(
                    h_flex()
                        .gap(space::XS)
                        .child(
                            div()
                                .truncate()
                                .when_some(width, gpui::Styled::w)
                                .child(label.unwrap_or_else(|| "More".into())),
                        )
                        .child(icon(IconName::ChevronDown, IconSize::Sm)),
                ),
        )
        .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
            tabs.iter().enumerate().fold(menu, |menu, (at, tab)| {
                let (index, pick) = (first + at, pick.clone());
                menu.item(
                    PopupMenuItem::new(tab.name.clone())
                        .checked(index == selected)
                        .on_click(move |_, window, cx| pick(index, window, cx)),
                )
            })
        });
    let close = shown.filter(|tab| tab.closes).zip(close);
    h_flex()
        .id("more-tabs-slot")
        .flex_none()
        .when_some(name, |slot, name| slot.role(gpui::Role::Tab).aria_label(name).aria_selected(true))
        .rounded(theme.radius)
        .selectable(selected >= first, cx)
        .child(button)
        .children(close.map(|(tab, close)| close_button(&tab.name, selected, close)))
}

impl RenderOnce for Tabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, focus, mut tabs, selected, on_pick, on_close, room, choices } = self;
        // The one shown stays in view where they don't all fit.
        let shown = window.use_keyed_state(id.clone(), cx, |_, _| (ScrollHandle::new(), usize::MAX));
        let scroll = shown.update(cx, |(scroll, last), _| {
            if *last != selected {
                *last = selected;
                scroll.scroll_to_item(selected);
            }
            scroll.clone()
        });
        let (step, handle) = (on_pick.clone(), focus.clone());
        let (height, segment) = (RowHeight::Heading.px(cx), RowHeight::Heading.px(cx) - space::XS);
        let (group, one) = if choices {
            (gpui::Role::RadioGroup, gpui::Role::RadioButton)
        } else {
            (gpui::Role::TabList, gpui::Role::Tab)
        };
        let hidden = room.map_or_else(Vec::new, |room| {
            let widths: Vec<Pixels> = tabs.iter().map(|tab| tab.width(window, cx)).collect();
            let word = text_width(&"More".into(), Type::Label, window, cx) + space::S * 2.;
            // Beside the name of one that closes, its slot is no longer the space at the end.
            let end = if tabs.iter().any(|tab| tab.closes) { space::S } else { px(0.) };
            let fit = tabs_that_fit(&widths, word, IconSize::Sm.px() + space::XS + end, room).max(1);
            tabs.split_off(fit.min(tabs.len()))
        });
        let widths: Vec<Pixels> = tabs.iter().map(|tab| tab.face_width(window, cx)).collect();
        let on: Vec<bool> = tabs.iter().chain(&hidden).map(|tab| tab.off.is_none()).collect();
        let more = (!hidden.is_empty())
            .then(|| more(hidden, tabs.len(), selected, on_pick.clone(), on_close.clone(), window, cx));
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
                let Some(to) = stepped(&event.keystroke.key, selected, &on) else { return };
                cx.stop_propagation();
                if to != selected {
                    step(to, window, cx);
                    // A tab gives the keys to what it shows; the arrows keep them.
                    handle.focus(window, cx);
                }
            })
            .children(tabs.into_iter().zip(widths).enumerate().map(|(index, (tab, width))| {
                let (here, pick) = (index == selected, on_pick.clone());
                let name = tab.name.clone();
                let off = tab.off.is_some();
                let tip = tab.off.unwrap_or_else(|| tab.name.clone());
                let close = on_close.clone().filter(|_| tab.closes);
                let middle = close.clone();
                h_flex()
                    .id(tab.id)
                    .role(one)
                    .aria_label(tab.name)
                    .aria_selected(here)
                    .when(here, gpui::StatefulInteractiveElement::aria_active_descendant)
                    .flex_none()
                    .h(segment)
                    .pl(space::S)
                    .when(close.is_none(), |this| this.pr(space::S))
                    .rounded(cx.theme().radius)
                    .typeset(Type::Body, cx)
                    .text_color(cx.theme().muted_foreground)
                    .map(|this| {
                        if off {
                            return this.opacity(OFF);
                        }
                        this.cursor_pointer()
                            .selectable(here, cx)
                            .on_click(move |_, window, cx| pick(index, window, cx))
                    })
                    .when_some(middle, |this, close| {
                        this.on_mouse_up(MouseButton::Middle, move |_, window, cx| {
                            cx.stop_propagation();
                            close(index, window, cx);
                        })
                    })
                    .children(tab.glyph.map(|glyph| div().flex_none().mr(space::S).child(icon(glyph, IconSize::Sm))))
                    .map(|this| match tab.face {
                        Face::Label(label) => {
                            this.child(div().w(width).truncate().child(label)).when(width >= LABEL_MOST, |this| {
                                this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            })
                        }
                        Face::Icon(glyph) => {
                            let glyph = icon(glyph, IconSize::Md);
                            this.child(tab.color.map_or(glyph.clone(), |color| glyph.text_color(color)))
                                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        }
                    })
                    .children(tab.count.map(|count| {
                        div()
                            .ml(space::XS)
                            .typeset(Type::Count, cx)
                            .text_color(muted_ink(here, cx))
                            .child(SharedString::from(count.to_string()))
                    }))
                    .children(close.map(|close| close_button(&name, index, close)))
                    .a11y_disabled(off)
            }))
            .children(more)
    }
}

#[cfg(test)]
mod tests {
    use super::{stepped, tabs_that_fit};
    use gpui::px;

    #[test]
    fn tabs_without_room_go_into_more() {
        let widths = [px(40.), px(60.), px(50.), px(100.)];
        let fit = |room| tabs_that_fit(&widths, px(45.), px(18.), px(room));
        // All of them with the gaps between, and no More.
        assert_eq!(fit(262.), 4);
        // More takes the name of the widest it holds.
        assert_eq!(fit(261.), 2, "40 + 60 + 50, three gaps and 118 are 280");
        assert_eq!(fit(226.), 2);
        assert_eq!(fit(225.), 1);
        assert_eq!(fit(10.), 0);
    }

    #[test]
    fn the_arrows_stop_at_the_ends() {
        let all = [true; 3];
        assert_eq!(stepped("right", 0, &all), Some(1));
        assert_eq!(stepped("right", 2, &all), Some(2));
        assert_eq!(stepped("left", 0, &all), Some(0));
        assert_eq!(stepped("end", 0, &all), Some(2));
        assert_eq!(stepped("home", 2, &all), Some(0));
        assert_eq!(stepped("down", 0, &all), None);
        // Past one that's off, and never onto it.
        assert_eq!(stepped("right", 0, &[true, false, true]), Some(2));
        assert_eq!(stepped("right", 0, &[true, false]), Some(0));
        assert_eq!(stepped("end", 0, &[true, true, false]), Some(1));
    }
}
