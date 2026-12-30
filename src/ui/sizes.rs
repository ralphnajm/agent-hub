//! The app's text and icon sizes. UI code takes every size from here, never
//! from GPUI's rem-based helpers or a hard-coded number, so nothing ends up
//! smaller than the minimums in DESIGN.md.

use gpui::{App, FontWeight, Pixels, Styled, px};
use gpui_component::ActiveTheme as _;

pub const NAV_RAIL_WIDTH: Pixels = px(52.);
pub const NAV_BUTTON_SIZE: Pixels = px(36.);
pub const CHIP_THUMBNAIL: Pixels = px(20.);
/// A bot's avatar on its settings page and the New bot form.
pub const BOT_AVATAR_LARGE: Pixels = px(40.);
pub const TITLE_BAR_HEIGHT: Pixels = px(40.);
pub const TITLE_BAR_CONTROL_SIZE: Pixels = px(32.);

/// The steps between things, in pixels at any text size. Whoever holds two things owns the gap
/// between them, once.
#[allow(dead_code, reason = "the whole scale, which the screens move to one by one")]
pub mod space {
    use gpui::{Pixels, px};

    /// Paired glyphs, tabs, a label and its detail.
    pub const XS: Pixels = px(4.);
    /// An icon and its label, related controls, stacked cards.
    pub const S: Pixels = px(8.);
    /// The inside of cards and editors.
    pub const M: Pixels = px(12.);
    /// The inside of panels, and blocks that follow each other.
    pub const L: Pixels = px(16.);
    /// Page margins and sections.
    pub const XL: Pixels = px(24.);
    /// Large groups, and the top of a page to read.
    pub const XXL: Pixels = px(32.);
    /// The least room around what's centered on an empty page.
    pub const XXXL: Pixels = px(48.);
}

/// No text is smaller than this.
pub const MIN_TEXT: f32 = 12.;
/// No icon is smaller than this.
pub const MIN_ICON: f32 = 14.;
/// The theme's base font size never goes below this; gpui-component's widgets
/// size their text and icons from it.
pub const MIN_BASE: f32 = 16.;

/// A step of the type scale. The sizes come from the theme's typography tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Text {
    /// 12px: only for secondary labels such as badges, times and keyboard hints.
    Xs,
    /// 14px: most of the interface.
    Sm,
    /// 16px: the conversation and the message box.
    Base,
    /// 18px.
    Lg,
    /// 20px: screen titles.
    Xl,
}

impl Text {
    /// The size, scaled by the Text size setting; never below [`MIN_TEXT`].
    pub fn px(self, cx: &App) -> Pixels {
        let tokens = cx.theme().typography_tokens();
        let scale = crate::ui::settings::prefs(cx).text_scale;
        let size = match self {
            Self::Xs => tokens.xs.size * scale,
            Self::Sm => tokens.sm.size * scale,
            // The base size is the theme's, which the setting already scaled.
            Self::Base => tokens.md.size,
            Self::Lg => tokens.lg.size * scale,
            Self::Xl => tokens.xl.size * scale,
        };
        size.max(px(MIN_TEXT))
    }
}

impl Text {
    /// The size and line height at the default text size.
    fn nominal(self) -> (f32, f32) {
        match self {
            Self::Xs => (12., 16.),
            Self::Sm => (14., 20.),
            Self::Base => (16., 24.),
            Self::Lg => (18., 26.),
            Self::Xl => (20., 28.),
        }
    }

    /// The height of a line of text that is `size` tall: the nominal one, grown with the text.
    fn line_at(self, size: f32) -> f32 {
        let (nominal, line) = self.nominal();
        // A hair less, so that a float's error doesn't round up to a pixel more.
        (line * size / nominal - 0.005).ceil()
    }

    /// The height of a line of it, scaled as the text is.
    pub fn line(self, cx: &App) -> Pixels {
        px(self.line_at(f32::from(self.px(cx))))
    }
}

/// What a piece of text is, which gives its size, line height and weight at once. Nothing changes
/// size as it's selected.
#[allow(dead_code, reason = "the whole scale, which the screens move to one by one")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    /// A time, a key, a repo or a shortcut.
    Meta,
    /// A number beside a name.
    Count,
    /// Rows, menus, values and controls.
    Body,
    /// Buttons, what's selected, sidebar headings and card titles.
    Label,
    /// A panel's sections and unread titles.
    Section,
    /// Messages, descriptions and comments.
    Prose,
    /// What an empty screen is missing.
    EmptyTitle,
    /// A section of a page to read, and questions.
    ProseSection,
    /// The title of a page.
    Title,
}

impl Type {
    pub fn text(self) -> Text {
        match self {
            Self::Meta | Self::Count => Text::Xs,
            Self::Body | Self::Label | Self::Section => Text::Sm,
            Self::Prose | Self::EmptyTitle | Self::ProseSection => Text::Base,
            Self::Title => Text::Xl,
        }
    }

    pub fn weight(self) -> FontWeight {
        match self {
            Self::Meta | Self::Body | Self::Prose => FontWeight::NORMAL,
            Self::Count | Self::Label | Self::EmptyTitle => FontWeight::MEDIUM,
            Self::Section | Self::ProseSection | Self::Title => FontWeight::SEMIBOLD,
        }
    }
}

/// The height of a row of the shared parts. It grows with the text it holds; compact density takes
/// room only from one-line rows, never from text, controls or two-line spacing.
#[allow(dead_code, reason = "the whole scale, which the screens move to one by one")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowHeight {
    /// A sidebar section's name, a control, a menu's row, a group of tabs.
    Heading,
    /// A one-line row of a sidebar.
    Line,
    /// A row with a second line of detail.
    Detail,
    /// A row of a list or a table.
    List,
    /// A property and its value.
    Fact,
    /// A property that is only read, in a preview.
    Preview,
    /// A setting and its control.
    Setting,
    /// A setting with a line under its name.
    SettingHint,
}

impl RowHeight {
    /// Its height with `sm` and `xs` as the heights of a line of [`Text::Sm`] and [`Text::Xs`].
    fn at(self, sm: f32, xs: f32, compact: bool) -> f32 {
        let height = match self {
            Self::Line if compact => 32.,
            Self::List if compact => 36.,
            Self::Heading => 32.,
            Self::Line | Self::Fact => 36.,
            Self::List => 40.,
            Self::Detail => 60.,
            Self::Preview => 28.,
            Self::Setting => 48.,
            Self::SettingHint => 64.,
        };
        let more = sm - Text::Sm.nominal().1;
        let detail = if matches!(self, Self::Detail | Self::SettingHint) { xs - Text::Xs.nominal().1 } else { 0. };
        height + more + detail
    }

    /// The one height to lay out, paint and hit-test the row at.
    pub fn px(self, cx: &App) -> Pixels {
        let compact = crate::ui::settings::prefs(cx).compact();
        px(self.at(f32::from(Text::Sm.line(cx)), f32::from(Text::Xs.line(cx)), compact))
    }
}

/// A step of the icon scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSize {
    /// 14px: icons beside small text and in compact buttons.
    Sm,
    /// 16px: icons beside body text.
    Md,
    /// 20px: icons that lead a row, such as a repo's or an agent's.
    Lg,
    /// 24px: marks, such as an agent's on the start screen.
    Xl,
}

impl IconSize {
    pub fn px(self) -> Pixels {
        let size: f32 = match self {
            Self::Sm => 14.,
            Self::Md => 16.,
            Self::Lg => 20.,
            Self::Xl => 24.,
        };
        px(size.max(MIN_ICON))
    }
}

/// Sizes from the scales for any element.
pub trait SizeExt: Styled + Sized {
    /// Sets the text size to a step of the type scale.
    fn text(self, step: Text, cx: &App) -> Self {
        self.text_size(step.px(cx))
    }

    /// Sets the size, line height and weight of what the text is.
    fn typeset(self, what: Type, cx: &App) -> Self {
        self.text_size(what.text().px(cx)).line_height(what.text().line(cx)).font_weight(what.weight())
    }
}

impl<E: Styled> SizeExt for E {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_never_below_the_minimum() {
        for size in [IconSize::Sm, IconSize::Md, IconSize::Lg, IconSize::Xl] {
            assert!(size.px() >= px(MIN_ICON), "{size:?}");
        }
    }

    #[test]
    fn lines_grow_with_the_text_and_round_up() {
        for (step, size, line) in [
            (Text::Sm, 14., 20.),
            (Text::Sm, 14. * 1.1, 22.),
            (Text::Sm, 14. * 1.25, 25.),
            (Text::Xs, 12. * 1.1, 18.),
            (Text::Base, 16. * 1.2, 29.),
            (Text::Xl, 20. * 1.5, 42.),
        ] {
            assert!((step.line_at(size) - line).abs() < 1e-3, "{step:?} at {size}: {}", step.line_at(size));
        }
    }

    /// The height of `row` with the text `scale` times its default size.
    fn height(row: RowHeight, scale: f32, compact: bool) -> f32 {
        row.at(Text::Sm.line_at(14. * scale), Text::Xs.line_at(12. * scale), compact)
    }

    #[test]
    fn compact_density_takes_room_only_from_one_line_rows() {
        let heights = |compact| {
            [
                RowHeight::Heading,
                RowHeight::Line,
                RowHeight::Detail,
                RowHeight::List,
                RowHeight::Fact,
                RowHeight::Preview,
                RowHeight::Setting,
                RowHeight::SettingHint,
            ]
            .map(|row| height(row, 1., compact))
        };
        assert_eq!(heights(false).map(f32::round), [32., 36., 60., 40., 36., 28., 48., 64.]);
        assert_eq!(heights(true).map(f32::round), [32., 32., 60., 36., 36., 28., 48., 64.]);
    }

    #[test]
    fn rows_grow_by_what_their_lines_do() {
        for compact in [false, true] {
            for scale in [1.1, 1.25, 1.5] {
                let (sm, xs) = (Text::Sm.line_at(14. * scale) - 20., Text::Xs.line_at(12. * scale) - 16.);
                assert!(sm > 0. && xs > 0.);
                let grown = |row| height(row, scale, compact) - height(row, 1., compact);
                assert!((grown(RowHeight::Line) - sm).abs() < 1e-3);
                assert!((grown(RowHeight::Detail) - sm - xs).abs() < 1e-3);
            }
        }
    }

    /// The UI's sources size text and icons only through this module, so the
    /// minimums hold: no rem-based text helpers, no extra-small sizes and no
    /// hard-coded font sizes.
    #[test]
    fn sources_use_the_size_scales() {
        let forbidden = [
            ".text_xs()",
            ".text_sm()",
            ".text_base()",
            ".text_lg()",
            ".text_xl()",
            ".text_2xl()",
            ".text_3xl()",
            ".xsmall()",
            ".text_size(",
            ".size_2()",
            ".size_2p5()",
            ".size_3()",
        ];
        let mut problems = Vec::new();
        for path in crate::ui::sources() {
            if path.ends_with("sizes.rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            for (number, line) in source.lines().enumerate() {
                for pattern in forbidden.iter().filter(|pattern| line.contains(*pattern)) {
                    problems.push(format!("{}:{}: {pattern}", path.display(), number + 1));
                }
            }
        }
        assert!(problems.is_empty(), "sizes below the minimums or outside the scales:\n{}", problems.join("\n"));
    }

    #[test]
    fn the_built_in_theme_keeps_the_base_size() {
        let themes: serde_json::Value = serde_json::from_str(include_str!("../../themes/agent-hub.json")).unwrap();
        for theme in themes["themes"].as_array().unwrap() {
            let base = theme["font.size"].as_f64().unwrap();
            assert!(base >= f64::from(MIN_BASE), "{}", theme["name"]);
        }
    }
}
