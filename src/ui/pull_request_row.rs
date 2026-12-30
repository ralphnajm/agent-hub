//! A review as one row of a list: its state's icon, title and open threads,
//! then its key, where it is and when it last moved, with its ticket, who asked
//! for it and how it ended once it's done. It holds no state
//! of the list showing it, so the Reviews screen and any other list (a
//! search) draw it the same; the caller adds what a click does.

use std::path::Path;

use gpui::{
    App, Div, Hsla, ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, div,
};
use gpui_component::h_flex;

use crate::ui::host_mark::host_mark;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Selectable as _, SidebarRow, muted_ink};
use crate::ui::sizes::{IconSize, SizeExt as _, Type, space};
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
    /// The key it had before it was published to its host, which still finds it.
    pub former_key: Option<String>,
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
            former_key: (review.remote.is_some() && !review.id.is_hosted()).then(|| review.id.to_string()),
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
    pub fn search_fields(&self) -> [&str; 7] {
        [
            self.key.as_str(),
            self.former_key.as_deref().unwrap_or_default(),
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

    /// What the second line says: its key and where it is; of a done one, also whose it was and how it
    /// ended, which its list doesn't.
    fn meta(&self) -> String {
        let done = self.requester.is_some();
        [
            Some(self.key.clone()),
            self.repo.clone(),
            self.ticket_key.clone().filter(|_| done),
            self.requester.clone(),
            (!self.waits).then(|| self.state_label.clone()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// The row, for the caller to add its click to, led by its state's icon, `mark`. `selected` marks
    /// the pull request open, `cursor` the one the keys are on; neither changes its size.
    pub fn render(
        &self,
        mark: Option<(IconName, Hsla)>,
        selected: bool,
        cursor: bool,
        now: i64,
        cx: &App,
    ) -> Stateful<Div> {
        let mut row = SidebarRow::new(SharedString::from(format!("review-row-{}", self.id.0)), self.title.clone())
            .selected(selected)
            .detail(self.meta())
            .time(ar_store::threads::relative_time(now, self.activity));
        if let Some((glyph, color)) = mark {
            row = row.leading(icon(glyph, IconSize::Md).text_color(color));
        }
        if let Some(host) = self.host {
            row = row.detail_mark(div().flex_none().child(host_mark(host, cx)));
        }
        if self.open_threads > 0 {
            row = row.trailing(
                h_flex()
                    .flex_none()
                    .gap(space::XS)
                    .typeset(Type::Count, cx)
                    .text_color(muted_ink(selected, cx))
                    .child(icon(IconName::Chat, IconSize::Sm))
                    .child(SharedString::from(self.open_threads.to_string())),
            );
        }
        row.build(cx).aria_label(SharedString::from(format!("{} {}", self.key, self.title))).keys_here(cursor, cx)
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
            former_key: None,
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
    fn second_line_leads_with_key_and_repo() {
        let mut full = row(Some("wg"), Some("AH-291"), None);
        assert_eq!(full.meta(), "PR-21 · wg");
        full.requester = Some("Do you have linear access?".into());
        (full.waits, full.state_label) = (false, PullRequestState::Merged.label());
        assert_eq!(full.meta(), "PR-21 · wg · AH-291 · Do you have linear access? · Merged");
        assert_eq!(row(None, None, None).meta(), "PR-21");
    }

    #[test]
    fn one_published_is_found_by_the_key_it_had_too_and_shows_its_new_one() {
        let row = PullRequestRow {
            key: "demo#18".into(),
            former_key: Some("PR-21".into()),
            host: Some(Host::Github),
            ..row(Some("demo"), None, None)
        };
        assert!(row.matches("pr-21") && row.matches("demo#18"));
        assert_eq!(row.meta(), "demo#18 · demo");
    }
}
