//! Labels as they're drawn: a dot of the label's colour, and on a chip its name.

use ar_tasks::Label;
use gpui::{
    AnyElement, App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Rgba, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex};

use crate::ui::sizes::{SizeExt as _, Text};

/// A label's colour as its host or the app gave it; the muted text's when it says none.
pub fn color(value: &str, cx: &App) -> Hsla {
    Rgba::try_from(value).map_or_else(|_| cx.theme().muted_foreground, Hsla::from)
}

pub fn dot(value: &str, cx: &App) -> gpui::Div {
    div().flex_none().size(px(8.)).rounded_full().bg(color(value, cx))
}

fn chip_frame(cx: &App) -> gpui::Div {
    let theme = cx.theme();
    h_flex()
        .h_5()
        .flex_none()
        .gap_1()
        .px_1p5()
        .rounded_full()
        .border_1()
        .border_color(theme.border)
        .text(Text::Xs, cx)
        .text_color(theme.muted_foreground)
}

/// A chip as a row has it, where a long name is cut short.
pub fn chip(label: &Label, cx: &App) -> AnyElement {
    named(label, px(140.), cx)
}

/// A chip as wide as its name, up to the width of the ticket's sidebar.
pub fn full_chip(label: &Label, cx: &App) -> AnyElement {
    named(label, px(232.), cx)
}

fn named(label: &Label, width: Pixels, cx: &App) -> AnyElement {
    chip_frame(cx)
        .max_w(width)
        .child(dot(&label.color, cx))
        .child(div().min_w_0().truncate().child(SharedString::from(label.name.clone())))
        .into_any_element()
}

/// The first `shown` of `labels` as chips, then how many more there are, named in its tooltip.
/// `id` keeps the elements of two rows apart.
pub fn chips(id: &str, labels: &[&Label], shown: usize, cx: &App) -> Vec<AnyElement> {
    // One more than fit takes the room the count would.
    let shown = if labels.len() == shown + 1 { labels.len() } else { shown };
    let mut chips: Vec<AnyElement> = labels.iter().take(shown).map(|label| chip(label, cx)).collect();
    if let Some(rest) = labels.get(shown..).filter(|rest| !rest.is_empty()) {
        chips.push(more(id, rest.len(), format!("+{}", rest.len()), rest, cx));
    }
    chips
}

/// The labels as their dots alone, for a narrow row; their names are in the tooltip.
pub fn dots(id: String, labels: &[&Label], cx: &App) -> AnyElement {
    let names = names(labels);
    h_flex()
        .id(SharedString::from(id))
        .flex_none()
        .gap_0p5()
        .children(labels.iter().take(5).map(|label| dot(&label.color, cx)))
        .tooltip(move |window, cx| Tooltip::new(names.clone()).build(window, cx))
        .into_any_element()
}

fn names(labels: &[&Label]) -> SharedString {
    labels.iter().map(|label| label.name.as_str()).collect::<Vec<_>>().join(", ").into()
}

fn more(id: &str, count: usize, text: String, labels: &[&Label], cx: &App) -> AnyElement {
    let names = names(labels);
    chip_frame(cx)
        .id(SharedString::from(format!("{id}-more-{count}")))
        .child(SharedString::from(text))
        .tooltip(move |window, cx| Tooltip::new(names.clone()).build(window, cx))
        .into_any_element()
}
