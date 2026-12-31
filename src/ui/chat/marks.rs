//! Quiet marks in the conversation: the agent's thinking (folded, opens to
//! its text when the agent shares it), where the conversation was
//! compacted, where the thread went on with another agent, where a chat used
//! to receive a task status prompt, and where the app had the agent go on.

use super::ChatView;
use super::find::{self, Part};
use super::items::line;

use gpui::{
    App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::runner::AppPrompt;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text, space};
use crate::ui::work_circle::{Look, work_circle};
use ar_agents::delivery::Origin;
use ar_agents::transcript::{Continued, Item, tokens_label};
use ar_tasks::TaskId;

/// What a line of the conversation opens to: on a guide under its icon, starting where its words do.
pub(super) fn opened(cx: &App) -> gpui::Div {
    let guide = IconSize::Md.px() / 2.;
    div()
        .ml(guide)
        .mb(space::S)
        .pl(space::XL - guide - gpui::px(1.))
        .border_l_1()
        .border_color(cx.theme().border)
        .text(Text::Sm, cx)
        .line_height(Text::Sm.line(cx))
        .text_color(cx.theme().muted_foreground)
}

/// "Thought for 8s", folded; the whole row opens it when there's text.
pub(super) fn render_thinking(
    text: &str,
    seconds: Option<u64>,
    index: usize,
    cx: &App,
    view: &Entity<ChatView>,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let label: SharedString = match seconds {
        None => "Thinking".into(),
        Some(0) => "Thought briefly".into(),
        Some(seconds) => format!("Thought for {}", duration(seconds)).into(),
    };
    let has_text = !text.trim().is_empty();
    let chat = view.read(cx);
    let open = has_text && (chat.is_open(index, false) || chat.find_item() == Some(index));
    let transcript = chat.transcript(cx);
    let comes_in = seconds.is_none() && transcript.busy && index + 1 == transcript.items.len();
    let look = if comes_in { Look::Working } else { Look::Settled(IconName::Brain, theme.muted_foreground) };
    let toggle = view.clone();
    v_flex()
        .child(
            line(cx)
                .id(("thinking", index))
                .when(has_text, |this| {
                    this.cursor_pointer()
                        .hover(|style| style.text_color(theme.foreground))
                        .on_click(move |_, _, cx| toggle.update(cx, |this, cx| this.toggle(index, cx)))
                })
                .child(work_circle(("thinking-mark", index), IconSize::Md, look))
                .child(label)
                .when(has_text, |this| {
                    this.child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm))
                }),
        )
        .when(open, |this| {
            this.child(opened(cx).child(find::text(("thinking-text", index), text.trim(), index, Part::Text, view, cx)))
        })
        .into_any_element()
}

/// Where the thread went on with another agent or model: one quiet line that
/// says with whom and why, and opens to what the app told that agent (the
/// handoff its session started with).
pub(super) fn render_continued(
    continued: &Continued,
    handoff: Option<&str>,
    index: usize,
    cx: &App,
    view: &Entity<ChatView>,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let handoff = handoff.map(str::trim).filter(|handoff| !handoff.is_empty());
    let chat = view.read(cx);
    let open = handoff.is_some() && (chat.is_open(index, false) || chat.find_item() == Some(index));
    let toggle = view.clone();
    v_flex()
        .child(
            line(cx)
                .id(("fresh-session", index))
                .when(handoff.is_some(), |this| {
                    this.cursor_pointer()
                        .hover(|style| style.text_color(theme.foreground))
                        .on_click(move |_, _, cx| toggle.update(cx, |this, cx| this.toggle(index, cx)))
                })
                .child(icon(IconName::CornerDownRight, IconSize::Md))
                .child(SharedString::from(continued.label()))
                .when(handoff.is_some(), |this| {
                    this.child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm))
                }),
        )
        .when_some(handoff.filter(|_| open), |this, handoff| {
            this.child(opened(cx).child(find::text(("handoff-text", index), handoff, index, Part::Text, view, cx)))
        })
        .into_any_element()
}

/// A line across the conversation where it was compacted.
pub(super) fn render_compacted(manual: bool, before: Option<u64>, after: Option<u64>, cx: &App) -> gpui::AnyElement {
    let what = if manual { "Compacted" } else { "Compacted automatically" };
    let label = match (before, after) {
        (Some(before), Some(after)) => format!("{what} · {} → {} tokens", tokens_label(before), tokens_label(after)),
        _ => what.to_owned(),
    };
    render_mark(IconName::FoldVertical, label, cx)
}

/// Older task status prompts can be recognized by their origin and generated
/// wording. An App message needs a matching task card as well.
pub(super) fn old_task_status(item: &Item) -> Option<String> {
    let Item::User { text, origin, cards, attachments, images, .. } = item else { return None };
    if !attachments.is_empty() || !images.is_empty() {
        return None;
    }
    let (id, rest) = text.split_once(" (")?;
    // A ticket's key here or on its host (`WW-9514`).
    let key = |word: &str| {
        let local = TaskId::named(word).map(|id| id.to_string());
        let hosted = || {
            let (team, number) = word.split_once('-')?;
            let letters = !team.is_empty() && team.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
            (letters && !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then(|| word.to_owned())
        };
        local.or_else(hosted)
    };
    let id = key(id)?;
    let status = match (origin, cards.as_slice()) {
        (Origin::Task, []) => rest.rsplit_once(") ")?.1,
        (Origin::Task | Origin::App, [card]) if card.text == *text => {
            let (card_id, title) = card.title.split_once(" · ")?;
            if key(card_id).as_ref() != Some(&id) {
                return None;
            }
            rest.strip_prefix(title)?.strip_prefix(") ")?
        }
        _ => return None,
    };
    let label = match status.split_once(": ").map_or(status, |(label, _)| label) {
        "was cancelled" => "was cancelled",
        "is in review" => "is in review",
        "is done" => "is done",
        _ => return None,
    };
    Some(format!("{id} {label}"))
}

pub(super) fn render_old_task_status(label: String, cx: &App) -> gpui::AnyElement {
    render_mark(IconName::ListChecks, label, cx)
}

fn render_mark(mark: IconName, label: String, cx: &App) -> gpui::AnyElement {
    let theme = cx.theme();
    let rule = || div().flex_1().h(gpui::px(1.)).bg(theme.border);
    h_flex()
        .gap_2()
        .text(Text::Xs, cx)
        .text_color(theme.muted_foreground)
        .child(rule())
        .child(icon(mark, IconSize::Sm))
        .child(SharedString::from(label))
        .child(rule())
        .into_any_element()
}

/// A line across the conversation where the app told the agent to go on for
/// the user, such as after a usage limit reset: when, rather than what it said.
pub(super) fn render_app_prompt(prompt: AppPrompt, at: Option<i64>, cx: &App) -> gpui::AnyElement {
    let (mark, label) = app_prompt_line(prompt, at);
    render_mark(mark, label, cx)
}

/// The mark and the words of that line.
pub(super) fn app_prompt_line(prompt: AppPrompt, at: Option<i64>) -> (IconName, String) {
    let mark = if prompt == AppPrompt::Restarted { IconName::RotateCcw } else { IconName::Play };
    (mark, app_prompt_label(prompt, at, crate::clock::now()))
}

/// "Usage limit reset · went on at 13:00", in the user's time zone; without
/// the time for older threads, which didn't keep it.
pub(super) fn app_prompt_label(prompt: AppPrompt, at: Option<i64>, now: i64) -> String {
    match at {
        Some(at) => format!("{} · went on at {}", prompt.label(), crate::usage::clock_time(at, now)),
        None => format!("{} · went on", prompt.label()),
    }
}

/// `seconds` the short way: 8s, 1m 20s.
pub(super) fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        _ if seconds.is_multiple_of(60) => format!("{}m", seconds / 60),
        _ => format!("{}m {}s", seconds / 60, seconds % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::{AppPrompt, Item, Origin, app_prompt_label, old_task_status};

    #[test]
    fn app_prompts_read_as_what_happened_and_when() {
        let label = app_prompt_label(AppPrompt::LimitReset, Some(1_796_385_615), 1_796_385_700);
        assert!(label.starts_with("Usage limit reset · went on at "), "{label}");
        assert_eq!(label.len(), "Usage limit reset · went on at 12:00".len());
        assert_eq!(app_prompt_label(AppPrompt::Restarted, None, 0), "Agent Hub restarted · went on");
    }

    #[test]
    fn durations_read_short() {
        assert_eq!(super::duration(8), "8s");
        assert_eq!(super::duration(120), "2m");
        assert_eq!(super::duration(80), "1m 20s");
    }

    #[test]
    fn old_task_statuses_need_a_task_origin_or_a_matching_card() {
        let text = "t31 (Queued messages) was cancelled";
        let message = |origin, cards| Item::User {
            text: text.into(),
            attachments: vec![],
            images: vec![],
            rewind: None,
            origin,
            cards,
            at: None,
        };
        let expected = Some("AH-31 was cancelled".to_owned());
        assert_eq!(old_task_status(&message(Origin::Task, vec![])), expected);
        assert_eq!(old_task_status(&message(Origin::User, vec![])), None);
        assert_eq!(old_task_status(&message(Origin::App, vec![])), None);
        let card =
            ar_agents::delivery::MessageCard {
                title: "t31 · Queued messages".into(), text: text.into(), source: None
            };
        assert_eq!(old_task_status(&message(Origin::App, vec![card])), expected);
        let mut hosted = message(Origin::Task, vec![]);
        if let Item::User { text, .. } = &mut hosted {
            *text = "WW-9624 (Queued messages) is done".into();
        }
        assert_eq!(old_task_status(&hosted), Some("WW-9624 is done".to_owned()));
    }
}
