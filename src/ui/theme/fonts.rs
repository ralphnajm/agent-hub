//! Work around GPUI's Linux backend treating variable fonts as one face per style.
//! Register only the missing heavier faces of the selected families. The system
//! keeps providing the regular faces, including all their layout metrics.

use std::borrow::Cow;

use gpui::{App, FontId, FontStyle, FontWeight, TextSystem, font};
use gpui_component::ActiveTheme;

const ADWAITA: &str = "Adwaita Sans";
const NOTO_MONO: &str = "Noto Sans Mono";
const ADWAITA_WEIGHTS: &[&[u8]] = &[
    include_bytes!("../../../assets/fonts/AdwaitaSans-Medium.ttf"),
    include_bytes!("../../../assets/fonts/AdwaitaSans-Semibold.ttf"),
    include_bytes!("../../../assets/fonts/AdwaitaSans-Bold.ttf"),
    include_bytes!("../../../assets/fonts/AdwaitaSans-MediumItalic.ttf"),
    include_bytes!("../../../assets/fonts/AdwaitaSans-SemiboldItalic.ttf"),
    include_bytes!("../../../assets/fonts/AdwaitaSans-BoldItalic.ttf"),
];
const NOTO_MONO_BOLD: &[&[u8]] = &[include_bytes!("../../../assets/fonts/NotoSansMono-Bold.ttf")];
const WEIGHTS: [FontWeight; 4] = [FontWeight::NORMAL, FontWeight::MEDIUM, FontWeight::SEMIBOLD, FontWeight::BOLD];

pub(super) fn restore_weights(cx: &mut App) {
    let theme = cx.theme();
    let text = cx.text_system();
    let sans_added = theme.font_family == ADWAITA && has_regular(text, ADWAITA) && repair_adwaita(text);
    let mono_added = theme.mono_font_family == NOTO_MONO && has_regular(text, NOTO_MONO) && repair_noto_mono(text);
    if sans_added || mono_added {
        cx.refresh_windows();
    }
}

// A custom theme can name a family that is not installed. Don't install
// only heavy faces alongside a missing regular face.
fn has_regular(text: &TextSystem, family: &'static str) -> bool {
    let id = face(text, family, FontStyle::Normal, FontWeight::NORMAL);
    text.get_font_for_id(id).is_some_and(|matched| matched.family == family)
}

fn repair_adwaita(text: &TextSystem) -> bool {
    [FontStyle::Normal, FontStyle::Italic].into_iter().any(|style| {
        let faces = WEIGHTS.map(|weight| face(text, ADWAITA, style, weight));
        faces.windows(2).any(|pair| pair[0] == pair[1])
    }) && add_faces(text, ADWAITA_WEIGHTS)
}

fn repair_noto_mono(text: &TextSystem) -> bool {
    let [regular, bold] =
        [FontWeight::NORMAL, FontWeight::BOLD].map(|weight| face(text, NOTO_MONO, FontStyle::Normal, weight));
    regular == bold && add_faces(text, NOTO_MONO_BOLD)
}

fn face(text: &TextSystem, family: &'static str, style: FontStyle, weight: FontWeight) -> FontId {
    let mut font = font(family);
    font.weight = weight;
    font.style = style;
    text.resolve_font(&font)
}

fn add_faces(text: &TextSystem, faces: &[&'static [u8]]) -> bool {
    if let Err(err) = text.add_fonts(faces.iter().copied().map(Cow::Borrowed).collect()) {
        tracing::warn!("Could not register fonts for text emphasis: {err:#}");
        false
    } else {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heavier_faces_stay_distinct_without_replacing_regular() {
        let text = TextSystem::new(gpui_platform::current_platform(true).text_system());
        let installed = text.all_font_names();
        let adwaita_installed = installed.iter().any(|name| name == ADWAITA);
        let noto_installed = installed.iter().any(|name| name == NOTO_MONO);
        let styles = [FontStyle::Normal, FontStyle::Italic];
        let regular_sans =
            adwaita_installed.then(|| styles.map(|style| face(&text, ADWAITA, style, FontWeight::NORMAL)));
        let regular_mono = noto_installed.then(|| face(&text, NOTO_MONO, FontStyle::Normal, FontWeight::NORMAL));

        // Exercise the runtime repair on hosts that have the system faces; on
        // other machines still test that GPUI can use the bundled faces.
        if adwaita_installed {
            repair_adwaita(&text);
        } else {
            add_faces(&text, ADWAITA_WEIGHTS);
        }
        if noto_installed {
            repair_noto_mono(&text);
        } else {
            add_faces(&text, NOTO_MONO_BOLD);
        }

        let mut heavy = std::collections::HashSet::new();
        for style in styles {
            for weight in [FontWeight::MEDIUM, FontWeight::SEMIBOLD, FontWeight::BOLD] {
                assert!(heavy.insert(face(&text, ADWAITA, style, weight)), "lost {weight:?} {style:?}");
            }
        }
        if let Some(regular_sans) = regular_sans {
            for (style, regular) in styles.into_iter().zip(regular_sans) {
                assert_eq!(face(&text, ADWAITA, style, FontWeight::NORMAL), regular);
                assert!(!heavy.contains(&regular));
            }
        }
        let bold = face(&text, NOTO_MONO, FontStyle::Normal, FontWeight::BOLD);
        assert_eq!(text.get_font_for_id(bold).unwrap().family, NOTO_MONO);
        if let Some(regular) = regular_mono {
            assert_eq!(face(&text, NOTO_MONO, FontStyle::Normal, FontWeight::NORMAL), regular);
            assert_ne!(bold, regular);
        }
    }
}
