//! A review as one row of a list: its key, title, where it is, its open
//! threads and when it last moved, with its state and who asked for it where
//! the list's heading leaves them open. It holds no state
//! of the list showing it, so the Reviews screen and any other list (a
//! search) draw it the same; the caller adds what a click does.

use std::path::Path;

use gpui::{
    App, FontWeight, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::ui::host_mark::host_mark;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_tasks::model::PullRequestState;
use ar_tasks::{Host, PullRequest, PullRequestId, Tasks, review_activity};

/// Which section of the Reviews screen a review belongs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    WaitingOnYou,
    WaitingOnOthers,
}

/// What a row shows of a review.
#[derive(Debug, Clone)]
pub struct PullRequestRow {
    pub id: PullRequestId,
    /// What shows as its key: `CR-9`, or its key on its host (`agent-review#123`).
    pub key: String,
    pub title: String,
    /// Where the pull request lives, for one that isn't local; none for a local review.
    pub host: Option<Host>,
    /// The repo's folder name.
    pub repo: Option<String>,
    /// What shows of its ticket: its key on its host if it's hosted, else `AH-N`.
    pub ticket_key: Option<String>,
    /// Who asked for it, for a done one: the thread's title, or the actor.
    pub requester: Option<String>,
    pub state_label: String,
    /// Whether it only waits, on whom its heading says: its state would say it again.
    pub waits: bool,
    pub open_threads: usize,
    /// When it last moved, in Unix seconds.
    pub activity: i64,
}

impl PullRequestRow {
    pub fn new(review: &PullRequest, tasks: &Tasks, requester: Option<String>) -> Self {
        Self {
            id: review.id,
            key: review.key(),
            title: review.title.clone(),
            host: review.host().remote(),
            repo: review.repo.as_deref().map(folder_name),
            ticket_key: review.ticket().map(|ticket| tasks.key_of(ticket)),
            requester,
            state_label: review.state_label(),
            waits: matches!(review.state(), PullRequestState::Open | PullRequestState::WaitingOnReviewer),
            open_threads: review.request.open_threads().count(),
            activity: review_activity(review),
        }
    }

    /// What a search of pull requests looks at.
    pub fn search_fields(&self) -> [&str; 6] {
        [
            self.key.as_str(),
            self.title.as_str(),
            self.repo.as_deref().unwrap_or_default(),
            self.host.map_or("", Host::label),
            self.ticket_key.as_deref().unwrap_or_default(),
            self.requester.as_deref().unwrap_or_default(),
        ]
    }

    /// Whether every word of `query` (lowercase) is in what the row shows.
    pub fn matches(&self, query: &str) -> bool {
        crate::ui::sidebar::matches_query(query, &self.search_fields())
    }

    /// What the second line says: its key, when it last moved, then where, whose and how it stands.
    fn meta(&self, time: String) -> String {
        [
            Some(self.key.clone()),
            Some(time),
            self.repo.clone(),
            self.ticket_key.clone(),
            self.requester.clone(),
            (!self.waits).then(|| self.state_label.clone()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// The row, for the caller to add its click to. `selected` marks the review open, `cursor` the
    /// one the keys are on; neither changes its size.
    pub fn render(&self, selected: bool, cursor: bool, now: i64, cx: &App) -> Stateful<gpui::Div> {
        let theme = cx.theme();
        let time = ar_store::threads::relative_time(now, self.activity);
        let threads = (self.open_threads > 0).then(|| {
            h_flex()
                .flex_none()
                .gap_1()
                .child(icon(IconName::Chat, IconSize::Sm))
                .child(SharedString::from(self.open_threads.to_string()))
        });
        v_flex()
            .id(SharedString::from(format!("review-row-{}", self.id.0)))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(format!("{} {}", self.key, self.title)))
            .mx_1()
            .px_2()
            .py_1p5()
            .min_w_0()
            .rounded_md()
            .border_1()
            .border_color(if cursor { theme.ring } else { gpui::transparent_black() })
            .tab_index(0)
            .cursor_pointer()
            .when(selected, |row| row.bg(theme.sidebar_accent).text_color(theme.sidebar_accent_foreground))
            .hover(|style| style.bg(theme.sidebar_accent))
            .focus_visible(|style| style.border_color(theme.ring))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .when(selected, |title| title.font_weight(FontWeight::SEMIBOLD))
                    .child(SharedString::from(self.title.clone())),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .children(self.host.map(|host| div().flex_none().child(host_mark(host, cx))))
                    .child(div().flex_1().min_w_0().truncate().child(SharedString::from(self.meta(time))))
                    .children(threads),
            )
    }
}

fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(repo: Option<&str>, ticket: Option<&str>, requester: Option<&str>) -> PullRequestRow {
        PullRequestRow {
            id: PullRequestId(21),
            key: "PR-21".into(),
            title: "Review list rows".into(),
            host: None,
            repo: repo.map(Into::into),
            ticket_key: ticket.map(Into::into),
            requester: requester.map(Into::into),
            state_label: PullRequestState::WaitingOnReviewer.label(),
            waits: true,
            open_threads: 0,
            activity: 0,
        }
    }

    #[test]
    fn second_line_leads_with_key_and_time() {
        let mut full = row(Some("wg"), Some("AH-291"), None);
        assert_eq!(full.meta("now".into()), "PR-21 · now · wg · AH-291");
        full.requester = Some("Do you have linear access?".into());
        (full.waits, full.state_label) = (false, PullRequestState::Merged.label());
        assert_eq!(full.meta("now".into()), "PR-21 · now · wg · AH-291 · Do you have linear access? · Merged");
        assert_eq!(row(None, None, None).meta("2h ago".into()), "PR-21 · 2h ago");
    }
}
