//! What a repo's branches, worktrees and commits belong to: the pull request
//! of a branch, the ticket whose thread worked on it, the user's own chat
//! there, and the pull request a commit merged. [`links`] matches them, from
//! what's stored here alone; it runs once for a repo that shows, and again when
//! something it reads changed ([`From`]), never for a row or a frame. The
//! branch dropdown, the graph and the commit panel show what it found with
//! [`link`] and [`more`].

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex};

use super::hover_card::{self, HoverCardExt as _, Target};
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_repo::refs::{Refs, Worktree};
use ar_store::threads::{ThreadMeta, ThreadState};
use ar_tasks::participants::bot_of;
use ar_tasks::{PullRequest, Task, Tasks, ThreadRef};

/// A pull request, ticket or thread a branch, worktree or commit belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub target: Target,
    /// What a pull request or ticket is called: `PR-12`, `AH-12`, `WW-9514`.
    pub key: Option<String>,
    pub title: String,
    /// Whether there's still work on it.
    pub open: bool,
}

impl Link {
    fn of_review(review: &PullRequest) -> Self {
        Self {
            target: Target::Review(review.id.into()),
            key: Some(review.key()),
            title: review.title.clone(),
            open: review.is_open(),
        }
    }

    fn of_ticket(task: &Task) -> Self {
        Self { target: Target::Ticket(task.id), key: Some(task.key()), title: task.title.clone(), open: task.is_open() }
    }

    fn of_thread(repo: &Path, meta: &ThreadMeta) -> Self {
        let title = meta.title.trim();
        Self {
            target: Target::Thread(ThreadRef { repo: repo.to_path_buf(), id: meta.id.clone() }),
            key: None,
            title: if title.is_empty() { "New thread" } else { title }.to_owned(),
            open: meta.state != ThreadState::Done,
        }
    }

    pub fn name(&self) -> &str {
        self.key.as_deref().unwrap_or(&self.title)
    }

    fn glyph(&self) -> IconName {
        match self.target {
            Target::Review(_) => IconName::GitPullRequest,
            Target::Ticket(_) => IconName::SquareKanban,
            _ => IconName::MessagesSquare,
        }
    }

    /// It, in words: `ticket AH-12`.
    pub fn words(&self) -> String {
        let kind = match self.target {
            Target::Review(_) => "pull request",
            Target::Ticket(_) => "ticket",
            _ => "thread",
        };
        format!("{kind} {}", self.name())
    }
}

/// What a repo's branches (by their name, also on a remote), its worktrees (by their folder)
/// and its commits belong to, each with what matters most first.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Links {
    branches: HashMap<String, Rc<[Link]>>,
    folders: HashMap<PathBuf, Rc<[Link]>>,
    merged: HashMap<String, Rc<[Link]>>,
}

impl Links {
    pub fn branch(&self, name: &str) -> Rc<[Link]> {
        self.branches.get(name).cloned().unwrap_or_default()
    }

    pub fn worktree(&self, folder: &Path) -> Rc<[Link]> {
        self.folders.get(folder).cloned().unwrap_or_default()
    }

    /// The pull requests whose work became `commit`.
    pub fn merged(&self, commit: &str) -> Rc<[Link]> {
        self.merged.get(commit).cloned().unwrap_or_default()
    }
}

/// A thread, with where it worked.
#[derive(Debug, Clone, Copy)]
pub struct Worked<'a> {
    pub repo: &'a Path,
    pub meta: &'a ThreadMeta,
    /// The branch of its worktree that was removed: the thread is back in the repo's folder since.
    pub left: Option<&'a str>,
}

/// A link with what it's sorted by.
struct Found {
    link: Link,
    updated: i64,
}

impl Found {
    /// Pull requests and tickets before threads, open ones first, and the newest first among equals.
    fn rank(&self) -> impl Ord + use<> {
        let (thread, kind) = match self.link.target {
            Target::Review(_) => (false, 0),
            Target::Ticket(_) => (false, 1),
            _ => (true, 2),
        };
        (thread, !self.link.open, kind, Reverse(self.updated), self.link.key.clone())
    }
}

fn ranked<K: std::hash::Hash + Eq>(found: HashMap<K, Vec<Found>>) -> HashMap<K, Rc<[Link]>> {
    let rank = |mut found: Vec<Found>| -> Rc<[Link]> {
        found.sort_by_cached_key(Found::rank);
        // The same one found twice is beside itself.
        found.dedup_by(|a, b| a.link.target == b.link.target);
        found.into_iter().map(|found| found.link).collect()
    };
    found.into_iter().map(|(at, found)| (at, rank(found))).collect()
}

/// What the branches, worktrees and commits of the repo at `root` belong to. A pull request
/// matches the branch it merges; a ticket, those its threads (its worker and its planner)
/// worked on; and a thread, its worktree and the branch it last worked on, unless it's a
/// bot's, which the user meets as its ticket alone. `default` is the repo's default branch,
/// on which every chat starts, so it matches no thread.
pub fn links<'a>(
    root: &Path,
    refs: &Refs,
    default: Option<&str>,
    tasks: &Tasks,
    threads: impl IntoIterator<Item = Worked<'a>>,
) -> Links {
    // Without a branch known as the default, it's what chats in the repo's folder are on.
    let default = default.or(refs.head.branch.as_deref());
    let linked: HashMap<&Path, &Worktree> =
        refs.worktrees.iter().filter(|worktree| !worktree.main).map(|at| (at.folder.as_path(), at)).collect();
    // A worktree of it may be listed as a repo too.
    let ours = |repo: &Path| repo == root || refs.worktrees.iter().any(|worktree| worktree.folder == repo);

    let mut branches: HashMap<String, Vec<Found>> = HashMap::new();
    let mut folders: HashMap<PathBuf, Vec<Found>> = HashMap::new();
    let mut merged: HashMap<String, Vec<Found>> = HashMap::new();
    let found = |review: &PullRequest| Found { link: Link::of_review(review), updated: review.updated };
    for review in tasks.reviews().filter(|review| review.repo.as_deref().is_some_and(ours)) {
        if let Some((branch, _)) = review.request.merges() {
            branches.entry(branch.to_owned()).or_default().push(found(review));
        }
        if let Some(commit) = &review.request.merged {
            merged.entry(commit.commit.clone()).or_default().push(found(review));
        }
    }

    // Thread ids are unique across repos.
    let mut tickets: HashMap<&str, Vec<&Task>> = HashMap::new();
    for task in tasks.all() {
        for thread in task.threads.executing.iter().chain(&task.threads.planner) {
            tickets.entry(&thread.id).or_default().push(task);
        }
    }
    for (thread, task) in tasks.mergers() {
        tickets.entry(&thread.id).or_default().push(task);
    }
    for Worked { repo, meta, left } in threads {
        let worktree = meta.workspace.iter().flat_map(|at| at.ancestors()).find_map(|at| linked.get(at));
        // Another repo's branch may have the same name.
        let named = [meta.branch.as_deref(), left].into_iter().flatten().filter(|_| ours(repo));
        let mut on: Vec<&str> = named.chain(worktree.and_then(|worktree| worktree.branch.as_deref())).collect();
        on.retain(|branch| Some(*branch) != default);
        on.sort_unstable();
        on.dedup();
        if on.is_empty() && worktree.is_none() {
            continue;
        }
        let its = tickets.get(meta.id.as_str()).map_or(&[][..], Vec::as_slice);
        let own = bot_of(&meta.participants, false).is_none();
        let found = || {
            let tickets = its.iter().map(|task| Found { link: Link::of_ticket(task), updated: task.updated });
            tickets.chain(own.then(|| Found { link: Link::of_thread(repo, meta), updated: meta.updated }))
        };
        for branch in on {
            branches.entry(branch.to_owned()).or_default().extend(found());
        }
        if let Some(worktree) = worktree {
            folders.entry(worktree.folder.clone()).or_default().extend(found());
        }
    }
    // A worktree has what its branch has.
    for worktree in &refs.worktrees {
        let of_branch = worktree.branch.as_ref().and_then(|branch| branches.get(branch));
        for Found { link, updated } in of_branch.into_iter().flatten() {
            let found = Found { link: link.clone(), updated: *updated };
            folders.entry(worktree.folder.clone()).or_default().push(found);
        }
    }
    Links { branches: ranked(branches), folders: ranked(folders), merged: ranked(merged) }
}

/// What a repo's links were worked out from: they're the same while this is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct From {
    tasks: i64,
    threads: u64,
    removals: u64,
    refs: u64,
    default: Option<String>,
}

impl WorkspaceView {
    /// Works out what `repo`'s branches belong to for its graph, if anything they're worked out from changed.
    pub(super) fn follow_links(&self, repo: &Path, cx: &mut Context<Self>) {
        let Some(graph) = self.repo_graphs.get(repo).cloned() else { return };
        let known = graph.read(cx);
        let Some(refs) = known.refs(cx) else { return };
        let from = From {
            tasks: self.tasks.seq(),
            threads: self.workspace.revision(),
            removals: self.removals_revision,
            refs: known.refs_revision(),
            default: self.folders.get(repo).and_then(|folder| folder.read(cx).info.base_branch.clone()),
        };
        if known.links_from() == Some(&from) {
            return;
        }
        let removals = self.worktree_removals.read(cx).get();
        let left: HashMap<&str, &str> =
            removals.iter().filter_map(|gone| Some((gone.thread.as_str(), gone.branch.as_deref()?))).collect();
        let threads = self.workspace.chat_repos().flat_map(|repo| {
            let left = &left;
            let threads = self.workspace.threads(repo).iter();
            threads.map(move |meta| Worked { repo, meta, left: left.get(meta.id.as_str()).copied() })
        });
        let links = links(repo, refs, from.default.as_deref(), self.tasks.tasks(), threads);
        graph.update(cx, |graph, cx| graph.set_links(links, from, cx));
    }
}

/// `link` by its key, or a thread by its icon (and its title, when `titled`): it opens what it
/// names and shows its card on hover, apart from the row it's in.
pub fn link(id: impl Into<ElementId>, link: &Link, titled: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let target = link.target.clone();
    let title = titled.then(|| link.title.clone());
    let text = link.key.clone().or(title).map(SharedString::from);
    h_flex()
        .id(id)
        .role(gpui::Role::Link)
        .aria_label(SharedString::from(format!("Open {}", link.words())))
        .max_w(px(96.))
        // A key shows whole; a title gives way.
        .map(|line| if link.key.is_some() { line.flex_none() } else { line.min_w(IconSize::Sm.px()) })
        .gap_1()
        .text(Text::Xs, cx)
        .text_color(if link.open { theme.link } else { theme.muted_foreground })
        .tab_index(0)
        .cursor_pointer()
        .hover(gpui::Styled::underline)
        .block_mouse_except_scroll()
        .hover_card(target.clone())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            hover_card::dismiss(cx);
            hover_card::open(&target, window, cx);
        })
        .when(link.key.is_none(), |line| line.child(icon(link.glyph(), IconSize::Sm)))
        .children(text.map(|text| div().min_w_0().truncate().child(text)))
}

/// How many `links` there are beyond the first, with a menu that opens each; none where there's one.
pub fn more(id: SharedString, links: &Rc<[Link]>, cx: &App) -> Option<AnyElement> {
    let more = links.len().checked_sub(1).filter(|more| *more > 0)?;
    let links = links.clone();
    let button = Button::new(id)
        .ghost()
        .small()
        .h(px(20.))
        .px_0p5()
        .accessibility_label(format!("{more} more"))
        .child(div().text(Text::Xs, cx).text_color(cx.theme().muted_foreground).child(format!("+{more}")))
        .dropdown_menu(move |mut menu, _, _| {
            menu = menu.max_w(px(360.)).max_h(px(320.)).scrollable(true);
            for link in links.iter().skip(1) {
                let target = link.target.clone();
                let label = match &link.key {
                    Some(key) => format!("{key} {}", link.title),
                    None => link.title.clone(),
                };
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(icon(link.glyph(), IconSize::Sm))
                        .on_click(move |_, window, cx| hover_card::open(&target, window, cx)),
                );
            }
            menu
        });
    Some(div().flex_none().block_mouse_except_scroll().child(button).into_any_element())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use ar_repo::refs::Head;

    const ROOT: &str = "/work/demo";

    fn task(id: u64, status: &str, thread: &str) -> Value {
        json!({
            "id": format!("t{id}"), "title": format!("Ticket {id}"), "status": status, "repo": ROOT,
            "created_by": {"type": "operator"}, "created": 1, "updated": id,
            "threads": {"executing": {"repo": ROOT, "id": thread}},
        })
    }

    fn review(id: u64, status: &str, branch: &str) -> Value {
        json!({
            "id": format!("r{id}"), "title": format!("Review {id}"), "status": status, "repo": ROOT,
            "on": {"type": "unlinked"}, "created_by": {"type": "operator"}, "created": 1, "updated": id,
            "request": {"snapshot": {"base": "a", "head": "b", "branch": branch, "base_branch": "main", "files": [], "at": 1}},
        })
    }

    fn tasks(tasks: Vec<Value>, reviews: Vec<Value>) -> Tasks {
        let tasks = tasks.into_iter().map(|task| serde_json::from_value(task).unwrap());
        let reviews = reviews.into_iter().map(|review| serde_json::from_value(review).unwrap());
        Tasks::new(tasks, 100).with_reviews(reviews, 100)
    }

    fn thread(id: &str, branch: Option<&str>, workspace: Option<&str>) -> ThreadMeta {
        let meta = json!({
            "id": id, "agent": "hub", "title": format!("Chat {id}"), "created": 1, "updated": 1,
            "branch": branch, "workspace": workspace, "participants": ["operator"],
        });
        serde_json::from_value(meta).unwrap()
    }

    fn bots(mut meta: ThreadMeta) -> ThreadMeta {
        meta.participants = serde_json::from_value(json!([{"bot": "hubie"}])).unwrap();
        meta
    }

    fn refs(worktrees: &[(&str, Option<&str>)]) -> Refs {
        let worktree = |folder: &str, branch: Option<&str>, main| Worktree {
            folder: folder.into(),
            branch: branch.map(str::to_owned),
            commit: None,
            main,
            agent: false,
        };
        let linked = worktrees.iter().map(|(folder, branch)| worktree(folder, *branch, false));
        Refs {
            head: Head { branch: Some("main".into()), commit: None },
            worktrees: std::iter::once(worktree(ROOT, Some("main"), true)).chain(linked).collect(),
            ..Refs::default()
        }
    }

    fn here(meta: &ThreadMeta) -> Worked<'_> {
        Worked { repo: Path::new(ROOT), meta, left: None }
    }

    fn names(links: &[Link]) -> Vec<&str> {
        links.iter().map(Link::name).collect()
    }

    #[test]
    fn pull_requests_come_first_then_tickets_then_threads_and_open_work_before_finished() {
        let on = |branch: &str, tasks: &Tasks, threads: &[ThreadMeta]| {
            let found = links(Path::new(ROOT), &refs(&[]), Some("main"), tasks, threads.iter().map(here));
            names(&found.branch(branch)).into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        let mine = [thread("a", Some("fix"), None)];
        let all = tasks(vec![task(1, "in_development", "a")], vec![review(1, "open", "fix")]);
        assert_eq!(on("fix", &all, &mine), ["PR-1", "AH-1", "Chat a"]);
        // Finished: after the ticket, which was opened again, but never after a thread.
        let all = tasks(vec![task(1, "in_development", "a")], vec![review(1, "closed", "fix")]);
        assert_eq!(on("fix", &all, &mine), ["AH-1", "PR-1", "Chat a"]);
        let all = tasks(vec![task(1, "done", "a"), task(2, "done", "a")], vec![review(1, "closed", "fix")]);
        assert_eq!(on("fix", &all, &mine), ["PR-1", "AH-2", "AH-1", "Chat a"]);
        // A bot's thread is met as its ticket, once, whoever of its threads worked there.
        let mut planned = task(1, "planning", "a");
        planned["threads"]["planner"] = json!({"repo": ROOT, "id": "b"});
        let theirs = [bots(thread("a", Some("fix"), None)), bots(thread("b", Some("fix"), None))];
        assert_eq!(on("fix", &tasks(vec![planned], vec![]), &theirs), ["AH-1"]);
        assert_eq!(on("fix", &Tasks::default(), &theirs), [""; 0]);
        // A Linear ticket is one like any other.
        let mut linear = task(1, "in_review", "a");
        linear["id"] = json!("h1");
        linear["remote"] = json!({"host": "linear", "connection": "work", "key": "WW-9514"});
        assert_eq!(on("fix", &tasks(vec![linear], vec![]), &theirs), ["WW-9514"]);
    }

    #[test]
    fn the_default_branch_matches_no_thread() {
        let all = tasks(vec![task(1, "in_development", "a")], vec![]);
        let threads = [
            thread("a", Some("main"), None),
            thread("b", Some("main"), Some(ROOT)),
            thread("c", Some("main"), Some("/work/demo/docs")),
            thread("d", None, Some("/work/demo-hotfix")),
        ];
        let refs = refs(&[("/work/demo-hotfix", Some("main"))]);
        let found = links(Path::new(ROOT), &refs, Some("main"), &all, threads.iter().map(here));
        assert_eq!(names(&found.branch("main")), [""; 0]);
        assert_eq!(names(&found.worktree(Path::new(ROOT))), [""; 0]);
        // A worktree on it is still its thread's.
        assert_eq!(names(&found.worktree(Path::new("/work/demo-hotfix"))), ["Chat d"]);
        // With no default known, it's the branch checked out.
        let found = links(Path::new(ROOT), &refs, None, &all, threads.iter().map(here));
        assert_eq!(names(&found.branch("main")), [""; 0]);
    }

    #[test]
    fn repos_with_the_same_branch_name_dont_mix() {
        let mut elsewhere = review(1, "open", "fix");
        elsewhere["repo"] = json!("/work/other");
        elsewhere["request"]["merged"] = json!({"commit": "c1", "subject": "Fix", "at": 1});
        let all = tasks(vec![task(1, "in_development", "a")], vec![elsewhere]);
        let (theirs, visiting) = (thread("a", Some("fix"), None), thread("b", Some("fix"), Some("/work/wt/fix/src")));
        let from = |meta| Worked { repo: Path::new("/work/other"), meta, left: Some("fix") };
        let refs = refs(&[("/work/wt/fix", Some("mine"))]);
        let found = links(Path::new(ROOT), &refs, Some("main"), &all, [from(&theirs), from(&visiting)]);
        assert_eq!(names(&found.branch("fix")), [""; 0]);
        assert_eq!(names(&found.merged("c1")), [""; 0]);
        // One that works in a worktree of this repo does belong to it.
        assert_eq!(names(&found.branch("mine")), ["Chat b"]);
        assert_eq!(names(&found.worktree(Path::new("/work/wt/fix"))), ["Chat b"]);
    }

    #[test]
    fn a_removed_worktrees_branch_keeps_its_links() {
        let all = tasks(vec![task(1, "done", "a")], vec![]);
        // The thread is back in the repo's folder, on its default branch.
        let back = bots(thread("a", Some("main"), None));
        let left = Worked { left: Some("fix"), ..here(&back) };
        let found = links(Path::new(ROOT), &refs(&[]), Some("main"), &all, [left]);
        assert_eq!(names(&found.branch("fix")), ["AH-1"]);
        assert_eq!(names(&found.branch("main")), [""; 0]);
        // Removed by hand: the thread still names the folder and its branch.
        let gone = thread("a", Some("fix"), Some("/work/wt/fix"));
        let found = links(Path::new(ROOT), &refs(&[]), Some("main"), &all, [here(&gone)]);
        assert_eq!(names(&found.branch("fix")), ["AH-1", "Chat a"]);
        assert_eq!(names(&found.worktree(Path::new("/work/wt/fix"))), [""; 0]);
    }

    #[test]
    fn a_worktree_has_its_branchs_links_and_a_commit_the_pull_request_it_merged() {
        let mut merged = review(1, "closed", "fix");
        merged["request"]["merged"] = json!({"commit": "c1", "subject": "Fix", "at": 1});
        let refs = refs(&[("/work/wt/fix", Some("fix")), ("/work/wt/look", None)]);
        let look = thread("a", None, Some("/work/wt/look"));
        let found =
            links(Path::new(ROOT), &refs, Some("main"), &tasks(vec![], vec![merged]), std::iter::once(here(&look)));
        assert_eq!(names(&found.worktree(Path::new("/work/wt/fix"))), ["PR-1"]);
        assert_eq!(names(&found.worktree(Path::new("/work/wt/look"))), ["Chat a"]);
        assert_eq!(names(&found.merged("c1")), ["PR-1"]);
        assert_eq!(names(&found.merged("c2")), [""; 0]);
    }
}
