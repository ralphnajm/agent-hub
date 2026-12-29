//! The branch dropdown in Repos' header, beside the repo's name: a button with
//! the branch checked out, over a searchable list of the local branches with
//! how each stands to its upstream, then each remote's, the tags, the
//! worktrees and the stashes, each with the pull request, ticket or thread it
//! belongs to (`ui::repo_links`). Picking one goes to its commit in the graph
//! (`ui::repo_graph`) and checks nothing out. It shows what the git connector
//! read (`ar_store::git_refs`).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _, Task,
    WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Escape;
use gpui_component::list::{List, ListDelegate, ListItem, ListState};
use gpui_component::popover::Popover;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, IndexPath, h_flex};

use super::board::Rail;
use super::repo_graph::RepoGraph;
use super::repo_links::{Link, Links, link, more};
use super::sidebar::matches_query;
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_repo::refs::{Refs, RemoteBranch, Upstream};
use ar_store::git_fetch::Fetches;

/// How many of what a row belongs to its words name.
pub(super) const NAMED: usize = 5;

/// How a branch stands to its upstream, in words.
pub(super) fn upstream_words(upstream: &Upstream) -> String {
    match upstream {
        Upstream::None => "no upstream".to_owned(),
        Upstream::Gone { name } => format!("{name} is gone"),
        Upstream::Tracking { name, ahead: 0, behind: 0 } => format!("up to date with {name}"),
        Upstream::Tracking { name, ahead, behind: 0 } => format!("{ahead} ahead of {name}"),
        Upstream::Tracking { name, ahead: 0, behind } => format!("{behind} behind {name}"),
        Upstream::Tracking { name, ahead, behind } => format!("{ahead} ahead, {behind} behind {name}"),
    }
}

/// How a branch stands to its upstream, at a glance; nothing where they agree.
pub(super) fn upstream_mark(upstream: &Upstream, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let line = h_flex().min_w_0().gap_1().text(Text::Xs, cx).text_color(theme.muted_foreground);
    let count = |glyph, count: usize| {
        (count > 0).then(|| h_flex().flex_none().child(icon(glyph, IconSize::Sm)).child(count.to_string()))
    };
    match upstream {
        Upstream::None => line.child(div().truncate().child("no upstream")),
        Upstream::Gone { .. } => line.text_color(theme.warning).child("gone"),
        Upstream::Tracking { ahead, behind, .. } => {
            line.flex_none().children(count(IconName::ArrowUp, *ahead)).children(count(IconName::ArrowDown, *behind))
        }
    }
    .into_any_element()
}

/// A row of the list.
struct Item {
    name: String,
    /// What else there is to say of it, after its name.
    detail: Option<String>,
    /// Shown at its end.
    tag: Option<&'static str>,
    upstream: Option<Upstream>,
    glyph: IconName,
    /// The branch checked out here.
    current: bool,
    /// The commit it's on, and for a stash the one it was made on.
    commit: Option<String>,
    at: Option<String>,
    /// What it belongs to.
    links: Rc<[Link]>,
}

impl Item {
    fn new(glyph: IconName, name: &str, commit: &str) -> Self {
        Self {
            name: name.to_owned(),
            detail: None,
            tag: None,
            upstream: None,
            glyph,
            current: false,
            commit: Some(commit.to_owned()),
            at: None,
            links: Rc::default(),
        }
    }

    fn words(&self) -> String {
        let upstream = self.upstream.as_ref().map(upstream_words);
        let parts = [Some(self.name.clone()), self.detail.clone(), self.tag.map(str::to_owned), upstream];
        let links = self.links.iter().take(NAMED).map(Link::words);
        parts.into_iter().flatten().chain(links).collect::<Vec<_>>().join(" · ")
    }
}

struct Section {
    title: String,
    /// The remote its branches are on, whose name people write before theirs.
    remote: Option<String>,
    items: Vec<Item>,
    /// How many aren't in the store, being too many.
    more: usize,
}

impl Section {
    fn new(title: impl Into<String>, items: Vec<Item>, more: usize) -> Self {
        Self { title: title.into(), remote: None, items, more }
    }

    /// Whether `item`, one of its own, is what `query` looks for: by its name, its folder or what it belongs to.
    fn finds(&self, item: &Item, query: &str) -> bool {
        let on_remote = self.remote.as_ref().map(|remote| format!("{remote}/{}", item.name));
        let own = [Some(&item.name), item.detail.as_ref(), on_remote.as_ref()].into_iter().flatten();
        let fields: Vec<&str> = own.map(String::as_str).chain(item.links.iter().map(Link::name)).collect();
        matches_query(query, &fields)
    }
}

/// Everything a repo's history can be entered by: its local branches, the one checked out first,
/// each remote's, its tags, worktrees and stashes.
fn sections(repo: &Path, refs: &Refs, fetches: &Fetches, links: &Links) -> Vec<Section> {
    let mut local: Vec<Item> = refs
        .branches
        .iter()
        .map(|branch| Item {
            upstream: Some(branch.upstream.clone()),
            current: refs.head.branch.as_ref() == Some(&branch.name),
            links: links.branch(&branch.name),
            ..Item::new(IconName::GitBranch, &branch.name, &branch.commit)
        })
        .collect();
    local.sort_by_key(|item| !item.current);
    let mut sections = vec![Section::new("Local", local, refs.more_branches)];
    for remote in &refs.remotes {
        let (gone, there): (Vec<_>, Vec<_>) =
            remote.branches.iter().partition(|branch| fetches.is_gone(&remote.name, branch));
        let item = |branch: &RemoteBranch| Item {
            links: links.branch(&branch.name),
            ..Item::new(IconName::Globe, &branch.name, &branch.commit)
        };
        let on_remote = |title: String, branches: Vec<&RemoteBranch>, more| Section {
            remote: Some(remote.name.clone()),
            ..Section::new(title, branches.into_iter().map(item).collect(), more)
        };
        sections.push(on_remote(remote.name.clone(), there, remote.more));
        sections.push(on_remote(format!("No longer on {}", remote.name), gone, 0));
    }
    let tags = refs.tags.iter().map(|tag| Item::new(IconName::Tag, &tag.name, &tag.commit));
    let worktrees = refs.worktrees.iter().map(|worktree| {
        let inside = worktree.folder.strip_prefix(repo).ok().filter(|_| !worktree.main);
        let shown = inside.unwrap_or(&worktree.folder).display().to_string();
        let tag = if worktree.main {
            Some("Main checkout")
        } else if worktree.agent {
            Some("Agent")
        } else {
            None
        };
        Item {
            detail: Some(shown),
            tag,
            commit: worktree.commit.clone(),
            links: links.worktree(&worktree.folder),
            ..Item::new(IconName::Folder, worktree.branch.as_deref().unwrap_or("Detached"), "")
        }
    });
    let stashes = refs.stashes.iter().map(|stash| Item {
        at: Some(stash.parent.clone()),
        ..Item::new(IconName::Archive, &stash.subject, &stash.commit)
    });
    sections.push(Section::new("Tags", tags.collect(), refs.more_tags));
    sections.push(Section::new("Worktrees", worktrees.collect(), 0));
    sections.push(Section::new("Stashes", stashes.collect(), 0));
    sections.retain(|section| !section.items.is_empty());
    sections
}

/// What the dropdown is on: the branch checked out, or the short id of the commit where that's none.
#[derive(Debug, PartialEq, Eq)]
struct CheckedOut {
    name: String,
    detached: bool,
}

impl CheckedOut {
    /// As the refs say, or until they were read, on the `branch` its folder is on.
    fn of(refs: Option<&Refs>, branch: Option<&str>) -> Option<Self> {
        let on = |name: &str, detached| Self { name: name.to_owned(), detached };
        let Some(refs) = refs else { return branch.map(|branch| on(branch, false)) };
        match (&refs.head.branch, &refs.head.commit) {
            (Some(branch), _) => Some(on(branch, false)),
            (None, Some(commit)) => Some(on(commit.get(..7).unwrap_or(commit), true)),
            (None, None) => None,
        }
    }

    fn words(&self) -> String {
        if self.detached { format!("Detached at {}", self.name) } else { self.name.clone() }
    }
}

/// The dropdown's list while it's open.
pub(super) type PickerList = ListState<BranchPicker>;

pub(super) struct BranchPicker {
    view: WeakEntity<WorkspaceView>,
    repo: PathBuf,
    all: Vec<Section>,
    query: String,
    /// The sections with a match for the query, and which of their rows match.
    found: Vec<(usize, Vec<usize>)>,
    selected: Option<IndexPath>,
}

impl BranchPicker {
    fn search(&mut self) {
        let matching = |section: &Section| -> Vec<usize> {
            let items = section.items.iter().enumerate();
            items.filter(|(_, item)| section.finds(item, &self.query)).map(|(index, _)| index).collect()
        };
        let found = self.all.iter().map(matching).enumerate();
        self.found = found.filter(|(_, items)| !items.is_empty()).collect();
    }

    fn item(&self, ix: IndexPath) -> Option<&Item> {
        let (section, items) = self.found.get(ix.section)?;
        self.all[*section].items.get(*items.get(ix.row)?)
    }

    /// Takes what `graph` knows now. Once there are rows, only what they say changes: none comes, goes
    /// or moves under the pointer until it's opened again.
    fn follow(&mut self, graph: &RepoGraph, cx: &App) -> bool {
        let Some(refs) = graph.refs(cx) else { return false };
        let now = sections(&self.repo, refs, graph.fetches(cx), graph.links());
        let rows = |sections: &[Section]| -> Vec<(String, Option<String>)> {
            let items = sections.iter().flat_map(|section| &section.items);
            items.map(|item| (item.name.clone(), item.detail.clone())).collect()
        };
        if !self.all.is_empty() && rows(&self.all) != rows(&now) {
            return false;
        }
        self.all = now;
        self.search();
        true
    }

    fn first(&self) -> Option<IndexPath> {
        (!self.found.is_empty()).then(IndexPath::default)
    }
}

impl ListDelegate for BranchPicker {
    type Item = ListItem;

    fn perform_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<PickerList>) -> Task<()> {
        self.query = query.to_lowercase();
        self.search();
        // The list would select by the rows it had before.
        cx.defer_in(window, |list, window, cx| {
            let first = list.delegate().first();
            list.set_selected_index(first, window, cx);
            cx.notify();
        });
        Task::ready(())
    }

    fn sections_count(&self, _: &App) -> usize {
        self.found.len()
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        self.found.get(section).map_or(0, |(_, items)| items.len())
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _: &mut Window,
        cx: &mut Context<PickerList>,
    ) -> Option<impl IntoElement> {
        let (index, items) = self.found.get(section)?;
        let section = &self.all[*index];
        let title = SharedString::from(format!("{} ({})", section.title, items.len()));
        let more = (section.more > 0).then(|| format!("{} more aren't listed", section.more));
        Some(
            h_flex()
                .id(("refs", *index))
                .role(Role::Heading)
                .aria_label(title.clone())
                .h_7()
                .px_3()
                .gap_2()
                .text(Text::Xs, cx)
                .text_color(cx.theme().muted_foreground)
                .child(div().flex_1().min_w_0().truncate().child(title))
                .children(more.map(|more| div().flex_none().child(more))),
        )
    }

    fn render_item(&mut self, ix: IndexPath, _: &mut Window, cx: &mut Context<PickerList>) -> Option<ListItem> {
        let item = self.item(ix)?;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let quiet = |text: String| {
            div().min_w_0().truncate().text(Text::Xs, cx).text_color(muted).child(SharedString::from(text))
        };
        let id = |what: &str| SharedString::from(format!("ref-{}-{}-{what}", ix.section, ix.row));
        // The keys are the list's, so Tab doesn't go through every row's links.
        let first = item.links.first().map(|first| link(id("link"), first, true, cx).text_color(muted).tab_stop(false));
        // What it belongs to says more than that it's an agent's, or that it was never pushed.
        let linked = first.is_some();
        let upstream = item.upstream.as_ref().filter(|upstream| !(linked && **upstream == Upstream::None));
        let words = SharedString::from(item.words());
        Some(
            ListItem::new(id("row"))
                .role(Role::Group)
                .rounded(theme.radius)
                .accessibility_label(words.clone())
                .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
                .child(
                    h_flex()
                        .h_5()
                        .gap_2()
                        .text(Text::Sm, cx)
                        .child(icon(item.glyph, IconSize::Sm).flex_none().text_color(if item.current {
                            theme.primary
                        } else {
                            muted
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(96.))
                                .truncate()
                                .when(item.current, |name| name.font_weight(FontWeight::SEMIBOLD))
                                .child(SharedString::from(item.name.clone())),
                        )
                        .children(item.detail.clone().filter(|_| item.tag.is_none()).map(quiet))
                        .children(item.tag.filter(|_| !linked).map(|tag| quiet(tag.to_owned())))
                        .children(first)
                        .children(more(id("more"), &item.links, cx))
                        .children(upstream.map(|upstream| upstream_mark(upstream, cx)))
                        .when(item.current, |row| row.child(icon(IconName::Check, IconSize::Sm).flex_none())),
                ),
        )
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<PickerList>) -> impl IntoElement {
        let message = if self.query.is_empty() { "No branches" } else { "No matching branches" };
        div()
            .id("branch-picker-empty")
            .role(Role::Status)
            .aria_label(message)
            .p_3()
            .text(Text::Sm, cx)
            .text_color(cx.theme().muted_foreground)
            .child(message)
    }

    fn set_selected_index(&mut self, ix: Option<IndexPath>, _: &mut Window, _: &mut Context<PickerList>) {
        self.selected = ix;
    }

    fn confirm(&mut self, _: bool, _: &mut Window, cx: &mut Context<PickerList>) {
        let Some(item) = self.selected.and_then(|ix| self.item(ix)) else { return };
        let (commit, at) = (item.commit.clone(), item.at.clone());
        let _ = self.view.update(cx, |view, cx| {
            view.branch_picker = None;
            view.go_to_commit(&self.repo, commit, at, cx);
        });
    }
}

impl WorkspaceView {
    /// The branch checked out in `repo`, with the dropdown of everything its history can be entered by,
    /// and beside it how that branch stands to its upstream; nothing outside Git.
    pub(super) fn render_branch_picker(&self, repo: &Path, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        if self.outside_git(repo, cx) {
            return None;
        }
        let refs = self.repo_graphs.get(repo).and_then(|graph| graph.read(cx).refs(cx));
        let branch = self.folders.get(repo).and_then(|folder| folder.read(cx).info.branch.as_deref());
        let on = CheckedOut::of(refs, branch)?;
        let words = on.words();
        let own = refs.and_then(|refs| refs.branches.iter().find(|branch| !on.detached && branch.name == on.name));
        let stands = own.map(|branch| upstream_words(&branch.upstream));
        let mark = own.map(|branch| upstream_mark(&branch.upstream, cx));
        let muted = cx.theme().muted_foreground;
        let glyph = if on.detached { IconName::GitCommitVertical } else { IconName::GitBranch };
        let button = Button::new("branch-picker-button")
            .ghost()
            .h_7()
            .min_w_0()
            .max_w(px(320.))
            .px_2()
            .flex_shrink_1()
            .accessibility_label(format!("Branches: {words}"))
            .tooltip(words.clone())
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .text(Text::Sm, cx)
                    .child(icon(glyph, IconSize::Sm).flex_none().text_color(muted))
                    .child(div().min_w_0().truncate().child(SharedString::from(on.name)))
                    .child(icon(IconName::ChevronDown, IconSize::Sm).flex_none().text_color(muted)),
            );
        let list = self.branch_picker.as_ref().filter(|(of, _)| of == repo).map(|(_, list)| list.clone());
        let (view, of) = (cx.weak_entity(), repo.to_path_buf());
        let dropdown =
            Popover::new("branch-picker")
                .anchor(Anchor::TopLeft)
                .open(list.is_some())
                .p_1()
                .trigger_style(StyleRefinement::default().min_w_0().flex_shrink_1())
                .trigger(button)
                .on_open_change(move |open, window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.branch_picker = open.then(|| (of.clone(), view.open_branch_picker(&of, window, cx)));
                        cx.notify();
                    });
                })
                .content(move |_, _, cx| {
                    let popover = cx.weak_entity();
                    div()
                        .id("branch-picker-content")
                        .capture_action(move |_: &Escape, window, cx| {
                            let _ = popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                            cx.stop_propagation();
                        })
                        .children(list.as_ref().map(|list| {
                            List::new(list).w(px(400.)).max_h(px(400.)).search_placeholder("Search branches")
                        }))
                });
        // Its place is kept, so nothing beside it moves as the refs are read or a fetch ends.
        let state =
            div().id("branch-state").flex_none().min_w(px(88.)).children(mark).when_some(stands, |state, stands| {
                let full = SharedString::from(format!("{words} · {stands}"));
                state
                    .role(Role::Label)
                    .aria_value(full.clone())
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
            });
        Some(vec![dropdown.into_any_element(), state.into_any_element()])
    }

    fn open_branch_picker(&mut self, repo: &Path, window: &mut Window, cx: &mut Context<Self>) -> Entity<PickerList> {
        let graph = self.repo_graph(repo, cx);
        self.follow_links(repo, cx);
        let mut picker = BranchPicker {
            view: cx.weak_entity(),
            repo: repo.to_path_buf(),
            all: Vec::new(),
            query: String::new(),
            found: Vec::new(),
            selected: None,
        };
        picker.follow(graph.read(cx), cx);
        let list = cx.new(|cx| {
            cx.observe_in(&graph, window, |list: &mut PickerList, graph, window, cx| {
                let unread = list.delegate().all.is_empty();
                if list.delegate_mut().follow(graph.read(cx), cx) {
                    if unread {
                        let first = list.delegate().first();
                        list.set_selected_index(first, window, cx);
                    }
                    cx.notify();
                }
            })
            .detach();
            ListState::new(picker, window, cx).searchable(true)
        });
        let (view, opened) = (cx.weak_entity(), list.clone());
        window.defer(cx, move |window, cx| {
            let still = |view: &Self| view.branch_picker.as_ref().is_some_and(|(_, list)| *list == opened);
            if view.upgrade().is_some_and(|view| still(view.read(cx))) {
                opened.update(cx, |list, cx| {
                    list.focus(window, cx);
                    let first = list.delegate().first();
                    list.set_selected_index(first, window, cx);
                });
            }
        });
        list
    }

    /// Closes the dropdown once its repo isn't what shows.
    pub(super) fn follow_branch_picker(&mut self) {
        let page =
            self.sidebar.repo_page.as_ref().filter(|_| self.rail() == Rail::Repos && self.review_screen.is_none());
        let shown = page.map(|page| page.repo.clone());
        if self.branch_picker.as_ref().is_some_and(|(repo, _)| shown.as_ref() != Some(repo)) {
            self.branch_picker = None;
        }
    }

    /// Goes to `commit` in `repo`'s graph, and shows it in the panel; for a stash, to `at`,
    /// the commit it was made on.
    fn go_to_commit(&mut self, repo: &Path, commit: Option<String>, at: Option<String>, cx: &mut Context<Self>) {
        self.open_repo_graph(repo, cx);
        // A worktree before its first commit is on none.
        let Some(commit) = commit else { return };
        super::resize_handle::show_pane(ar_store::ui_state::Pane::RepoHistory);
        self.repo_graph(repo, cx).update(cx, |graph, cx| graph.go(commit, at, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::hover_card::Target;
    use ar_repo::refs::{Branch, Head, Remote, Tag};

    fn found(picker: &mut BranchPicker, query: &str) -> Vec<String> {
        picker.query = query.to_owned();
        picker.search();
        let rows = picker.found.iter().flat_map(|(section, items)| items.iter().map(move |item| (*section, *item)));
        rows.map(|(section, item)| format!("{}: {}", picker.all[section].title, picker.all[section].items[item].name))
            .collect()
    }

    #[test]
    fn the_search_goes_through_every_section_by_name_and_key() {
        let branch = |name: &str| Branch { name: name.into(), commit: "a".into(), time: 1, upstream: Upstream::None };
        let there = |name: &str| RemoteBranch { name: name.into(), commit: "a".into(), time: 1 };
        let mut branches: Vec<Branch> = (0..300).map(|n| branch(&format!("feature-{n:03}"))).collect();
        branches.push(branch("main"));
        let refs = Refs {
            head: Head { branch: Some("main".into()), commit: Some("a".into()) },
            branches,
            remotes: vec![Remote {
                branches: vec![there("feature-250"), there("main")],
                ..Remote::new("origin", None)
            }],
            tags: vec![Tag { name: "Main-1.0".into(), commit: "a".into() }],
            ..Refs::default()
        };
        let mut all = sections(Path::new("/work/demo"), &refs, &Fetches::default(), &Links::default());
        assert!(all[0].items[0].current, "the branch checked out is on top");
        let of_ticket = Link {
            target: Target::Ticket(ar_tasks::TaskId(12)),
            key: Some("AH-12".into()),
            title: "Sign in".into(),
            open: true,
        };
        all[0].items[280].links = Rc::from([of_ticket]);
        let mut picker = BranchPicker {
            view: WeakEntity::new_invalid(),
            repo: "/work/demo".into(),
            all,
            query: String::new(),
            found: Vec::new(),
            selected: None,
        };
        assert_eq!(found(&mut picker, "").len(), 304);
        assert_eq!(found(&mut picker, "250"), ["Local: feature-250", "origin: feature-250"]);
        assert_eq!(found(&mut picker, "main"), ["Local: main", "origin: main", "Tags: Main-1.0"]);
        assert_eq!(found(&mut picker, "origin/main"), ["origin: main"]);
        assert_eq!(found(&mut picker, "ah-12"), ["Local: feature-279"]);
        assert_eq!(found(&mut picker, "zzz"), [""; 0]);
        assert_eq!(picker.first(), None);
    }

    #[test]
    fn the_button_names_the_branch_or_the_commit_checked_out() {
        let refs = |branch: Option<&str>, commit: Option<&str>| Refs {
            head: Head { branch: branch.map(str::to_owned), commit: commit.map(str::to_owned) },
            ..Refs::default()
        };
        let words = |refs: Option<&Refs>, branch| CheckedOut::of(refs, branch).map(|on| on.words());
        assert_eq!(words(None, Some("main")).as_deref(), Some("main"), "before the refs are read");
        assert_eq!(words(None, None), None);
        assert_eq!(words(Some(&refs(Some("fix"), None)), Some("main")).as_deref(), Some("fix"));
        let detached = refs(None, Some("0123456789abcdef"));
        assert_eq!(words(Some(&detached), None).as_deref(), Some("Detached at 0123456"));
    }

    #[test]
    fn a_branchs_state_reads_in_words() {
        let tracking = |ahead, behind| Upstream::Tracking { name: "origin/main".into(), ahead, behind };
        for (upstream, words) in [
            (Upstream::None, "no upstream"),
            (Upstream::Gone { name: "origin/main".into() }, "origin/main is gone"),
            (tracking(0, 0), "up to date with origin/main"),
            (tracking(2, 0), "2 ahead of origin/main"),
            (tracking(0, 1), "1 behind origin/main"),
            (tracking(2, 1), "2 ahead, 1 behind origin/main"),
        ] {
            assert_eq!(upstream_words(&upstream), words);
        }
    }
}
