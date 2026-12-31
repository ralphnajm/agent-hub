//! What a row, tab or card looks like under the pointer, pressed, selected and with the keyboard on
//! it: three steps of the text's own color over whatever it lies on, and a ring for the keyboard.

use gpui::{
    App, BoxShadow, FontWeight, Hsla, InteractiveElement, StatefulInteractiveElement, StyleRefinement, Styled,
    prelude::FluentBuilder, px,
};
use gpui_component::ActiveTheme as _;

/// How strongly the text's color covers the surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fill {
    Hover,
    Pressed,
    Selected,
}

impl Fill {
    fn opacity(self, dark: bool) -> f32 {
        match (self, dark) {
            (Self::Hover, true) => 0.05,
            (Self::Pressed, true) => 0.09,
            (Self::Selected, true) => 0.12,
            (Self::Hover, false) => 0.04,
            (Self::Pressed, false) => 0.07,
            (Self::Selected, false) => 0.10,
        }
    }

    fn color(self, cx: &App) -> Hsla {
        let theme = cx.theme();
        theme.foreground.opacity(self.opacity(theme.mode.is_dark()))
    }
}

/// How far muted text goes toward the text's color on a selected fill, which takes from its contrast.
const MUTED_ON_SELECTED: f32 = 0.3;

fn muted_on(muted: Hsla, foreground: Hsla, selected: bool) -> Hsla {
    if selected { muted.blend(foreground.opacity(MUTED_ON_SELECTED)) } else { muted }
}

/// Muted text and icons in a row, still easy to read when it's selected.
pub fn muted_ink(selected: bool, cx: &App) -> Hsla {
    muted_on(cx.theme().muted_foreground, cx.theme().foreground, selected)
}

/// What the choices of a setting lie on together: a step off any surface, a dialog's too.
pub(super) fn track(cx: &App) -> Hsla {
    Fill::Hover.color(cx)
}

/// The keyboard's ring, inside the bounds so that nothing moves.
pub(super) fn ring(cx: &App) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), cx.theme().ring).spread_radius(px(1.)).inset()]
}

/// The edge of where what's dragged would land, inside its bounds.
pub fn drop_ring(cx: &App) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(0.), cx.theme().drag_border).spread_radius(px(1.)).inset()]
}

/// The states of anything that can be picked. Selected stays selected under the pointer, and only the
/// keyboard brings the ring.
pub trait Selectable: InteractiveElement + StatefulInteractiveElement + Styled + FluentBuilder + Sized {
    fn selectable(self, selected: bool, cx: &App) -> Self {
        let fill = |state: Fill| {
            let color = if selected { Fill::Selected } else { state }.color(cx);
            move |style: StyleRefinement| style.bg(color)
        };
        let ring = ring(cx);
        self.when(selected, |this| {
            this.bg(Fill::Selected.color(cx)).text_color(cx.theme().foreground).font_weight(FontWeight::MEDIUM)
        })
        .hover(fill(Fill::Hover))
        .active(fill(Fill::Pressed))
        .focus_visible(move |style| style.shadow(ring))
    }

    /// The states of a card, which has a surface of its own under them.
    fn selectable_card(self, cx: &App) -> Self {
        let surface = cx.theme().muted;
        let fill = |state: Fill| {
            let color = surface.blend(state.color(cx));
            move |style: StyleRefinement| style.bg(color)
        };
        let ring = ring(cx);
        self.bg(surface)
            .hover(fill(Fill::Hover))
            .active(fill(Fill::Pressed))
            .focus_visible(move |style| style.shadow(ring))
    }

    /// Marks it as where the keys are in a list that has the keyboard as a whole.
    fn keys_here(self, here: bool, cx: &App) -> Self {
        self.when(here, |this| this.shadow(ring(cx)))
    }

    /// Outlines what's open in a list where several are selected, itself among them or not.
    fn open_among_selected(self, cx: &App) -> Self {
        let color = cx.theme().muted_foreground;
        self.shadow(vec![BoxShadow::new(px(0.), px(0.), color).spread_radius(px(1.)).inset()])
    }
}

impl<E: InteractiveElement + StatefulInteractiveElement + Styled + FluentBuilder> Selectable for E {}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Rgba;

    /// How much two opaque colors differ, as WCAG counts it.
    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let light = |color: Hsla| {
            let Rgba { r, g, b, .. } = color.to_rgb();
            let linear = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_reads_and_the_ring_shows_in_every_state_of_both_themes() {
        let set: serde_json::Value = serde_json::from_str(include_str!("../../../themes/agent-hub.json")).unwrap();
        for theme in set["themes"].as_array().unwrap() {
            let dark = theme["mode"] == "dark";
            let color =
                |name: &str| -> Hsla { Rgba::try_from(theme["colors"][name].as_str().unwrap()).unwrap().into() };
            let (text, quiet) = (color("foreground"), color("muted.foreground"));
            for surface in ["background", "sidebar.background"] {
                for state in [Fill::Hover, Fill::Pressed, Fill::Selected] {
                    let under = color(surface).blend(text.opacity(state.opacity(dark)));
                    let muted = muted_on(quiet, text, state == Fill::Selected);
                    let place = format!("{} {surface} {state:?}", theme["name"]);
                    assert!(contrast(text, under) >= 4.5, "{place}: text");
                    assert!(contrast(muted, under) >= 4.5, "{place}: muted {}", contrast(muted, under));
                    assert!(contrast(color("ring"), under) >= 3., "{place}: ring");
                }
            }
        }
    }

    #[test]
    fn hover_press_and_selected_are_told_apart() {
        for dark in [true, false] {
            let [hover, pressed, selected] =
                [Fill::Hover, Fill::Pressed, Fill::Selected].map(|fill| fill.opacity(dark));
            assert!(hover < pressed && pressed < selected);
        }
    }
}
