//! The Checks section of a review's Overview, as a pull request's: each
//! check of the repo's checks file with its state, how long it took and
//! its log (opened by clicking its row), and what the merge gate waits on
//! (`ar_tasks::pull_request_checks`). It reads local data only.

use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use super::{PullRequestScreen, ScreenTab};
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_tasks::PullRequest;
use ar_tasks::PullRequestHost;
use ar_tasks::pull_request::PullRequestChecks;
use ar_tasks::pull_request_checks::{self, CheckRun, CheckState, ChecksAction, Gate};

/// The most lines of a log a row shows.
const LOG_LINES: usize = 60;

impl PullRequestScreen {
    /// What stops review `self.id` at the merge gate now (approving or merging it); nothing when nothing does.
    pub(super) fn gate_reasons(&self, to: Gate, cx: &App) -> Vec<String> {
        let Some(review) = self.reviews.read(cx).get(self.id) else { return Vec::new() };
        let Some(snapshot) = review.request.snapshot.as_ref() else { return Vec::new() };
        let book = self.checks.read(cx).get();
        let runs = book.runs_of(self.id, &snapshot.head);
        pull_request_checks::gate(review, book.of(self.id), &runs, to, Some(crate::clock::now()))
    }

    /// What GitHub's required checks still wait on before a pull request merges.
    pub(super) fn hosted_reasons(&self, cx: &App) -> Vec<String> {
        let Some(review) = self.reviews.read(cx).get(self.id) else { return Vec::new() };
        let Some(snapshot) = review.request.snapshot.as_ref() else { return Vec::new() };
        let book = self.checks.read(cx).get();
        pull_request_checks::hosted_gate(review, &book.runs_of(self.id, &snapshot.head))
    }

    /// The header button points to the host's checks, or jumps to the local Checks section.
    pub(super) fn render_checks_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let review = self.reviews.read(cx).get(self.id)?;
        let (checks, url) = match review.host() {
            PullRequestHost::Local => (self.local_check_status(review, cx), None),
            PullRequestHost::Github => (
                review.request.hosted.as_ref().map_or(PullRequestChecks::None, |pr| pr.checks),
                review.remote.as_ref().and_then(|remote| remote.url.as_ref()).map(|url| format!("{url}/checks")),
            ),
        };
        let theme = cx.theme();
        let (glyph, color, label) = match checks {
            PullRequestChecks::Passing => (IconName::CircleCheck, theme.success, "Checks passing"),
            PullRequestChecks::Failing => (IconName::CircleX, theme.danger, "Checks failing"),
            PullRequestChecks::Running => (IconName::CircleHalf, theme.warning, "Checks running"),
            PullRequestChecks::None => (IconName::CircleDashed, theme.muted_foreground, "No checks"),
        };
        Some(
            Button::new("review-checks-link")
                .icon(icon(glyph, IconSize::Sm).text_color(color))
                .ghost()
                .small()
                .accessibility_label(label)
                .tooltip(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(url) = &url {
                        cx.open_url(url);
                    } else {
                        this.tab = ScreenTab::Overview;
                        this.find = None;
                        this.show_empty_checks = true;
                        this.keep_place.jump_to("checks");
                        this.focus.focus(window, cx);
                        cx.notify();
                    }
                })),
        )
    }

    fn local_check_status(&self, review: &PullRequest, cx: &App) -> PullRequestChecks {
        let book = self.checks.read(cx).get();
        let Some(checks) = book.of(self.id).filter(|checks| checks.gated()) else { return PullRequestChecks::None };
        let Some(head) = review.request.snapshot.as_ref().map(|snapshot| &snapshot.head) else {
            return PullRequestChecks::None;
        };
        if !checks.errors.is_empty() {
            return PullRequestChecks::Failing;
        }
        if checks.head != *head || review.request.unpinned() {
            return PullRequestChecks::Running;
        }
        let runs = book.runs_of(self.id, head);
        if runs.iter().any(|run| !run.state.is_clear() && !run.state.is_live()) {
            PullRequestChecks::Failing
        } else if runs.iter().any(|run| run.state.is_live()) {
            PullRequestChecks::Running
        } else if runs.is_empty() {
            PullRequestChecks::None
        } else {
            PullRequestChecks::Passing
        }
    }

    /// The section, when checks are set up or someone opens it from the header.
    pub(super) fn render_checks(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let reviews = self.reviews.read(cx);
        let review = reviews.get(self.id)?;
        let head = review.request.snapshot.as_ref().map_or("", |snapshot| snapshot.head.as_str());
        let open = self.open(cx);
        let book = self.checks.read(cx).get();
        let checks = book.of(self.id).filter(|checks| checks.gated());
        let runs: Vec<CheckRun> = book.runs_of(self.id, head).into_iter().cloned().collect();
        // A pull request with no checks on GitHub has no section, unless the repo's own are there.
        let hosted = review.host() == PullRequestHost::Github
            && runs.iter().any(|run| run.source == pull_request_checks::CheckSource::Github);
        if checks.is_none() && !hosted {
            return self.show_empty_checks.then(|| Self::empty_checks(cx));
        }
        let theme = cx.theme().clone();
        let mut reasons = self.gate_reasons(Gate::Merge, cx);
        reasons.extend(self.hosted_reasons(cx));
        let current = checks.is_none_or(|checks| checks.head == head);
        let required: Vec<&CheckRun> = runs.iter().filter(|run| run.required).collect();
        let passed = required.iter().filter(|run| run.state.is_clear()).count();
        let summary = if checks.is_some_and(|checks| !checks.errors.is_empty()) {
            "The checks file is invalid".to_owned()
        } else if !current {
            format!("Reading the checks for {}…", head.get(..8).unwrap_or(head))
        } else if runs.iter().any(|run| run.state.is_live()) {
            format!("Running · {passed} of {} required passed", required.len())
        } else if required.is_empty() {
            "No required checks".to_owned()
        } else {
            format!("{passed} of {} required checks passed", required.len())
        };
        let busy = runs.iter().any(|run| run.state.is_live());
        let id = self.id;
        let local = runs.iter().any(|run| run.source == pull_request_checks::CheckSource::Local);
        let rerun_all = (open && current && local).then(|| {
            Button::new("checks-rerun-all")
                .icon(icon(IconName::RotateCw, IconSize::Sm))
                .label("Run again")
                .ghost()
                .small()
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    crate::data::apply(ar_data::Actor::Operator, ChecksAction::Rerun { review: id, name: None }, cx);
                })
        });
        let mut card = v_flex().id("review-checks").role(gpui::Role::Group).aria_label("Checks").gap_2().child(
            h_flex()
                .gap_2()
                .items_center()
                .child(icon(IconName::ListChecks, IconSize::Sm).text_color(theme.muted_foreground))
                .child(
                    div()
                        .flex_1()
                        .text(Text::Xs, cx)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(format!("Checks · {summary}"))),
                )
                .children(rerun_all),
        );
        for error in checks.iter().flat_map(|checks| &checks.errors) {
            card = card.child(
                h_flex()
                    .gap_1p5()
                    .text_color(theme.danger)
                    .child(icon(IconName::CircleX, IconSize::Sm))
                    .child(SharedString::from(error.clone())),
            );
        }
        let mut rows = v_flex().rounded(theme.radius).border_1().border_color(theme.border).overflow_hidden();
        for (n, run) in runs.iter().enumerate() {
            rows = rows.child(self.render_check_row(n, run, open && current, cx));
        }
        if !runs.is_empty() {
            card = card.child(rows);
        }
        let gate = if reasons.is_empty() {
            (IconName::CircleCheck, theme.success, "Ready to merge".to_owned())
        } else {
            (IconName::TriangleAlert, theme.warning, format!("Can't merge yet: {}", reasons.join("; ")))
        };
        let (gate_icon, gate_color, gate_text) = gate;
        card = card.child(
            h_flex()
                .id("review-gate")
                .role(gpui::Role::Status)
                .aria_label(SharedString::from(gate_text.clone()))
                .gap_1p5()
                .items_start()
                .text_color(gate_color)
                .child(icon(gate_icon, IconSize::Sm).flex_none())
                .child(div().flex_1().min_w_0().child(SharedString::from(gate_text))),
        );
        Some(card.into_any_element())
    }

    fn empty_checks(cx: &App) -> AnyElement {
        h_flex()
            .id("review-checks")
            .role(gpui::Role::Group)
            .aria_label("Checks")
            .gap_2()
            .text(Text::Xs, cx)
            .text_color(cx.theme().muted_foreground)
            .child(icon(IconName::ListChecks, IconSize::Sm))
            .child("Checks · No checks")
            .into_any_element()
    }

    fn render_check_row(&self, n: usize, run: &CheckRun, can_run: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (state_icon, color) = match run.state {
            CheckState::Queued => (IconName::Clock, theme.muted_foreground),
            CheckState::Running => (IconName::Loader, theme.warning),
            CheckState::Passed => (IconName::CircleCheck, theme.success),
            CheckState::Failed | CheckState::TimedOut => (IconName::CircleX, theme.danger),
            CheckState::Skipped => (IconName::CircleMinus, theme.muted_foreground),
            CheckState::Cancelled => (IconName::CircleSlash, theme.muted_foreground),
        };
        let key = run.name.clone();
        let opened = self.checks_open.contains(&key);
        let detail = match (&run.reason, run.started.zip(run.ended)) {
            (Some(reason), _) => reason.clone(),
            (None, Some((start, end))) => duration(end - start),
            _ => String::new(),
        };
        let label = format!("{}, {}", run.name, run.state.label().to_lowercase());
        let (id, name) = (self.id, run.name.clone());
        let again =
            (can_run && !run.state.is_live() && run.source == pull_request_checks::CheckSource::Local).then(|| {
                Button::new(SharedString::from(format!("check-rerun-{n}")))
                    .icon(icon(IconName::RotateCw, IconSize::Sm))
                    .ghost()
                    .small()
                    .tooltip("Run again")
                    .accessibility_label(format!("Run {} again", run.name))
                    .on_click(move |_, _, cx| {
                        let again = ChecksAction::Rerun { review: id, name: Some(name.clone()) };
                        crate::data::apply(ar_data::Actor::Operator, again, cx);
                    })
            });
        let hosted_url = run.url.clone().filter(|_| run.source == pull_request_checks::CheckSource::Github);
        let log = (opened && hosted_url.is_none()).then(|| Self::render_check_log(run, cx));
        let toggle = key.clone();
        v_flex()
            .id(SharedString::from(format!("check-{n}")))
            .when(n > 0, |this| this.border_t_1().border_color(theme.border))
            .child(
                h_flex()
                    .id(SharedString::from(format!("check-row-{n}")))
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(label))
                    .gap_2()
                    .px_3()
                    .py_2()
                    .items_center()
                    .cursor_pointer()
                    .hover(|this| this.bg(theme.muted))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // A check on GitHub has no log here: its row opens its run.
                        if let Some(url) = &hosted_url {
                            cx.open_url(url);
                            return;
                        }
                        if !this.checks_open.remove(&toggle) {
                            this.checks_open.insert(toggle.clone());
                        }
                        cx.notify();
                    }))
                    .child(icon(state_icon, IconSize::Md).text_color(color).flex_none())
                    .child(div().font_weight(FontWeight::MEDIUM).child(SharedString::from(run.name.clone())))
                    .child(
                        div()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(run.source.label())),
                    )
                    .when(!run.required, |this| {
                        this.child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).child("optional"))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(detail)),
                    )
                    .children(again),
            )
            .children(log)
            .into_any_element()
    }

    /// The end of a check's log, as the process wrote it.
    fn render_check_log(run: &CheckRun, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let lines = run
            .log
            .as_deref()
            .and_then(|log| ar_pty::log::tail(&ar_store::processes::log_file(log), LOG_LINES).ok())
            .map_or_default(|read| read.lines);
        let text = if lines.is_empty() {
            if run.command.is_empty() { "No output.".to_owned() } else { format!("$ {}\n(no output yet)", run.command) }
        } else {
            lines.join("\n")
        };
        div()
            .id("check-log")
            .role(gpui::Role::Log)
            .aria_label("Check log")
            .max_h(px(320.))
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .bg(theme.muted)
            .font_family(theme.mono_font_family.clone())
            .text(Text::Xs, cx)
            .child(SharedString::from(text))
            .into_any_element()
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
