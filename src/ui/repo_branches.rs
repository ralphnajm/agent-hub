//! A repo's branches in the sidebar of Repos, beside its files: the local
//! ones with how each stands to its upstream, then each remote's, the tags,
//! the worktrees and the stashes, in sections that fold, each with the pull
//! request, ticket or thread it belongs to (`ui::repo_links`). Picking one goes to
//! its commit in the graph (`ui::repo_graph`). It shows what the git connector
//! read (`ar_store::git_refs`).

use std::path::Path;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::board::Rail;
use super::repo_links::{Link, Links, link, more};
use super::sidebar::chevron;
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_repo::refs::{Refs, RemoteBranch, Upstream};
use ar_store::git_fetch::Fetches;
use ar_store::ui_state::SidebarGroup;

/// How many rows of a section show at first, and how many Show more adds.
pub(super) const LISTED: usize = 100;
pub(super) const MORE: usize = 500;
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
    /// What its fold is kept by.
    key: String,
    title: String,
    /// Open until the user folds it.
    open: bool,
    items: Vec<Item>,
    /// How many aren't in the store, being too many.
    more: usize,
}

fn sections(repo: &Path, refs: &Refs, fetches: &Fetches, links: &Links) -> Vec<Section> {
    let counted = |title: &str, count: usize| format!("{title} ({count})");
    let local = refs.branches.iter().map(|branch| Item {
        upstream: Some(branch.upstream.clone()),
        current: refs.head.branch.as_ref() == Some(&branch.name),
        links: links.branch(&branch.name),
        ..Item::new(IconName::GitBranch, &branch.name, &branch.commit)
    });
    let mut sections = vec![Section {
        key: "local".into(),
        title: "Local".into(),
        open: true,
        items: local.collect(),
        more: refs.more_branches,
    }];
    for remote in &refs.remotes {
        let (gone, there): (Vec<_>, Vec<_>) =
            remote.branches.iter().partition(|branch| fetches.is_gone(&remote.name, branch));
        let item = |branch: &RemoteBranch| Item {
            links: links.branch(&branch.name),
            ..Item::new(IconName::Globe, &branch.name, &branch.commit)
        };
        sections.push(Section {
            key: format!("remote:{}", remote.name),
            title: counted(&remote.name, there.len() + remote.more),
            open: false,
            items: there.into_iter().map(item).collect(),
            more: remote.more,
        });
        if !gone.is_empty() {
            sections.push(Section {
                key: format!("gone:{}", remote.name),
                title: counted(&format!("No longer on {}", remote.name), gone.len()),
                open: false,
                items: gone.into_iter().map(item).collect(),
                more: 0,
            });
        }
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
    let folded = [
        ("tags", "Tags", tags.collect::<Vec<_>>(), refs.more_tags),
        ("worktrees", "Worktrees", worktrees.collect(), 0),
        ("stashes", "Stashes", stashes.collect(), 0),
    ];
    let folded = folded.into_iter().filter(|(_, _, items, _)| !items.is_empty());
    sections.extend(folded.map(|(key, title, items, more)| Section {
        key: key.to_owned(),
        title: counted(title, items.len() + more),
        open: false,
        items,
        more,
    }));
    sections
}

impl WorkspaceView {
    /// Whether the sidebar shows `repo`'s branches under its row, rather than its files.
    pub(super) fn shows_branches(&self, repo: &Path) -> bool {
        self.sidebar.repo_views.get(repo).is_some_and(|view| view.branches)
    }

    /// Whether the sidebar lists a repo's branches now.
    pub(super) fn branches_listed(&self) -> bool {
        self.rail() == Rail::Repos
            && self.sidebar_visible()
            && self.sidebar.expanded.iter().any(|group| match group {
                SidebarGroup::Repo(repo) => self.shows_branches(repo),
                _ => false,
            })
    }

    fn list_branches(&mut self, repo: &Path, branches: bool, cx: &mut Context<Self>) {
        self.sidebar.repo_views.entry(repo.to_path_buf()).or_default().branches = branches;
        cx.notify();
    }

    fn fold_section(&mut self, repo: &Path, key: &str, cx: &mut Context<Self>) {
        let folds = &mut self.sidebar.repo_views.entry(repo.to_path_buf()).or_default().toggled;
        if !folds.remove(key) {
            folds.insert(key.to_owned());
        }
        cx.notify();
    }

    /// The tabs under an open repo's row: its files, or its branches.
    pub(super) fn render_repo_lists(&self, index: usize, repo: &Path, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let branches = self.shows_branches(repo);
        let name = super::sidebar::path_name(repo);
        let tabs = [("Files", IconName::FolderTree, false), ("Branches", IconName::GitBranch, true)];
        let tabs = tabs.map(|(label, glyph, lists_branches)| {
            let selected = branches == lists_branches;
            let repo = repo.to_path_buf();
            h_flex()
                .id(label)
                .role(gpui::Role::Tab)
                .aria_label(SharedString::from(format!("{label} of {name}")))
                .aria_selected(selected)
                .flex_auto()
                .min_w_0()
                .h_7()
                .px_1()
                .gap_1p5()
                .justify_center()
                .rounded_md()
                .tab_index(0)
                .cursor_pointer()
                .text(Text::Sm, cx)
                .text_color(if selected { theme.foreground } else { theme.muted_foreground })
                .when(selected, |tab| tab.bg(theme.accent))
                .hover(|tab| tab.bg(theme.accent))
                .on_click(cx.listener(move |this, _, _, cx| this.list_branches(&repo, lists_branches, cx)))
                .child(icon(glyph, IconSize::Sm))
                .child(div().min_w_0().truncate().child(label))
        });
        h_flex().id(("repo-lists", index)).px_2().py_0p5().gap_1().children(tabs).into_any_element()
    }

    /// `repo`'s branches, remotes, tags, worktrees and stashes.
    pub(super) fn render_repo_branches(&self, repo: &Path, cx: &mut Context<Self>) -> AnyElement {
        let Some(graph) = self.repo_graphs.get(repo).cloned() else { return div().into_any_element() };
        let followed = graph.read(cx);
        let sections =
            followed.refs(cx).map_or_default(|refs| sections(repo, refs, followed.fetches(cx), followed.links()));
        let theme = cx.theme().clone();
        let toggled = self.sidebar.repo_views.get(repo).map_or_default(|view| view.toggled.clone());
        let mut list = v_flex().mx_1().text(Text::Sm, cx);
        for section in sections {
            let open = section.open != toggled.contains(&section.key);
            let (at, key) = (repo.to_path_buf(), section.key.clone());
            let title = SharedString::from(section.title);
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("refs-{}", section.key)))
                    .role(gpui::Role::Button)
                    .aria_label(title.clone())
                    .aria_expanded(open)
                    .h_7()
                    .pl_4()
                    .pr_2()
                    .gap_1p5()
                    .rounded_md()
                    .tab_index(0)
                    .cursor_pointer()
                    .text_color(theme.muted_foreground)
                    .hover(|style| style.bg(theme.sidebar_accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.fold_section(&at, &key, cx)))
                    .child(icon(chevron(open), IconSize::Sm))
                    .child(div().min_w_0().truncate().child(title)),
            );
            if !open {
                continue;
            }
            if section.items.is_empty() {
                list = list.child(
                    div().h_7().pl_10().text_color(theme.muted_foreground).child("No branches").into_any_element(),
                );
            }
            let shown = graph.read(cx).listed(&section.key);
            let left = section.items.len().saturating_sub(shown);
            for (index, item) in section.items.iter().take(shown).enumerate() {
                let id = SharedString::from(format!("ref-{}-{index}", section.key));
                list = list.child(Self::render_ref(id, repo, item, cx));
            }
            if left > 0 {
                let (label, more) = if left <= MORE && section.more == 0 {
                    ("Show all".to_owned(), graph.clone())
                } else {
                    (format!("Show {} more", left.min(MORE)), graph.clone())
                };
                let key = section.key.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("more-{}", section.key)))
                        .role(gpui::Role::Button)
                        .aria_label(SharedString::from(label.clone()))
                        .h_7()
                        .pl_10()
                        .flex()
                        .items_center()
                        .rounded_md()
                        .tab_index(0)
                        .cursor_pointer()
                        .text_color(theme.muted_foreground)
                        .hover(|style| style.bg(theme.sidebar_accent))
                        .on_click(move |_, _, cx| more.update(cx, |graph, cx| graph.list_more(&key, cx)))
                        .child(SharedString::from(label)),
                );
            } else if section.more > 0 {
                list = list.child(
                    div()
                        .h_7()
                        .pl_10()
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(format!("{} more aren't listed", section.more))),
                );
            }
        }
        list.into_any_element()
    }

    fn render_ref(id: SharedString, repo: &Path, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let words = SharedString::from(item.words());
        let (at, commit, made_on) = (repo.to_path_buf(), item.commit.clone(), item.at.clone());
        let quiet = |text: String| {
            div()
                .min_w_0()
                .truncate()
                .text(Text::Xs, cx)
                .text_color(theme.muted_foreground)
                .child(SharedString::from(text))
        };
        let first = item.links.first().map(|first| link(SharedString::from(format!("{id}-link")), first, true, cx));
        let more = more(SharedString::from(format!("{id}-more")), &item.links, cx);
        // What it belongs to says more than that it's an agent's, or that it was never pushed.
        let linked = first.is_some();
        let upstream = item.upstream.as_ref().filter(|upstream| !(linked && **upstream == Upstream::None));
        h_flex()
            .id(id)
            .role(gpui::Role::ListItem)
            .aria_label(words.clone())
            .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
            .h_7()
            .pl_8()
            .pr_2()
            .gap_1p5()
            .rounded_md()
            .tab_index(0)
            .cursor_pointer()
            .hover(|style| style.bg(theme.sidebar_accent))
            .on_click(cx.listener(move |this, _, _, cx| this.go_to_commit(&at, commit.clone(), made_on.clone(), cx)))
            .child(icon(item.glyph, IconSize::Sm).text_color(if item.current {
                theme.primary
            } else {
                theme.muted_foreground
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(if linked { 24. } else { 48. }))
                    .truncate()
                    .when(item.current, |name| name.font_weight(FontWeight::SEMIBOLD))
                    .child(SharedString::from(item.name.clone())),
            )
            .children(item.detail.clone().filter(|_| item.tag.is_none()).map(quiet))
            .children(item.tag.filter(|_| !linked).map(|tag| quiet(tag.to_owned())))
            .children(first)
            .children(more)
            .children(upstream.map(|upstream| upstream_mark(upstream, cx)))
            .into_any_element()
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
