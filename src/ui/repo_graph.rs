//! A repo's commit graph, Repos' main view of it: every commit its branches,
//! remotes, tags and worktrees reach, newest first, on lanes that show how
//! they relate, each with the names that are on it. What isn't committed is
//! the row over them, on a line to the commit checked out. The rows are read a page
//! at a time as the list scrolls, and only the pages near what shows are kept
//! in memory. Nothing here runs git: it follows what the connectors read
//! (`ar_store::git_refs`, `git_graph`, `git_working`) and asks for more, only while it's on
//! screen. Fetching what it follows is `ui::repo_fetch`'s, and searching the commits `ui::repo_search`'s.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, PathBuilder, Pixels, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, UniformListScrollHandle, Window, canvas, div, fill, point, prelude::FluentBuilder as _, px,
    size, uniform_list,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::repo_branches::{NAMED, upstream_mark, upstream_words};
use super::repo_commit::{Picked, files_words};
use super::repo_links::{self, Link, Links, link, more};
use super::repo_search::Search;
use super::repo_tabs::graph_width;
use crate::clock::now;
use crate::data::Live;
use crate::ui::empty::empty_state;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::{Actor, Entity as _};
use ar_repo::graph::{Edge, GraphRow};
use ar_repo::refs::Refs;
use ar_store::git_content;
use ar_store::git_fetch::Fetches;
use ar_store::git_graph::{self, GitGraph, GraphAction, GraphRequest, LIMIT, PAGE, Page};
use ar_store::git_refs::{self, GitRefs};
use ar_store::git_working::{self, WorkingTree};
use ar_store::threads::relative_time;
use ar_store::ui_state::RepoView;

const ROW: f32 = 28.;
const LANE: f32 = 14.;
const LINE: f32 = 1.5;
const DOT: f32 = 4.;
/// Narrower than this, the graph has fewer lanes and labels.
const NARROW: f32 = 500.;
/// The least room beside the lanes it shows each commit's short id with, and its author.
const WITH_ID: f32 = 420.;
const WITH_AUTHOR: f32 = 540.;
/// How close to the last row read the next page is asked for.
const AHEAD: usize = 150;
/// How many pages on either side of those showing stay in memory.
const NEAR: usize = 2;
/// How often it's drawn again while on screen, for how long ago things were and a fetch that's due.
const TICK: Duration = Duration::from_secs(30);

/// What a name on a commit is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mark {
    /// `HEAD`, on no branch.
    Head,
    /// The branch checked out.
    Current,
    Branch,
    Worktree,
    Remote,
    Tag,
}

/// A name on a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Label {
    mark: Mark,
    name: String,
    /// The remotes whose branch of the same name is on the same commit.
    on: Vec<String>,
    /// What it belongs to.
    links: Rc<[Link]>,
}

impl Label {
    fn words(&self) -> String {
        let kind = match self.mark {
            Mark::Head => return "HEAD".to_owned(),
            Mark::Current => "Current branch",
            Mark::Branch => "Branch",
            Mark::Worktree => "Worktree",
            Mark::Remote => "Remote branch",
            Mark::Tag => "Tag",
        };
        let on = if self.on.is_empty() { String::new() } else { format!(", also on {}", self.on.join(", ")) };
        let links = self.links.iter().take(NAMED).map(Link::words);
        std::iter::once(format!("{kind} {}{on}", self.name)).chain(links).collect::<Vec<_>>().join(", ")
    }
}

/// The names on each commit, the ones that matter most first; none for a branch gone from its remote.
fn labels(refs: &Refs, fetches: &Fetches, links: &Links) -> HashMap<String, Vec<Label>> {
    let mut labels: HashMap<String, Vec<Label>> = HashMap::new();
    let mut add = |commit: &str, mark, name: String, links: Rc<[Link]>| {
        labels.entry(commit.to_owned()).or_default().push(Label { mark, name, on: Vec::new(), links });
    };
    if let (None, Some(commit)) = (&refs.head.branch, &refs.head.commit) {
        add(commit, Mark::Head, "HEAD".to_owned(), Rc::default());
    }
    for branch in &refs.branches {
        let current = refs.head.branch.as_ref() == Some(&branch.name);
        let mark = if current { Mark::Current } else { Mark::Branch };
        add(&branch.commit, mark, branch.name.clone(), links.branch(&branch.name));
    }
    for worktree in refs.worktrees.iter().filter(|worktree| !worktree.main && worktree.branch.is_none()) {
        if let Some(commit) = &worktree.commit {
            let name = super::sidebar::path_name(&worktree.folder);
            add(commit, Mark::Worktree, name, links.worktree(&worktree.folder));
        }
    }
    for tag in &refs.tags {
        add(&tag.commit, Mark::Tag, tag.name.clone(), Rc::default());
    }
    for remote in &refs.remotes {
        for branch in remote.branches.iter().filter(|branch| !fetches.is_gone(&remote.name, branch)) {
            let here = labels.entry(branch.commit.clone()).or_default();
            // A local branch and its copy on a remote, at the same commit, share one label.
            let local = here
                .iter_mut()
                .find(|label| matches!(label.mark, Mark::Current | Mark::Branch) && label.name == branch.name);
            match local {
                Some(label) => label.on.push(remote.name.clone()),
                None => here.push(Label {
                    mark: Mark::Remote,
                    name: format!("{}/{}", remote.name, branch.name),
                    on: Vec::new(),
                    links: links.branch(&branch.name),
                }),
            }
        }
    }
    for labels in labels.values_mut() {
        labels.sort_by_key(|label| label.mark);
    }
    labels
}

/// What's picked in the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Pick {
    /// A row's commit, or a stash's.
    Commit(String),
    Uncommitted,
}

/// What was last asked of the connector.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    tips: String,
    want: usize,
    until: Option<String>,
}

/// A graph read whose pages near the reader's place are in memory, to show in place of the one before.
struct Ready {
    graph: GitGraph,
    pages: Vec<(usize, Page)>,
    /// How many rows further down the reader's place is.
    moved: i64,
}

/// The commit graph of one repo.
pub struct RepoGraph {
    pub(super) root: PathBuf,
    refs: Entity<Live<Option<GitRefs>>>,
    /// Counts the times they were read.
    refs_revision: u64,
    /// What its branches, worktrees and commits belong to, and what that was worked out from.
    links: Links,
    links_from: Option<repo_links::From>,
    fetches: Entity<Live<Fetches>>,
    /// When a fetch that was due was last asked for (Unix seconds).
    pub(super) asked_fetch_at: Option<i64>,
    ticking: Task<()>,
    graph: Entity<Live<Option<GitGraph>>>,
    request: Entity<Live<Option<GraphRequest>>>,
    labels: HashMap<String, Vec<Label>>,
    /// The graph the rows are of: the last one read, once its first page is here.
    pub(super) shown: Option<GitGraph>,
    pages: BTreeMap<usize, Rc<Page>>,
    loading: HashMap<usize, Task<()>>,
    /// The lanes the rows seen so far reach.
    width: usize,
    pub(super) picked: Option<Pick>,
    working: Entity<Live<Option<WorkingTree>>>,
    /// How many rows are over the commits': the uncommitted changes' one, while there are any.
    lead: usize,
    /// The commit to scroll to once its row is known, and whether to its place at the top.
    going: Option<(String, ScrollStrategy)>,
    seeking: Task<()>,
    asked: Option<Asked>,
    /// Whether pages gone from the cache were asked for again.
    mending: bool,
    pub(super) on_screen: bool,
    pub(super) search: Search,
    scroll: UniformListScrollHandle,
    swapping: Task<()>,
    /// How many rows each long section of the Branches list shows, where more were asked for.
    listed: HashMap<String, usize>,
}

impl RepoGraph {
    /// The graph of the repo at `root`, back where `view` left it.
    pub fn new(root: PathBuf, view: &RepoView, cx: &mut Context<Self>) -> Self {
        let at = root.clone();
        let refs = Live::new(&[GitRefs::KIND], move |read| git_refs::refs(read, &at), cx);
        let at = root.clone();
        let graph = Live::new(&[GitGraph::KIND], move |read| git_graph::graph(read, &at), cx);
        let at = root.clone();
        let request = Live::new(&[GraphRequest::KIND], move |read| git_graph::request(read, &at), cx);
        let at = root.clone();
        let fetches = Live::new(Fetches::KINDS, move |read| Fetches::of(read, &at), cx);
        let at = root.clone();
        let working = Live::new(&[WorkingTree::KIND], move |read| git_working::tree(read, &at), cx);
        cx.observe(&working, |this, _, cx| this.working_read(cx)).detach();
        cx.observe(&refs, |this, _, cx| this.refs_moved(cx)).detach();
        cx.observe(&fetches, |this, _, cx| this.name_commits(cx)).detach();
        cx.observe(&graph, |this, _, cx| this.graph_read(cx)).detach();
        // An answer that changed nothing, or a failure.
        cx.observe(&request, |_, _, cx| cx.notify()).detach();
        let search = Search::new(root.clone(), view, cx);
        let mut this = Self {
            root,
            refs,
            refs_revision: 0,
            links: Links::default(),
            links_from: None,
            fetches,
            asked_fetch_at: None,
            ticking: Task::ready(()),
            graph,
            request,
            labels: HashMap::new(),
            shown: None,
            pages: BTreeMap::new(),
            loading: HashMap::new(),
            width: 1,
            picked: if view.uncommitted { Some(Pick::Uncommitted) } else { view.commit.clone().map(Pick::Commit) },
            lead: usize::from(uncommitted(working.read(cx).get().as_ref()) > 0),
            working,
            going: view.top.clone().map(|top| (top, ScrollStrategy::Top)),
            seeking: Task::ready(()),
            asked: None,
            mending: false,
            on_screen: false,
            search,
            scroll: UniformListScrollHandle::new(),
            swapping: Task::ready(()),
            listed: HashMap::new(),
        };
        this.refs_moved(cx);
        this.graph_read(cx);
        this
    }

    pub fn refs<'a>(&'a self, cx: &'a gpui::App) -> Option<&'a Refs> {
        self.refs.read(cx).get().as_ref().map(|read| &read.refs)
    }

    pub fn fetches<'a>(&'a self, cx: &'a gpui::App) -> &'a Fetches {
        self.fetches.read(cx).get()
    }

    pub fn refs_revision(&self) -> u64 {
        self.refs_revision
    }

    pub fn links(&self) -> &Links {
        &self.links
    }

    pub fn links_from(&self) -> Option<&repo_links::From> {
        self.links_from.as_ref()
    }

    /// Takes what its branches belong to, worked out again.
    pub fn set_links(&mut self, links: Links, from: repo_links::From, cx: &mut Context<Self>) {
        self.links_from = Some(from);
        if self.links != links {
            self.links = links;
            self.name_commits(cx);
        }
    }

    pub fn listed(&self, section: &str) -> usize {
        self.listed.get(section).copied().unwrap_or(super::repo_branches::LISTED)
    }

    pub fn list_more(&mut self, section: &str, cx: &mut Context<Self>) {
        let more = self.listed(section) + super::repo_branches::MORE;
        self.listed.insert(section.to_owned(), more);
        cx.notify();
    }

    /// Whether it's on screen: only then is its graph kept up to date.
    pub fn set_on_screen(&mut self, on_screen: bool, cx: &mut Context<Self>) {
        if on_screen && !self.on_screen {
            self.on_screen = true;
            // What failed before is tried again.
            self.asked = None;
            self.follow(cx);
            self.ask_search(cx);
            self.ticking = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(TICK).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            });
        } else if !on_screen && self.on_screen {
            self.ticking = Task::ready(());
            self.rest_search(cx);
        }
        self.on_screen = on_screen;
    }

    /// Where it's left, for the next start.
    pub fn note(&self, view: &mut RepoView) {
        view.search = self.search.note();
        (view.commit, view.uncommitted) = match &self.picked {
            Some(Pick::Commit(commit)) => (Some(commit.clone()), false),
            Some(Pick::Uncommitted) => (None, true),
            None => (None, false),
        };
        view.top = match &self.going {
            Some((top, ScrollStrategy::Top)) => Some(top.clone()),
            _ => self.top().filter(|(row, _)| *row > 0).map(|(_, id)| id),
        };
    }

    fn offset(&self) -> Pixels {
        self.scroll.0.borrow().base_handle.offset().y
    }

    /// The first commit showing, and its place among them.
    fn top(&self) -> Option<(usize, String)> {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a row's number, from 0")]
        let row = ((f32::from(-self.offset()) / ROW).max(0.) as usize).saturating_sub(self.lead);
        Some((row, self.row(row)?.id.clone()))
    }

    fn row(&self, index: usize) -> Option<&GraphRow> {
        self.pages.get(&(index / PAGE))?.rows.get(index % PAGE)
    }

    /// What isn't committed was read: its row comes or goes, and what's being read stays where it is.
    fn working_read(&mut self, cx: &mut Context<Self>) {
        let lead = usize::from(uncommitted(self.working.read(cx).get().as_ref()) > 0);
        if lead != self.lead {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let mut offset = handle.offset();
            if offset.y < px(0.) {
                offset.y = (offset.y + px(if lead > self.lead { -ROW } else { ROW })).min(px(0.));
                handle.set_offset(offset);
            }
            self.lead = lead;
        }
        cx.notify();
    }

    pub fn uncommitted_picked(&self) -> bool {
        self.picked == Some(Pick::Uncommitted)
    }

    fn refs_moved(&mut self, cx: &mut Context<Self>) {
        self.refs_revision += 1;
        self.follow(cx);
        self.ask_search(cx);
        self.name_commits(cx);
    }

    fn name_commits(&mut self, cx: &mut Context<Self>) {
        self.labels = self.refs(cx).map_or_default(|refs| labels(refs, self.fetches(cx), &self.links));
        cx.notify();
    }

    /// Asks for the graph again where the refs moved since it was read: as deep as the reader is.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(tips) = self.refs(cx).map(|refs| refs.tips.clone()).filter(|_| self.on_screen) else { return };
        if self.graph.read(cx).get().as_ref().is_some_and(|graph| graph.tips == tips) {
            return;
        }
        let top = self.top().filter(|(row, _)| *row > 0);
        let want = top.as_ref().map_or(0, |(row, _)| *row) + 1;
        let going = self.going.as_ref().map(|(commit, _)| commit.clone());
        self.ask(tips, want, going.or(top.map(|(_, commit)| commit)), cx);
    }

    fn ask(&mut self, tips: String, want: usize, until: Option<String>, cx: &mut Context<Self>) {
        let asked = Asked { tips, want, until };
        if self.asked.as_ref() == Some(&asked) {
            return;
        }
        self.asked = Some(asked.clone());
        let Asked { tips, want, until } = asked;
        crate::data::apply(Actor::App, GraphAction::Ask { root: self.root.clone(), tips, want, until }, cx);
    }

    /// A graph was read: more of the one showing, or one to show in its place.
    fn graph_read(&mut self, cx: &mut Context<Self>) {
        let Some(graph) = self.graph.read(cx).get().clone() else { return };
        self.mending = false;
        if self.shown.as_ref().is_some_and(|shown| shown.tips == graph.tips) {
            self.shown = Some(graph);
            self.seek(cx);
            cx.notify();
            return;
        }
        // The one showing stays until the pages at the reader's place are here.
        let top = self.top().filter(|(row, _)| *row > 0);
        let dir = git_content::cache_dir();
        let read = cx.background_spawn(async move {
            let (at, moved) = match &top {
                Some((row, commit)) => {
                    let now = git_graph::locate(&dir, &graph, commit, row / PAGE).unwrap_or(*row);
                    (now, i64::try_from(now).unwrap_or_default() - i64::try_from(*row).unwrap_or_default())
                }
                None => (0, 0),
            };
            let near = (at / PAGE)..(at / PAGE + 2).min(graph.pages);
            let pages = near.filter_map(|index| Some((index, git_graph::page(&dir, &graph.tips, index)?))).collect();
            Ready { graph, pages, moved }
        });
        self.swapping = cx.spawn(async move |this, cx| {
            let ready = read.await;
            let _ = this.update(cx, |this, cx| this.swap(ready, cx));
        });
    }

    fn swap(&mut self, ready: Ready, cx: &mut Context<Self>) {
        self.loading.clear();
        self.pages.clear();
        self.shown = Some(ready.graph);
        for (index, page) in ready.pages {
            self.keep(index, page);
        }
        if ready.moved != 0 {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let mut offset = handle.offset();
            #[expect(clippy::cast_precision_loss, reason = "at most the 100,000 rows listed")]
            let down = px(ready.moved as f32 * ROW);
            offset.y = (offset.y - down).min(px(0.));
            handle.set_offset(offset);
        }
        self.seek(cx);
        cx.notify();
    }

    fn keep(&mut self, index: usize, page: Page) {
        self.width = page.rows.iter().map(GraphRow::width).fold(self.width, usize::max);
        self.pages.insert(index, Rc::new(page));
    }

    /// Scrolls to the commit it's going to, reading on to it where it's further down than what's read.
    fn seek(&mut self, cx: &mut Context<Self>) {
        let (Some((commit, strategy)), Some(graph)) = (self.going.clone(), self.shown.clone()) else { return };
        let near = self.top().map_or(0, |(row, _)| row / PAGE);
        let dir = git_content::cache_dir();
        let wanted = commit.clone();
        let find = cx.background_spawn(async move { (git_graph::locate(&dir, &graph, &wanted, near), graph) });
        self.seeking = cx.spawn(async move |this, cx| {
            let (row, graph) = find.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(row) = row {
                    this.going = None;
                    this.scroll.scroll_to_item_strict(row + this.lead, strategy);
                    cx.notify();
                } else if this.refs(cx).is_some_and(|refs| refs.tips != graph.tips) {
                    // The graph that has it is being read.
                    this.follow(cx);
                } else if graph.more && graph.commits < LIMIT {
                    this.ask(graph.tips, graph.commits, Some(commit), cx);
                } else {
                    this.going = None;
                }
            });
        });
    }

    /// Picks `commit` and goes to it, or for a stash to `at`, the commit it was made on, leaving the search.
    pub fn go(&mut self, commit: String, at: Option<String>, cx: &mut Context<Self>) {
        self.search.close();
        self.forget_search(cx);
        self.go_to(commit, at, cx);
    }

    /// The same, with the search left as it is.
    pub(super) fn go_to(&mut self, commit: String, at: Option<String>, cx: &mut Context<Self>) {
        self.going = Some((at.unwrap_or_else(|| commit.clone()), ScrollStrategy::Center));
        self.picked = Some(Pick::Commit(commit));
        self.seek(cx);
        cx.notify();
    }

    /// The commit picked, as far as it's known: its row, or its stash.
    pub fn picked(&self, cx: &gpui::App) -> Option<Picked> {
        let Some(Pick::Commit(id)) = self.picked.clone() else { return None };
        let row = self.pages.values().flat_map(|page| &page.rows).find(|row| row.id == id);
        if let Some(row) = row {
            let about = Some((row.author.clone(), row.time));
            return Some(Picked { id, subject: Some(row.subject.clone()), about, stash: false });
        }
        if let Some(found) = self.search.commit(&id, cx) {
            let about = Some((found.author.clone(), found.time));
            return Some(Picked { id, subject: Some(found.subject.clone()), about, stash: false });
        }
        let stash = self.refs(cx).and_then(|refs| refs.stashes.iter().find(|stash| stash.commit == id));
        Some(match stash {
            Some(stash) => {
                let about = Some((stash.name.clone(), stash.time));
                Picked { id, subject: Some(stash.subject.clone()), about, stash: true }
            }
            None => Picked { id, subject: None, about: None, stash: false },
        })
    }

    /// Reads the pages `rows` are on, lets go of those far from them, and asks
    /// for more of the graph near its end.
    fn showing(&mut self, rows: &Range<usize>, cx: &mut Context<Self>) {
        let Some(graph) = self.shown.clone() else { return };
        let (first, last) = (rows.start / PAGE, rows.end / PAGE);
        for index in (first..=last).filter(|index| *index < graph.pages) {
            if !self.pages.contains_key(&index) && !self.loading.contains_key(&index) {
                self.load(&graph, index, cx);
            }
        }
        // The next one, before it's needed.
        let next = last + 1;
        if next < graph.pages && !self.pages.contains_key(&next) && !self.loading.contains_key(&next) {
            self.load(&graph, next, cx);
        }
        self.pages.retain(|index, _| (first.saturating_sub(NEAR)..=last + NEAR).contains(index));
        let current = self.refs(cx).is_none_or(|refs| refs.tips == graph.tips);
        if graph.more && current && graph.commits < LIMIT && rows.end + AHEAD >= graph.commits {
            let this = cx.entity();
            cx.defer(move |cx| {
                this.update(cx, |this, cx| this.ask(graph.tips, graph.commits + PAGE, None, cx));
            });
        }
    }

    fn load(&mut self, graph: &GitGraph, index: usize, cx: &mut Context<Self>) {
        let dir = git_content::cache_dir();
        let tips = graph.tips.clone();
        let (from, commits) = (tips.clone(), graph.commits);
        let read = cx.background_spawn(async move { git_graph::page(&dir, &from, index) });
        let task = cx.spawn(async move |this, cx| {
            let page = read.await;
            let _ = this.update(cx, |this, cx| {
                this.loading.remove(&index);
                if this.shown.as_ref().is_none_or(|shown| shown.tips != tips) {
                    return;
                }
                if let Some(page) = page {
                    this.mending = false;
                    this.keep(index, page);
                    cx.notify();
                } else if !this.mending {
                    // Gone from the cache (cleared, say): it's read again.
                    this.mending = true;
                    this.asked = None;
                    this.ask(tips, commits, None, cx);
                }
            });
        });
        self.loading.insert(index, task);
    }

    /// The commit whose row is marked: the one picked, or the one a stash picked was made on.
    fn marked(&self, cx: &gpui::App) -> Option<String> {
        let Some(Pick::Commit(picked)) = &self.picked else { return None };
        let stash = self.refs(cx).and_then(|refs| refs.stashes.iter().find(|stash| stash.commit == *picked));
        Some(stash.map_or(picked, |stash| &stash.parent).clone())
    }

    /// Where the branch checked out stands, and when the remotes were fetched.
    fn render_head(&self, narrow: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let refs = self.refs(cx)?;
        let branch = refs.head.branch.as_ref();
        let name = match (branch, &refs.head.commit) {
            (Some(branch), _) => branch.clone(),
            (None, Some(commit)) => format!("Detached at {}", commit.get(..7).unwrap_or(commit)),
            (None, None) => return None,
        };
        let found = branch.and_then(|name| refs.branches.iter().find(|branch| branch.name == *name));
        let upstream = found.map(|branch| &branch.upstream);
        let words = upstream.map_or_else(|| name.clone(), |upstream| format!("{name} · {}", upstream_words(upstream)));
        let head = h_flex()
            .id("graph-head")
            .role(gpui::Role::Label)
            .aria_value(SharedString::from(words.clone()))
            .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
            .min_w(px(96.))
            .gap_2()
            .child(icon(IconName::GitBranch, IconSize::Sm).text_color(cx.theme().primary))
            .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(name)))
            .children(upstream.map(|upstream| upstream_mark(upstream, cx)));
        Some(
            h_flex()
                .flex_none()
                .h(px(36.))
                .pl_3()
                .pr_2()
                .gap_2()
                .text(Text::Sm, cx)
                .child(head)
                .child(div().flex_1())
                .children(if narrow { self.render_search_button(cx) } else { None })
                .children(self.render_fetch(cx).into_iter().flatten())
                .into_any_element(),
        )
    }

    /// The row of what isn't committed, over the commits.
    fn render_uncommitted(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let count = uncommitted(self.working.read(cx).get().as_ref());
        let files = files_words(count);
        h_flex()
            .id("graph-uncommitted")
            .role(gpui::Role::ListItem)
            .aria_label("Uncommitted changes")
            .aria_value(SharedString::from(files.clone()))
            .w_full()
            .h(px(ROW))
            .pl_2()
            .pr_3()
            .gap_2()
            .text(Text::Sm, cx)
            .tab_index(0)
            .cursor_pointer()
            .hover(|row| row.bg(theme.list_hover))
            .when(self.uncommitted_picked(), |row| row.bg(theme.list_active))
            .on_click(cx.listener(|this, _, _, cx| this.pick(Pick::Uncommitted, cx)))
            .child(lanes(&Dot::Uncommitted { joined: look.head.is_some() }, look))
            .child(div().flex_1().min_w_0().truncate().child("Uncommitted changes"))
            .child(
                div()
                    .flex_none()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(files)),
            )
            .into_any_element()
    }

    pub(super) fn pick(&mut self, pick: Pick, cx: &mut Context<Self>) {
        self.picked = Some(pick);
        super::resize_handle::show_pane(ar_store::ui_state::Pane::RepoHistory);
        cx.notify();
    }

    fn render_row(&self, index: usize, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let blank = || div().id(("graph-row", index)).w_full().h(px(ROW)).into_any_element();
        let Some(row) = self.row(index) else {
            let ended = self.shown.as_ref().is_some_and(|graph| index == graph.commits);
            if !ended {
                return blank();
            }
            return h_flex()
                .id("graph-limit")
                .role(gpui::Role::Label)
                .aria_value("Older commits aren't listed")
                .h(px(ROW))
                .px_3()
                .text(Text::Sm, cx)
                .text_color(cx.theme().muted_foreground)
                .child("Older commits aren't listed")
                .into_any_element();
        };
        let theme = cx.theme().clone();
        let marked = look.marked.as_ref() == Some(&row.id);
        let labels = self.labels.get(&row.id).map_or(&[][..], Vec::as_slice);
        let age = relative_time(now(), row.time);
        let names = labels.iter().map(Label::words);
        let details: Vec<String> = names.chain([row.author.clone(), age.clone(), row.short_id().to_owned()]).collect();
        let picked = row.id.clone();
        let muted = |width: f32| {
            div().flex_none().w(px(width)).truncate().text(Text::Xs, cx).text_color(theme.muted_foreground)
        };
        h_flex()
            .id(("graph-row", index))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(row.subject.clone()))
            .aria_value(SharedString::from(details.join(" · ")))
            .w_full()
            .h(px(ROW))
            .pl_2()
            .pr_3()
            .gap_2()
            .text(Text::Sm, cx)
            .tab_index(0)
            .cursor_pointer()
            .hover(|row| row.bg(theme.list_hover))
            .when(marked, |row| row.bg(theme.list_active))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.pick(Pick::Commit(picked.clone()), cx);
            }))
            .child(lanes(&Dot::Commit { row, head: look.head.as_ref() == Some(&row.id) }, look))
            .children(render_labels(index, labels, look.narrow, cx))
            .child(div().flex_1().min_w_0().truncate().child(SharedString::from(row.subject.clone())))
            .when(look.author, |line| line.child(muted(104.).child(SharedString::from(row.author.clone()))))
            .child(muted(32.).text_right().child(SharedString::from(age)))
            .when(look.id, |line| {
                line.child(
                    muted(60.)
                        .font_family(theme.mono_font_family.clone())
                        .child(SharedString::from(row.short_id().to_owned())),
                )
            })
            .into_any_element()
    }
}

/// What every row of a frame shares.
struct Look {
    narrow: bool,
    author: bool,
    id: bool,
    /// How many lanes have a column of their own; those beyond share the last.
    lanes: usize,
    colors: [Hsla; 5],
    background: Hsla,
    marked: Option<String>,
    head: Option<String>,
    /// Whether there are uncommitted changes, whose line leads to the commit checked out.
    uncommitted: bool,
}

/// How many files aren't committed.
fn uncommitted(tree: Option<&WorkingTree>) -> usize {
    tree.map_or(0, |tree| tree.working.files)
}

/// What a row's dot is of.
enum Dot<'a> {
    Commit {
        row: &'a GraphRow,
        head: bool,
    },
    /// What isn't committed, `joined` to the commit checked out, if there's one.
    Uncommitted {
        joined: bool,
    },
}

/// The names on a commit: at most two (one where it's narrow), and how many more.
fn render_labels(row: usize, labels: &[Label], narrow: bool, cx: &gpui::App) -> Vec<AnyElement> {
    let theme = cx.theme();
    let (few, rest) = labels.split_at(labels.len().min(if narrow { 1 } else { 2 }));
    let chip = || h_flex().flex_none().h(px(20.)).px_1p5().gap_1().rounded_md().text(Text::Xs, cx).bg(theme.secondary);
    let mut chips: Vec<AnyElement> = few
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let glyph = match label.mark {
                Mark::Head => IconName::GitCommitVertical,
                Mark::Current | Mark::Branch => IconName::GitBranch,
                Mark::Worktree => IconName::Folder,
                Mark::Remote => IconName::Globe,
                Mark::Tag => IconName::Tag,
            };
            let words = SharedString::from(label.words());
            let id = |what: &str| SharedString::from(format!("label-{row}-{index}-{what}"));
            let first = label.links.first().map(|first| link(id("link"), first, false, cx));
            // Where it's narrow, its words alone name the others.
            let more = if narrow { None } else { more(id("more"), &label.links, cx) };
            let current = matches!(label.mark, Mark::Current | Mark::Head);
            chip()
                .id(SharedString::from(format!("label-{row}-{index}")))
                .role(gpui::Role::Label)
                .aria_value(words.clone())
                .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
                .when(current, |chip| chip.bg(theme.primary.opacity(0.15)).text_color(theme.primary))
                .when(matches!(label.mark, Mark::Remote | Mark::Tag), |chip| chip.text_color(theme.muted_foreground))
                .child(icon(glyph, IconSize::Sm))
                // What it belongs to takes its room from the name, so the commit's subject keeps its own.
                .child(
                    h_flex()
                        .max_w(px(if narrow { 90. } else { 130. }))
                        .gap_1p5()
                        .child(div().min_w_0().truncate().child(SharedString::from(label.name.clone())))
                        .children(first)
                        .children(more),
                )
                .when(!label.on.is_empty(), |chip| chip.child(icon(IconName::Globe, IconSize::Sm)))
                .into_any_element()
        })
        .collect();
    if !rest.is_empty() {
        let words = SharedString::from(rest.iter().map(Label::words).collect::<Vec<_>>().join("\n"));
        chips.push(
            chip()
                .id(("more-labels", row))
                .role(gpui::Role::Label)
                .aria_value(words.clone())
                .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
                .text_color(theme.muted_foreground)
                .child(SharedString::from(format!("+{}", rest.len())))
                .into_any_element(),
        );
    }
    chips
}

/// The lines through a row, and its dot.
fn lanes(dot: &Dot<'_>, look: &Look) -> impl IntoElement + use<> {
    let last = look.lanes - 1;
    let (lane, through, ring) = match dot {
        Dot::Commit { row, head } => (row.lane, &row.edges[..], *head),
        Dot::Uncommitted { .. } => (0, &[][..], true),
    };
    // From the uncommitted changes, down the first lane to the commit checked out.
    let to_head = match dot {
        Dot::Commit { row, .. } if !row.to_head || !look.uncommitted => None,
        Dot::Commit { row, .. } if row.lane == 0 => Some(Edge::In(0)),
        Dot::Commit { .. } => Some(Edge::Pass(0)),
        Dot::Uncommitted { joined } => joined.then_some(Edge::Out(0)),
    };
    // Lanes past the last column are drawn in it, once each way, dotted.
    let mut edges: Vec<(Edge, bool)> = Vec::with_capacity(through.len() + 1);
    edges.extend(to_head.map(|edge| (edge, true)));
    for edge in through {
        let beyond = edge.lane() > last;
        let drawn = match edge {
            Edge::Pass(lane) => Edge::Pass((*lane).min(last)),
            Edge::In(lane) => Edge::In((*lane).min(last)),
            Edge::Out(lane) => Edge::Out((*lane).min(last)),
        };
        if !edges.iter().any(|(edge, _)| *edge == drawn) {
            edges.push((drawn, beyond));
        }
    }
    let (lane, colors, background) = (lane.min(last), look.colors, look.background);
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            #[expect(clippy::cast_precision_loss, reason = "a lane's number, at most 10")]
            let across = |lane: usize| bounds.left() + px((lane as f32 + 0.5) * LANE);
            let color = |lane: usize| colors[lane % colors.len()];
            let (dot, middle) = (across(lane), bounds.top() + bounds.size.height / 2.);
            let mut upright = |x: Pixels, from: Pixels, to: Pixels, color: Hsla, dotted: bool| {
                let part =
                    |from: Pixels, to: Pixels| Bounds::new(point(x - px(LINE / 2.), from), size(px(LINE), to - from));
                if !dotted {
                    window.paint_quad(fill(part(from, to), color));
                    return;
                }
                let mut at = from;
                while at < to {
                    window.paint_quad(fill(part(at, (at + px(2.)).min(to)), color));
                    at += px(4.);
                }
            };
            let mut curves = Vec::new();
            for (edge, dotted) in edges {
                let x = across(edge.lane());
                match edge {
                    Edge::Pass(lane) => upright(x, bounds.top(), bounds.bottom(), color(lane), dotted),
                    Edge::In(at) if at == lane => upright(x, bounds.top(), middle, color(at), dotted),
                    Edge::Out(at) if at == lane => upright(x, middle, bounds.bottom(), color(at), dotted),
                    Edge::In(at) => curves.push((x, bounds.top(), color(at))),
                    Edge::Out(at) => curves.push((x, bounds.bottom(), color(at))),
                }
            }
            for (x, end, color) in curves {
                let mut path = PathBuilder::stroke(px(LINE));
                path.move_to(point(x, end));
                path.curve_to(point(dot, middle), point(x, middle));
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            }
            let mut circle = |radius: f32, color: Hsla| {
                let around =
                    Bounds::new(point(dot - px(radius), middle - px(radius)), size(px(2. * radius), px(2. * radius)));
                window.paint_quad(fill(around, color).corner_radii(px(radius)));
            };
            // The commit checked out is a ring, and so is what isn't committed.
            circle(if ring { DOT + 1. } else { DOT }, color(lane));
            if ring {
                circle(DOT - 1., background);
            }
        },
    )
    .flex_none()
    .h_full()
    .w(px({
        #[expect(clippy::cast_precision_loss, reason = "at most 10 lanes")]
        let columns = look.lanes as f32;
        columns * LANE
    }))
}

impl Render for RepoGraph {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.fetch_due(window, cx);
        let width = f32::from(graph_width(window, cx));
        let narrow = width < NARROW;
        let lanes = self.width.min(if narrow { 5 } else { 10 });
        #[expect(clippy::cast_precision_loss, reason = "at most 10 lanes")]
        let room = width - lanes as f32 * LANE;
        let theme = cx.theme();
        let look = Look {
            narrow,
            author: room >= WITH_AUTHOR,
            id: room >= WITH_ID,
            lanes,
            colors: [theme.chart_1, theme.chart_2, theme.chart_3, theme.chart_4, theme.chart_5],
            background: theme.background,
            marked: self.marked(cx),
            head: self.refs(cx).and_then(|refs| refs.head.commit.clone()),
            uncommitted: self.lead > 0,
        };
        let lead = self.lead;
        let failed = self.request.read(cx).get().as_ref().and_then(|request| request.failed.clone());
        let body = match &self.shown {
            _ if self.search.is_on() => self.render_found(cx),
            None => {
                let text = failed
                    .map_or_else(|| "Reading…".to_owned(), |failed| format!("Couldn't read the commits: {failed}"));
                div()
                    .id("graph-state")
                    .role(gpui::Role::Status)
                    .aria_label(SharedString::from(text.clone()))
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_4()
                    .text(Text::Sm, cx)
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(text))
                    .into_any_element()
            }
            Some(graph) if graph.commits + lead == 0 => div()
                .id("graph-state")
                .role(gpui::Role::Status)
                .aria_label("No commits yet")
                .size_full()
                .child(empty_state(IconName::GitCommitVertical, "No commits yet", "Commits show here.", None, cx))
                .into_any_element(),
            Some(graph) => {
                let ended = usize::from(graph.more && graph.commits >= LIMIT);
                let rows = lead + graph.commits + ended;
                uniform_list(
                    "graph-rows",
                    rows,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        // The list measures its first row each frame, wherever it's scrolled to.
                        if range != (0..1) || rows == 1 {
                            this.showing(&(range.start.saturating_sub(lead)..range.end.saturating_sub(lead)), cx);
                        }
                        let row = |index: usize| match index.checked_sub(lead) {
                            Some(commit) => this.render_row(commit, &look, cx),
                            None => this.render_uncommitted(&look, cx),
                        };
                        range.map(row).collect()
                    }),
                )
                .track_scroll(&self.scroll)
                .size_full()
                .into_any_element()
            }
        };
        // Its own row, or where it's narrow the head's place once it's opened.
        let (head, search) = if narrow && self.search_is_open() {
            (None, self.render_search(true, window, cx))
        } else {
            (self.render_head(narrow, cx), if narrow { None } else { self.render_search(false, window, cx) })
        };
        v_flex()
            .size_full()
            .relative()
            .child(self.render_search_rest())
            .children(head)
            .children(search)
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use ar_repo::refs::{Branch, Head, Remote, RemoteBranch, Tag, Upstream};

    use super::*;

    #[test]
    fn a_branch_and_its_remote_share_a_label_where_they_agree() {
        let branch = |name: &str, commit: &str| Branch {
            name: name.into(),
            commit: commit.into(),
            time: 1,
            upstream: Upstream::None,
        };
        let there = |name: &str, commit: &str| RemoteBranch { name: name.into(), commit: commit.into(), time: 1 };
        let refs = Refs {
            head: Head { branch: Some("main".into()), commit: Some("b".into()) },
            branches: vec![branch("fix", "b"), branch("main", "b")],
            remotes: vec![Remote {
                branches: vec![there("fix", "a"), there("main", "b")],
                ..Remote::new("origin", None)
            }],
            tags: vec![Tag { name: "v1".into(), commit: "a".into() }],
            ..Refs::default()
        };
        let labels = labels(&refs, &Fetches::default(), &Links::default());
        let words = |commit: &str| labels[commit].iter().map(Label::words).collect::<Vec<_>>();
        assert_eq!(words("b"), ["Current branch main, also on origin", "Branch fix"]);
        assert_eq!(words("a"), ["Remote branch origin/fix", "Tag v1"]);
        // On no branch, what's checked out has a label of its own.
        let detached = Refs { head: Head { branch: None, commit: Some("b".into()) }, ..refs };
        assert_eq!(super::labels(&detached, &Fetches::default(), &Links::default())["b"][0].words(), "HEAD");
    }
}
