//! A plan's usage, one meter a period: how much of it is used and when it resets. The same in
//! Settings and in the status bar's popover.

use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, Role, StatefulInteractiveElement as _,
    Styled as _, div, relative,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::ui::sizes::{SizeExt as _, Type, space};
use crate::usage::clock_time;
use ar_agents::usage::{UsageStatus, UsageWindow};

/// How close a share used is to the limit.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Level {
    Normal,
    Warning,
    Full,
}

pub(super) fn level(used: f64) -> Level {
    if used >= 100. {
        Level::Full
    } else if used >= 80. {
        Level::Warning
    } else {
        Level::Normal
    }
}

/// `window` in words. One whose reset has passed wasn't read since, so it says when it was rather than
/// guess the next.
fn words(window: &UsageWindow, read_at: i64, now: i64) -> String {
    let used = format!("{:.0}% used", window.used_percent);
    match window.resets_at {
        Some(at) if at > now => format!("{used} · resets {}", clock_time(at, now)),
        Some(_) if read_at > 0 => format!("{used} · read {}", clock_time(read_at, now)),
        _ => used,
    }
}

/// The meters of what `status` has.
pub(super) fn meters(status: &UsageStatus, now: i64, cx: &App) -> Vec<AnyElement> {
    status.windows.iter().map(|window| meter(window, status.read_at, now, cx).into_any_element()).collect()
}

#[expect(clippy::cast_possible_truncation, reason = "the bar's fraction is between zero and one")]
fn meter(window: &UsageWindow, read_at: i64, now: i64, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let used = window.used_percent;
    let fill = match level(used) {
        Level::Normal => theme.primary,
        Level::Warning => theme.warning,
        Level::Full => theme.danger,
    };
    let words = words(window, read_at, now);
    v_flex()
        .id(window.id.clone())
        .role(Role::ProgressIndicator)
        .aria_label(window.label.clone())
        .aria_min_numeric_value(0.)
        .aria_max_numeric_value(100.)
        .aria_numeric_value(used.clamp(0., 100.))
        .aria_value(words.clone())
        .gap(space::XS)
        .child(
            h_flex()
                .gap(space::S)
                .justify_between()
                .typeset(Type::Body, cx)
                .child(div().min_w_0().truncate().child(window.label.clone()))
                .child(div().flex_none().text_color(theme.muted_foreground).child(words)),
        )
        .child(
            div()
                .w_full()
                .h(space::XS)
                .rounded_full()
                .bg(theme.secondary)
                .child(div().h_full().rounded_full().bg(fill).w(relative((used / 100.).clamp(0., 1.) as f32))),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_by_share_used() {
        assert_eq!(level(79.9), Level::Normal);
        assert_eq!(level(80.), Level::Warning);
        assert_eq!(level(99.), Level::Warning);
        assert_eq!(level(100.), Level::Full);
    }

    #[test]
    fn a_period_says_what_is_used_and_when_it_resets_or_was_read() {
        let now = 1_800_000_000;
        let window =
            |resets_at| UsageWindow { id: "five_hour".into(), label: "5-hour".into(), used_percent: 45.2, resets_at };
        let soon = now + 3600;
        assert_eq!(words(&window(Some(soon)), now, now), format!("45% used · resets {}", clock_time(soon, now)));
        let read = now - 7200;
        assert_eq!(words(&window(Some(now - 60)), read, now), format!("45% used · read {}", clock_time(read, now)));
        assert_eq!(words(&window(Some(now - 60)), 0, now), "45% used");
        assert_eq!(words(&window(None), read, now), "45% used");
    }
}
