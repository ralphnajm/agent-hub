//! The path in the top bar, the way back on every page: plain text, each crumb but the last a link
//! to that page, the last where you are. Crumbs in the middle fold into a menu where there are too
//! many of them, and the last is cut short last of all.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex};

use super::avatar::BotAvatar;
use super::copy_button::CopyFeedback;
use super::resize_handle::workspace_width;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Type, space};
use ar_tasks::TaskId;

/// The main area is narrow under this.
pub(super) const NARROW: f32 = 720.;

/// What leads the first crumb.
#[derive(Clone)]
pub(super) enum Mark {
    /// Its section's icon.
    Icon(IconName),
    /// The bot's avatar.
    Bot(String),
}

pub(super) type Go = Rc<dyn Fn(&mut Window, &mut App)>;

/// A page of the path.
#[derive(Clone)]
pub(super) struct Crumb {
    pub label: SharedString,
    pub mark: Option<Mark>,
    /// Goes to it; unused on the last, where the user is.
    pub go: Go,
    /// Copies the ticket's key, after it on its own page.
    pub copy: Option<(Entity<CopyFeedback>, TaskId)>,
}

/// The crumbs that fold into the menu, of `count` where `most` fit: those after the first, so the
/// last ones stay.
fn folded(count: usize, most: usize) -> Range<usize> {
    // The menu takes one of the places.
    if count > most { 1..count + 2 - most.max(3) } else { 0..0 }
}

/// The path `crumbs`, from its section's page to where the user is.
pub(super) fn breadcrumbs(crumbs: &[Crumb], window: &Window, cx: &App) -> AnyElement {
    let narrow = workspace_width(window, cx) < px(NARROW);
    let muted = cx.theme().muted_foreground;
    let fold = folded(crumbs.len(), if narrow { 3 } else { 4 });
    let last = crumbs.len().saturating_sub(1);
    let chevron = || icon(IconName::ChevronRight, IconSize::Sm).flex_none().into_any_element();
    let mut row = h_flex()
        .id("breadcrumbs")
        .role(gpui::Role::Navigation)
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .gap(space::XS)
        .typeset(Type::Body, cx)
        .text_color(muted);
    for (index, crumb) in crumbs.iter().enumerate() {
        if fold.contains(&index) {
            if index == fold.start {
                row = row.child(chevron()).child(folded_menu(crumbs[fold.clone()].to_vec()));
            }
            continue;
        }
        if index > 0 {
            row = row.child(chevron());
        }
        row = row.child(if index == last {
            here(crumb, cx)
        } else {
            link(index, crumb, index + 1 == last, px(if narrow { 120. } else { 200. }), cx)
        });
    }
    row.into_any_element()
}

fn mark(crumb: &Crumb) -> Option<AnyElement> {
    crumb.mark.as_ref().map(|mark| match mark {
        Mark::Icon(name) => icon(*name, IconSize::Sm).flex_none().into_any_element(),
        Mark::Bot(id) => BotAvatar::new(id.clone(), IconSize::Md.px()).into_any_element(),
    })
}

/// A page to go back to: Escape goes to the `nearest`.
fn link(index: usize, crumb: &Crumb, nearest: bool, most: gpui::Pixels, cx: &App) -> AnyElement {
    let name = SharedString::from(format!("Back to {}", crumb.label));
    let tip = if nearest { SharedString::from(format!("{name} (Esc)")) } else { name.clone() };
    let (go, hover) = (crumb.go.clone(), cx.theme().foreground);
    h_flex()
        .id(("crumb", index))
        .role(gpui::Role::Link)
        .aria_label(name)
        .tab_index(0)
        .max_w(most)
        .min_w(px(24.))
        .h_7()
        .gap(space::S)
        .cursor_pointer()
        .hover(move |style| style.text_color(hover))
        .focus_visible(move |style| style.text_color(hover))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .on_click(move |_, window, cx| go(window, cx))
        .children(mark(crumb))
        .child(div().min_w_0().truncate().child(crumb.label.clone()))
        .into_any_element()
}

/// The last crumb, which takes the room left and is cut short, with all of it on hover.
fn here(crumb: &Crumb, cx: &App) -> AnyElement {
    let full = crumb.label.clone();
    h_flex()
        .id("crumb-here")
        .role(gpui::Role::Heading)
        .aria_label(SharedString::from(format!("{full}, current page")))
        .flex_1()
        .min_w(px(48.))
        .gap(space::S)
        .children(mark(crumb))
        .child(
            div()
                .id("crumb-here-label")
                .min_w_0()
                .truncate()
                .text_color(cx.theme().foreground)
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                .child(crumb.label.clone()),
        )
        .children(crumb.copy.as_ref().map(|(feedback, ticket)| {
            CopyFeedback::ticket_button(feedback, "crumb-copy", *ticket, crumb.label.to_string(), cx)
        }))
        .into_any_element()
}

fn folded_menu(crumbs: Vec<Crumb>) -> AnyElement {
    Button::new("crumbs-folded")
        .icon(icon(IconName::Ellipsis, IconSize::Sm))
        .ghost()
        .small()
        .flex_none()
        .accessibility_label("Pages between")
        .tooltip("Pages between")
        .dropdown_menu(move |menu, _, _| {
            crumbs.iter().fold(menu, |menu, crumb| {
                let go = crumb.go.clone();
                menu.item(PopupMenuItem::new(crumb.label.clone()).on_click(move |_, window, cx| go(window, cx)))
            })
        })
        .into_any_element()
}

/// The top bar's part of a page: its path, then `actions` on the right.
pub(super) fn bar(crumbs: &[Crumb], actions: Vec<AnyElement>, window: &Window, cx: &App) -> AnyElement {
    h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .pl(space::L)
        .pr(space::S)
        .gap(space::XS)
        .typeset(Type::Body, cx)
        .child(breadcrumbs(crumbs, window, cx))
        .when(!actions.is_empty(), |bar| bar.children(actions))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::folded;

    /// The crumbs shown of `count`, with `-1` for the menu.
    fn shown(count: usize, most: usize) -> Vec<i32> {
        let fold = folded(count, most);
        let index = |index: usize| i32::try_from(index).unwrap();
        (0..count)
            .filter_map(|at| {
                if at == fold.start && !fold.is_empty() { Some(-1) } else { (!fold.contains(&at)).then(|| index(at)) }
            })
            .collect()
    }

    #[test]
    fn the_middle_folds_where_there_are_too_many() {
        assert_eq!(shown(1, 4), [0]);
        assert_eq!(shown(2, 4), [0, 1]);
        assert_eq!(shown(4, 4), [0, 1, 2, 3]);
        assert_eq!(shown(5, 4), [0, -1, 3, 4]);
        assert_eq!(shown(6, 4), [0, -1, 4, 5]);
        // Narrow.
        assert_eq!(shown(2, 3), [0, 1]);
        assert_eq!(shown(3, 3), [0, 1, 2]);
        assert_eq!(shown(4, 3), [0, -1, 3]);
        assert_eq!(shown(6, 3), [0, -1, 5]);
    }
}
