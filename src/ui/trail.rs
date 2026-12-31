//! Each section's path: its own page, and the pages opened over it one from another, as the
//! breadcrumbs show them. Plain data and its rules; `pages.rs` shows the pages.
//!
//! A path belongs to the page under it: with another there (another chat, another project), it's
//! empty. Nothing is in a path twice: opening what's in it goes back to it.

use std::collections::BTreeMap;

use ar_store::ui_state::{ChatRef, PageStep, SectionPage, SidebarSection, Trail};
use ar_tasks::documents::DocId;
use ar_tasks::{BotPostId, PullRequestId, TaskId, ThreadRef};

/// The path of every section that has one.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Trails(BTreeMap<SidebarSection, Trail>);

impl Trails {
    pub fn new(saved: BTreeMap<SidebarSection, Trail>) -> Self {
        Self(saved)
    }

    /// To keep over a restart.
    pub fn saved(&self) -> BTreeMap<SidebarSection, Trail> {
        self.0.clone()
    }

    /// The pages open over `section`'s own, which is `page` now.
    pub fn steps(&self, section: SidebarSection, page: &SectionPage) -> &[PageStep] {
        self.0.get(&section).filter(|trail| trail.page == *page).map_or(&[], |trail| &trail.steps)
    }

    /// Every page open in some path.
    pub fn all(&self) -> impl Iterator<Item = &PageStep> {
        self.0.values().flat_map(|trail| &trail.steps)
    }

    /// Opens `step` from what `section` shows, over its own `page`: at the end of the path, or back
    /// at it if it's in there. The next file of a chat takes the place of the one shown.
    pub fn open(&mut self, section: SidebarSection, page: &SectionPage, step: PageStep) {
        let trail = self.0.entry(section).or_default();
        if trail.page != *page {
            *trail = Trail { page: page.clone(), steps: Vec::new() };
        }
        let steps = &mut trail.steps;
        if is(page, &step) {
            steps.clear();
        } else if let Some(at) = steps.iter().position(|open| *open == step) {
            steps.truncate(at + 1);
        } else {
            if let (Some(PageStep::File { chat: shown, .. }), PageStep::File { chat, .. }) = (steps.last(), &step)
                && shown == chat
            {
                steps.pop();
            }
            steps.push(step);
        }
        self.0.retain(|_, trail| !trail.steps.is_empty());
    }

    /// Keeps the first `steps` pages of `section`'s path: none is its own page.
    pub fn back_to(&mut self, section: SidebarSection, steps: usize) {
        if let Some(trail) = self.0.get_mut(&section) {
            trail.steps.truncate(steps);
        }
        self.0.retain(|_, trail| !trail.steps.is_empty());
    }

    /// Takes out what `there` says is gone, by the page its path is over; whether anything was.
    pub fn retain(&mut self, mut there: impl FnMut(SidebarSection, &SectionPage, &PageStep) -> bool) -> bool {
        let count = |trails: &Self| trails.all().count();
        let before = count(self);
        for (section, trail) in &mut self.0 {
            let page = &trail.page;
            trail.steps.retain(|step| there(*section, page, step));
        }
        self.0.retain(|_, trail| !trail.steps.is_empty());
        count(self) != before
    }
}

/// Whether the section's `page` is what `step` opens.
fn is(page: &SectionPage, step: &PageStep) -> bool {
    match (page, step) {
        (SectionPage::PullRequest { id }, PageStep::PullRequest { id: other }) => id == other,
        (SectionPage::Document { key }, PageStep::Document { key: other }) => key == other,
        _ => false,
    }
}

pub(crate) fn ticket(id: TaskId) -> PageStep {
    PageStep::Ticket { id: id.0 }
}

pub(crate) fn pull_request(id: PullRequestId) -> PageStep {
    PageStep::PullRequest { id: id.0 }
}

pub(crate) fn post(id: BotPostId) -> PageStep {
    PageStep::Post { id: id.0 }
}

pub(crate) fn document(key: DocId) -> PageStep {
    PageStep::Document { key: key.key() }
}

pub(crate) fn chat_ref(thread: &ThreadRef) -> ChatRef {
    ChatRef { repo: thread.repo.clone(), id: thread.id.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHATS: SidebarSection = SidebarSection::Conversations;

    fn hubie() -> SectionPage {
        SectionPage::Bot { id: "hubie".into() }
    }

    fn ah(id: u64) -> PageStep {
        PageStep::Ticket { id }
    }

    fn pr(id: u64) -> PageStep {
        PageStep::PullRequest { id }
    }

    fn file(path: &str) -> PageStep {
        PageStep::File { chat: ChatRef { repo: "/work/app".into(), id: "t1".into() }, path: path.into() }
    }

    fn trails(steps: &[PageStep]) -> Trails {
        let mut trails = Trails::default();
        for step in steps {
            trails.open(CHATS, &hubie(), step.clone());
        }
        trails
    }

    #[test]
    fn pages_open_one_from_another_and_go_back() {
        let mut path = trails(&[ah(467), pr(12), ah(3)]);
        assert_eq!(path.steps(CHATS, &hubie()), [ah(467), pr(12), ah(3)]);
        // Escape, then a crumb, then the bot's.
        path.back_to(CHATS, 2);
        assert_eq!(path.steps(CHATS, &hubie()), [ah(467), pr(12)]);
        path.back_to(CHATS, 1);
        assert_eq!(path.steps(CHATS, &hubie()), [ah(467)]);
        path.back_to(CHATS, 0);
        assert_eq!(path, Trails::default());
        path.back_to(CHATS, 0);
    }

    #[test]
    fn opening_whats_in_the_path_goes_back_to_it() {
        let mut path = trails(&[ah(467), pr(12), ah(3)]);
        path.open(CHATS, &hubie(), ah(467));
        assert_eq!(path.steps(CHATS, &hubie()), [ah(467)]);
        path.open(CHATS, &hubie(), ah(467));
        assert_eq!(path.steps(CHATS, &hubie()), [ah(467)]);
        // The section's own page counts too.
        let picked = SectionPage::PullRequest { id: 12 };
        path.open(SidebarSection::Reviews, &picked, ah(467));
        path.open(SidebarSection::Reviews, &picked, pr(12));
        assert_eq!(path.steps(SidebarSection::Reviews, &picked), []);
        let guide = SectionPage::Document { key: "DOC-3".into() };
        path.open(SidebarSection::Documents, &guide, ah(1));
        path.open(SidebarSection::Documents, &guide, PageStep::Document { key: "DOC-3".into() });
        assert_eq!(path.steps(SidebarSection::Documents, &guide), []);
    }

    #[test]
    fn a_chats_next_file_takes_the_place_of_the_one_shown() {
        let mut path = trails(&[file("a.rs"), file("b.rs")]);
        assert_eq!(path.steps(CHATS, &hubie()), [file("b.rs")]);
        let other = PageStep::File { chat: ChatRef { repo: "/work/app".into(), id: "t2".into() }, path: "b.rs".into() };
        path.open(CHATS, &hubie(), other.clone());
        assert_eq!(path.steps(CHATS, &hubie()), [file("b.rs"), other]);
    }

    #[test]
    fn whats_gone_leaves_the_path_wherever_it_was() {
        let mut path = trails(&[ah(1), pr(2), ah(3)]);
        assert!(path.retain(|_, _, step| *step != pr(2)));
        assert_eq!(path.steps(CHATS, &hubie()), [ah(1), ah(3)]);
        assert!(path.retain(|_, _, step| *step != ah(3)));
        assert_eq!(path.steps(CHATS, &hubie()), [ah(1)]);
        assert!(!path.retain(|_, _, _| true));
        assert!(path.retain(|_, _, _| false));
        assert_eq!(path, Trails::default());
    }

    #[test]
    fn a_path_belongs_to_the_page_under_it() {
        let mut path = trails(&[ah(1)]);
        let ada = SectionPage::Bot { id: "ada".into() };
        assert_eq!(path.steps(CHATS, &ada), []);
        path.open(CHATS, &ada, pr(2));
        assert_eq!(path.steps(CHATS, &ada), [pr(2)]);
        assert_eq!(path.steps(CHATS, &hubie()), []);
        // Another section's is its own.
        path.open(SidebarSection::Tasks, &SectionPage::Tickets, ah(1));
        path.back_to(CHATS, 0);
        assert_eq!(path.steps(SidebarSection::Tasks, &SectionPage::Tickets), [ah(1)]);
    }

    #[test]
    fn a_path_reads_back_as_it_was() {
        let process = PageStep::Process { chat: ChatRef { repo: "/w".into(), id: "t1".into() }, id: "p1".into() };
        let thread = PageStep::Thread(ChatRef { repo: "/w".into(), id: "t2".into() });
        let doc = PageStep::Document { key: "DOC-3".into() };
        let path = trails(&[ah(467), pr(12), thread, process, doc, file("a.rs")]);
        let json = serde_json::to_string(&path.saved()).unwrap();
        assert_eq!(Trails::new(serde_json::from_str(&json).unwrap()), path);
    }
}
