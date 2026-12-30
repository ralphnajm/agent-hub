//! A subagent's work inside the card of the call that started it: its
//! calls, one line each, and what it answered.

use gpui::{App, IntoElement, ParentElement as _, SharedString, Styled as _, div, prelude::FluentBuilder as _};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_agents::ToolKind;
use ar_agents::transcript::{SubagentRun, Tool, ToolStatus};

/// The subagent `tool` started, if it's one: Claude Code reports any task a call leaves running, such as
/// `Monitor`'s, as it does a subagent, but with no name and no calls.
pub(super) fn run_of(tool: &Tool) -> Option<&SubagentRun> {
    tool.subagent.as_ref().filter(|run| tool.kind == ToolKind::Delegate || run.kind.is_some() || !run.calls.is_empty())
}

/// "3 tools", beside the card's row; nothing before the first call.
pub(super) fn render_count(run: &SubagentRun, cx: &App) -> Option<impl IntoElement + use<>> {
    let count = run.calls.len();
    (count > 0).then(|| {
        div()
            .flex_none()
            .text(Text::Sm, cx)
            .text_color(cx.theme().muted_foreground)
            .child(SharedString::from(if count == 1 { "1 tool".to_owned() } else { format!("{count} tools") }))
    })
}

/// What the subagent is doing, under the row of a closed card while it works.
pub(super) fn render_progress(run: &SubagentRun, cx: &App) -> Option<impl IntoElement + use<>> {
    let progress = run.progress.clone().filter(|_| !run.finished)?;
    Some(
        div()
            .pl(IconSize::Md.px() + gpui::px(8.))
            .truncate()
            .text_color(cx.theme().muted_foreground)
            .child(SharedString::from(progress)),
    )
}

/// The subagent's calls, one line each, and then `answer`, its reply.
pub(super) fn render_run(run: &SubagentRun, answer: Option<gpui::AnyElement>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .gap_1p5()
        .child(
            v_flex()
                .ml(IconSize::Md.px() / 2.)
                .pl_3()
                .gap_1()
                .border_l_1()
                .border_color(theme.border)
                .children(run.calls.iter().map(|call| render_call(call, cx)))
                .when(run.calls.is_empty(), |this| {
                    this.child(div().text_color(theme.muted_foreground).child("No tool calls"))
                }),
        )
        .when_some(run.error.clone(), |this, error| {
            this.child(div().text_color(theme.danger).child(SharedString::from(error)))
        })
        .children(answer)
}

fn render_call(call: &Tool, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let (glyph, color) = match call.status {
        ToolStatus::Failed => (IconName::CircleX, theme.danger),
        ToolStatus::Running | ToolStatus::Asking(_) => (IconName::Loader, theme.muted_foreground),
        ToolStatus::Interrupted | ToolStatus::Denied | ToolStatus::Held(_) => {
            (IconName::CircleSlash, theme.muted_foreground)
        }
        ToolStatus::Done => (IconName::Check, theme.muted_foreground),
    };
    h_flex()
        .gap_2()
        .min_w_0()
        .child(icon(glyph, IconSize::Sm).text_color(color))
        .child(div().flex_none().child(SharedString::from(call.label().to_owned())))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.muted_foreground)
                .child(SharedString::from(call.summary.clone())),
        )
}

#[cfg(test)]
mod tests {
    use ar_agents::ToolCall;

    use super::*;

    #[test]
    fn only_a_subagents_call_shows_as_one() {
        let call = |name: &str, kind, run| {
            let (id, summary, input) = ("c".into(), String::new(), String::new());
            let call = ToolCall { id, name: name.into(), label: name.into(), server: None, kind, summary, input };
            Tool { subagent: Some(run), ..Tool::started(call) }
        };
        let watching = SubagentRun { description: "errors in the log".into(), ..SubagentRun::default() };
        assert_eq!(run_of(&call("Monitor", ToolKind::Other, watching.clone())), None);
        assert_eq!(run_of(&call("Bash", ToolKind::Run, watching.clone())), None);
        // One with no calls yet, and one a tool of another kind started.
        assert!(run_of(&call("Task", ToolKind::Delegate, watching.clone())).is_some());
        let named = SubagentRun { kind: Some("general-purpose".into()), ..watching };
        assert!(run_of(&call("Other", ToolKind::Other, named)).is_some());
    }
}
