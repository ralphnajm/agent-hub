//! The Checks tab: each check with how it went, how long it took and its log, opened by its row. One on GitHub opens
//! there. What they mean for the merge is the bar's to say.

use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use super::WorkPanel;
use crate::ui::assets::host_icon;
use crate::ui::empty::empty_state;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Selectable as _, Tab};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Text, Type, space};
use ar_tasks::Host;
use ar_tasks::pull_request_checks::{CheckRun, CheckSource, CheckState, ChecksAction};
use ar_tasks::work::Act;

/// The most lines of a log a row shows.
const LOG_LINES: usize = 60;
/// How often the log of a check that runs is read again.
const LOG_EVERY: Duration = Duration::from_secs(1);

impl WorkPanel {
    /// The checks of the commit the pull request shows, the repo's own before GitHub's.
    fn runs(&self, cx: &App) -> Vec<CheckRun> {
        let Some(review) = self.review(cx) else { return Vec::new() };
        let head = review.request.snapshot.as_ref().map(|snapshot| snapshot.head.as_str());
        let book = self.reviews.read(cx).checks(cx);
        head.map_or_default(|head| book.runs_of(review.id, head).into_iter().cloned().collect())
    }

    /// What's wrong with the repo's checks file.
    fn check_errors(&self, cx: &App) -> Vec<String> {
        let checks = self.id.and_then(|id| self.reviews.read(cx).checks(cx).of(id));
        checks.map_or_default(|checks| checks.errors.clone())
    }

    /// The tab, whose name, icon and color say how they went together.
    pub fn checks_tab(&self, cx: &App) -> Tab {
        let (name, glyph, color) = self.checks_mark(cx);
        Tab::icon("work-tab-checks", name, glyph).colored(color)
    }

    fn checks_mark(&self, cx: &App) -> (&'static str, IconName, Option<Hsla>) {
        let (runs, theme) = (self.runs(cx), cx.theme());
        let failed = |run: &CheckRun| !run.state.is_clear() && !run.state.is_live();
        if runs.iter().any(failed) || !self.check_errors(cx).is_empty() {
            ("Checks failed", IconName::CircleX, Some(theme.danger))
        } else if runs.iter().any(|run| run.state.is_live()) {
            ("Checks running", IconName::CircleHalf, Some(theme.warning))
        } else if runs.is_empty() {
            ("Checks", IconName::ListChecks, None)
        } else {
            ("Checks passed", IconName::CircleCheck, Some(theme.success))
        }
    }

    pub fn render_run_again(&self, cx: &mut Context<Self>) -> Option<Button> {
        let offer = self.work(cx)?.more.into_iter().find(|offer| offer.act == Act::RunChecks)?;
        let tip = offer.off.clone().unwrap_or_else(|| "Run again".to_owned());
        Some(
            Button::new("checks-rerun-all")
                .icon(icon(IconName::RotateCw, IconSize::Md))
                .ghost()
                .size_7()
                .accessibility_label("Run again")
                .tooltip(tip)
                .disabled(offer.off.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.run(Act::RunChecks, window, cx))),
        )
    }

    pub fn render_checks(&self, cx: &mut Context<Self>) -> AnyElement {
        let (runs, errors) = (self.runs(cx), self.check_errors(cx));
        if runs.is_empty() && errors.is_empty() {
            let empty = empty_state(IconName::ListChecks, "No checks", "", None, cx);
            let empty = div().id("work-no-checks").role(gpui::Role::Status).aria_label("No checks").child(empty);
            return empty.h(super::EMPTY).into_any_element();
        }
        let danger = cx.theme().danger;
        let errors = errors.into_iter().map(|error| {
            h_flex()
                .px(space::L)
                .py(space::S)
                .gap(space::S)
                .items_start()
                .typeset(Type::Body, cx)
                .child(icon(IconName::CircleX, IconSize::Md).flex_none().text_color(danger))
                .child(div().flex_1().min_w_0().child(SharedString::from(error)))
        });
        let can_run = self.work(cx).is_some_and(|work| work.more.iter().any(|offer| offer.act == Act::RunChecks));
        v_flex()
            .id("work-checks")
            .role(gpui::Role::List)
            .aria_label("Checks")
            .pb(space::S)
            .children(errors)
            .children(
                runs.iter().enumerate().map(|(n, run)| self.render_check(n, run, can_run, cx)).collect::<Vec<_>>(),
            )
            .into_any_element()
    }

    fn render_check(&self, n: usize, run: &CheckRun, can_run: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (glyph, color) = match run.state {
            CheckState::Queued => (IconName::Clock, theme.muted_foreground),
            CheckState::Running => (IconName::CircleHalf, theme.warning),
            CheckState::Passed => (IconName::CircleCheck, theme.success),
            CheckState::Failed | CheckState::TimedOut => (IconName::CircleX, theme.danger),
            CheckState::Skipped => (IconName::CircleMinus, theme.muted_foreground),
            CheckState::Cancelled => (IconName::CircleSlash, theme.muted_foreground),
        };
        let hosted = run.source == CheckSource::Github;
        let took = run.started.zip(run.ended).map(|(start, end)| SharedString::from(duration(end - start)));
        let tip = {
            let optional = if run.required { "" } else { ", optional" };
            let why = run.reason.as_ref().map_or_default(|reason| format!(": {reason}"));
            SharedString::from(format!("{}{optional}{why}", run.state.label()))
        };
        let label = SharedString::from(format!("{}, {}", run.name, run.state.label().to_lowercase()));
        let open = !hosted && self.open.contains(&run.name);
        let (id, name, url) = (run.review, run.name.clone(), run.url.clone().filter(|_| hosted));
        let again = (open && can_run && !run.state.is_live()).then(|| {
            Button::new(SharedString::from(format!("check-rerun-{n}")))
                .icon(icon(IconName::RotateCw, IconSize::Sm))
                .ghost()
                .small()
                .tooltip("Run again")
                .accessibility_label(format!("Run {} again", run.name))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let again = ChecksAction::Rerun { review: id, name: Some(name.clone()) };
                    crate::data::apply(ar_data::Actor::Operator, again, cx);
                })
        });
        let end = match (hosted, open) {
            (true, _) => url.is_some().then_some(IconName::ExternalLink),
            (false, true) => Some(IconName::ChevronDown),
            (false, false) => Some(IconName::ChevronRight),
        };
        let name = run.name.clone();
        let row =
            h_flex()
                .id(SharedString::from(format!("check-row-{n}")))
                .role(gpui::Role::Button)
                .aria_label(label)
                .tab_index(0)
                .mx(space::S)
                .h(RowHeight::Fact.px(cx))
                .px(space::S)
                .gap(space::S)
                .rounded(theme.radius)
                .typeset(Type::Body, cx)
                .cursor_pointer()
                .selectable(false, cx)
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| {
                    // One on GitHub has no log here: its row opens its run.
                    if hosted {
                        if let Some(url) = &url {
                            cx.open_url(url);
                        }
                        return;
                    }
                    if !this.open.remove(&name) {
                        this.open.insert(name.clone());
                        this.read_logs(cx);
                    }
                    cx.notify();
                }))
                .child(icon(glyph, IconSize::Md).flex_none().text_color(color))
                .when(hosted, |row| {
                    let mark = host_icon(Host::Github).size(IconSize::Md.px()).flex_none();
                    row.child(mark.text_color(theme.muted_foreground))
                })
                .child(div().min_w_0().truncate().child(SharedString::from(run.name.clone())))
                .children(took.map(|took| {
                    div().flex_none().typeset(Type::Meta, cx).text_color(theme.muted_foreground).child(took)
                }))
                .child(div().flex_1())
                .children(again)
                .children(end.map(|end| icon(end, IconSize::Sm).flex_none().text_color(theme.muted_foreground)));
        v_flex()
            .id(SharedString::from(format!("check-{n}")))
            .child(row)
            .children(open.then(|| self.render_log(run, cx)))
            .into_any_element()
    }

    /// The end of a check's log, as the process wrote it.
    fn render_log(&self, run: &CheckRun, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let text = self.logs.get(&run.name).cloned().unwrap_or_default();
        let text = if text.is_empty() { SharedString::from(format!("$ {}", run.command)) } else { text };
        div()
            .id("check-log")
            .role(gpui::Role::Log)
            .aria_label("Check log")
            .max_h(px(320.))
            .overflow_y_scroll()
            .px(space::L)
            .py(space::M)
            .border_y_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .font_family(theme.mono_font_family.clone())
            .text(Text::Xs, cx)
            .child(text)
            .into_any_element()
    }

    /// Reads the logs that are open, off the UI thread, and again while one of their checks runs.
    pub(super) fn read_logs(&mut self, cx: &mut Context<Self>) {
        if self.open.is_empty() {
            return;
        }
        self.reading = cx.spawn(async move |this, cx| {
            loop {
                let Ok((logs, live)) = this.read_with(cx, |this, cx| {
                    let open: Vec<CheckRun> =
                        this.runs(cx).into_iter().filter(|run| this.open.contains(&run.name)).collect();
                    let live = open.iter().any(|run| run.state.is_live());
                    let logs: Vec<_> = open.into_iter().filter_map(|run| Some((run.name, run.log?))).collect();
                    (logs, live)
                }) else {
                    return;
                };
                let read = cx.background_spawn(async move {
                    let tail = |log: &str| ar_pty::log::tail(&ar_store::processes::log_file(log), LOG_LINES).ok();
                    let said = |(name, log): (String, String)| Some((name, tail(&log)?.lines.join("\n").into()));
                    logs.into_iter().filter_map(said).collect()
                });
                let read = read.await;
                let shown = this.update(cx, |this, cx| {
                    if this.logs != read {
                        this.logs = read;
                        cx.notify();
                    }
                });
                if shown.is_err() || !live {
                    return;
                }
                cx.background_executor().timer(LOG_EVERY).await;
            }
        });
    }
}

/// `12s`, `1m 4s`.
fn duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds < 60 { format!("{seconds}s") } else { format!("{}m {}s", seconds / 60, seconds % 60) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations_read_as_seconds_then_minutes() {
        assert_eq!(super::duration(7), "7s");
        assert_eq!(super::duration(64), "1m 4s");
        assert_eq!(super::duration(-3), "0s");
    }
}
