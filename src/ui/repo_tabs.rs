//! The tabs of Repos' main area: the repo's commit graph, always the first,
//! then the files opened from a repo's tree, and the
//! diffs of what a commit changed in a file ("repos.rs @ 1a2b3c4") or what
//! isn't committed of one ("repos.rs · Staged"), left to
//! right with the one showing highlighted. They're kept per repo in the
//! sidebar's state, so they come back with the app. The panel
//! beside them shows the commit (or the uncommitted changes) picked in the graph, or the history of the
//! file open.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::ContextMenuExt as _;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use super::board::Rail;
use super::empty::empty_state;
use super::files::{history_button, history_item, split_path};
use super::icons::{IconName, icon};
use super::repo_commit::{CommitEvent, RepoCommit};
use super::repo_diff::{DiffOf, RepoDiff};
use super::repo_graph::RepoGraph;
use super::repo_history::{HistoryEvent, RepoHistory};
use super::repo_settings::RepoSettingsView;
use super::repo_working::{RepoWorking, Showing, WorkingEvent, area_name};
use super::resize_handle::{Split, pane_visible, show_pane, workspace_width};
use super::sidebar::path_name;
use super::sizes::{IconSize, SizeExt as _, Text};
use super::workspace::WorkspaceView;
use ar_data::app_usage::How;
use ar_store::ui_state::{Pane, RepoPage, RepoTab, RepoTabs};

/// What a tab says: a file's name, or the file's name and the commit's short id.
fn label(tab: &RepoTab) -> String {
    match tab {
        RepoTab::File { path } => split_path(path).1,
        RepoTab::Commit { commit, path, .. } => {
            format!("{} @ {}", split_path(path).1, commit.get(..7).unwrap_or(commit))
        }
        RepoTab::Working { area, path } => format!("{} · {}", split_path(path).1, area_name(*area)),
        RepoTab::Settings => "Settings".to_owned(),
    }
}

/// How wide a repo's graph is, with the panel beside it while that shows.
pub(super) fn graph_width(window: &Window, cx: &App) -> Pixels {
    let available = workspace_width(window, cx);
    if !pane_visible(Pane::RepoHistory) {
        return available;
    }
    available - beside_split(window, cx).width
}

fn beside_split(window: &Window, cx: &App) -> Split {
    Split::panel(Pane::RepoHistory, px(320.), workspace_width(window, cx), window, cx)
}

impl WorkspaceView {
    fn tabs_of(&self, repo: &Path) -> RepoTabs {
        self.sidebar.repo_tabs.get(repo).cloned().unwrap_or_default()
    }

    /// The tab showing in `repo`.
    pub(super) fn active_tab(&self, repo: &Path) -> Option<RepoTab> {
        let tabs = self.sidebar.repo_tabs.get(repo)?;
        tabs.tabs.get(tabs.active?).cloned()
    }

    /// Shows `tab`, opening it after the one showing unless it's open already.
    fn show_tab(&mut self, repo: &Path, tab: RepoTab, cx: &mut Context<Self>) {
        let tabs = self.sidebar.repo_tabs.entry(repo.to_path_buf()).or_default();
        let index = tabs.tabs.iter().position(|open| *open == tab).unwrap_or_else(|| {
            let at = tabs.active.map_or(tabs.tabs.len(), |active| (active + 1).min(tabs.tabs.len()));
            tabs.tabs.insert(at, tab);
            at
        });
        tabs.active = Some(index);
        self.tab_shown(repo, cx);
    }

    /// Shows what the tab showing in `repo` is, the file in the viewer, and notes the file open.
    pub(super) fn tab_shown(&mut self, repo: &Path, cx: &mut Context<Self>) {
        let file = if let Some(RepoTab::File { path }) = self.active_tab(repo) {
            let panel = self.repo_panel(repo, cx);
            if panel.read(cx).open_path() != Some(path.as_str()) {
                panel.update(cx, |panel, cx| panel.reveal(path.clone(), None, cx));
            }
            Some(path)
        } else {
            if let Some(panel) = self.repo_files.get(repo).filter(|panel| panel.read(cx).has_open()) {
                panel.update(cx, super::files::FilesPanel::close);
            }
            None
        };
        self.sidebar.repo_page = Some(RepoPage { repo: repo.to_path_buf(), file });
        cx.notify();
    }

    /// Opens `path` of `repo` in a tab, or switches to its tab.
    pub(super) fn open_file_tab(&mut self, repo: &Path, path: &str, cx: &mut Context<Self>) {
        self.show_tab(repo, RepoTab::File { path: path.to_owned() }, cx);
    }

    /// Opens `repo`'s settings as a tab, or switches to it.
    pub(super) fn open_settings_tab(&mut self, repo: &Path, cx: &mut Context<Self>) {
        self.show_tab(repo, RepoTab::Settings, cx);
    }

    /// Opens what `commit` changed in `path` as a tab of its own, after the one showing.
    fn open_commit_tab(&mut self, repo: &Path, commit: &str, path: &str, cx: &mut Context<Self>) {
        let own = RepoTab::Commit { commit: commit.to_owned(), path: path.to_owned(), history: None };
        // One may have come to it through its history.
        let open = self.sidebar.repo_tabs.get(repo).and_then(|tabs| {
            let shows = |tab: &&RepoTab| matches!(tab, RepoTab::Commit { commit: at, path: of, .. } if at == commit && of == path);
            tabs.tabs.iter().find(shows).cloned()
        });
        self.show_tab(repo, open.unwrap_or(own), cx);
    }

    /// Shows what `commit`, picked in the history beside the tab showing, changed in the file, which was
    /// at `path` then: in that tab if it's a commit's, else in the one already on that history, or a new one.
    fn pick_from_history(&mut self, repo: &Path, commit: &str, path: &str, cx: &mut Context<Self>) {
        let Some(history) = self.active_tab(repo).and_then(|tab| tab.history()) else { return };
        let tabs = self.sidebar.repo_tabs.entry(repo.to_path_buf()).or_default();
        let on_it =
            |tab: &RepoTab| matches!(tab, RepoTab::Commit { .. }) && tab.history().is_some_and(|of| of == history);
        let showing = tabs.active.filter(|active| tabs.tabs.get(*active).is_some_and(on_it));
        let index = showing.or_else(|| tabs.tabs.iter().position(on_it));
        let tab = RepoTab::Commit { commit: commit.to_owned(), path: path.to_owned(), history: Some(history) };
        match index {
            Some(index) => {
                tabs.tabs[index] = tab;
                tabs.active = Some(index);
                self.tab_shown(repo, cx);
            }
            None => self.show_tab(repo, tab, cx),
        }
    }

    /// Opens the file `tab` is of with its history beside it, or `tab` itself where the file is gone.
    pub(super) fn open_file_history(&mut self, repo: &Path, tab: RepoTab, cx: &mut Context<Self>) {
        show_pane(Pane::RepoHistory);
        match tab.path().filter(|path| repo.join(path).is_file()).map(str::to_owned) {
            Some(path) => self.open_file_tab(repo, &path, cx),
            None => match tab {
                RepoTab::Commit { commit, path, history: None } => self.open_commit_tab(repo, &commit, &path, cx),
                tab => self.show_tab(repo, tab, cx),
            },
        }
    }

    /// Goes to `commit` in `repo`'s graph.
    fn show_in_graph(&mut self, repo: &Path, commit: String, cx: &mut Context<Self>) {
        self.repo_graph(repo, cx).update(cx, |graph, cx| graph.go(commit, None, cx));
        self.show_graph(repo, cx);
    }

    /// Up and Down, on a commit's diff or the history beside it, go to the commit above or below in the history.
    fn step_history(&mut self, repo: &Path, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = match event.keystroke.key.as_str() {
            "up" => -1,
            "down" => 1,
            _ => return,
        };
        if event.keystroke.modifiers.modified()
            || window.has_focused_input(cx)
            || window.has_active_dialog(cx)
            || !matches!(self.active_tab(repo), Some(RepoTab::Commit { .. }))
        {
            return;
        }
        cx.stop_propagation();
        self.repo_history(repo, cx).update(cx, |history, cx| history.step(delta, cx));
    }

    fn select_tab(&mut self, repo: &Path, index: usize, cx: &mut Context<Self>) {
        if let Some(tabs) = self.sidebar.repo_tabs.get_mut(repo).filter(|tabs| index < tabs.tabs.len()) {
            tabs.active = Some(index);
            self.tab_shown(repo, cx);
        }
    }

    /// Closes tab `index`: the one next to it shows, else the repo's graph.
    pub(super) fn close_tab(&mut self, repo: &Path, index: usize, cx: &mut Context<Self>) {
        let Some(tabs) = self.sidebar.repo_tabs.get_mut(repo).filter(|tabs| index < tabs.tabs.len()) else { return };
        tabs.tabs.remove(index);
        tabs.active = match tabs.active {
            Some(active) if active == index => (!tabs.tabs.is_empty()).then(|| index.min(tabs.tabs.len() - 1)),
            Some(active) if active > index => Some(active - 1),
            other => other,
        };
        self.tab_shown(repo, cx);
    }

    /// The graph on screen, where there's one to search.
    fn searchable_graph(&self, cx: &App) -> Option<Entity<RepoGraph>> {
        let repo = self.graph_on_screen().filter(|repo| !self.outside_git(repo, cx))?;
        self.repo_graphs.get(&repo).cloned()
    }

    /// Goes to the search of the graph on screen (Ctrl+F); false without one.
    pub(super) fn search_graph(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(graph) = self.searchable_graph(cx) else { return false };
        graph.update(cx, |graph, cx| graph.open_search(How::Shortcut, window, cx));
        true
    }

    /// Leaves the search of the graph on screen (Escape); false where there's none.
    pub(super) fn leave_graph_search(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let graph = self.searchable_graph(cx);
        graph.is_some_and(|graph| graph.update(cx, |graph, cx| graph.close_search(window, cx)))
    }

    /// Goes back from the tab showing (Escape) to the repo's graph.
    pub(super) fn back_to_graph(&mut self, cx: &mut Context<Self>) {
        if let Some(repo) = self.sidebar.repo_page.as_ref().map(|page| page.repo.clone()) {
            self.show_graph(&repo, cx);
        }
    }

    /// Shows `repo`'s graph, its tabs staying open.
    pub(super) fn show_graph(&mut self, repo: &Path, cx: &mut Context<Self>) {
        if let Some(tabs) = self.sidebar.repo_tabs.get_mut(repo) {
            tabs.active = None;
        }
        self.tab_shown(repo, cx);
    }

    /// Puts `repo`'s tabs back as they were, those of files still there; a repo
    /// saved before tabs opens the file it had open as its one tab.
    pub(super) fn restore_tabs(&mut self, repo: &Path, file: Option<String>) {
        let tabs = self.sidebar.repo_tabs.entry(repo.to_path_buf()).or_default();
        if tabs.tabs.is_empty()
            && let Some(file) = file
        {
            tabs.tabs.push(RepoTab::File { path: file });
            tabs.active = Some(0);
        }
        let active = tabs.active.and_then(|active| tabs.tabs.get(active)).cloned();
        tabs.tabs.retain(|tab| !matches!(tab, RepoTab::File { path } if !repo.join(path).is_file()));
        tabs.active = active.and_then(|active| tabs.tabs.iter().position(|tab| *tab == active));
    }

    /// The repo whose graph is on screen.
    pub(super) fn graph_on_screen(&self) -> Option<PathBuf> {
        let page = self.sidebar.repo_page.as_ref().filter(|_| self.rail() == Rail::Repos)?;
        (self.review_screen.is_none() && self.active_tab(&page.repo).is_none()).then(|| page.repo.clone())
    }

    /// Whether `repo` was found to be in no Git repository.
    pub(super) fn outside_git(&self, repo: &Path, cx: &App) -> bool {
        self.folders.get(repo).is_some_and(|folder| folder.read(cx).outside_git(cx))
    }

    /// What the panel beside the tab showing in `repo` has; nothing beside its settings,
    /// or in a folder that's in no repository.
    pub(super) fn beside_tab(&self, repo: &Path, cx: &App) -> Option<&'static str> {
        if self.outside_git(repo, cx) {
            return None;
        }
        match self.active_tab(repo) {
            None => Some("commit"),
            Some(RepoTab::File { .. } | RepoTab::Commit { .. } | RepoTab::Working { .. }) => Some("history"),
            Some(RepoTab::Settings) => None,
        }
    }

    /// Makes what the repo open in Repos shows: its graph with the commit picked, or
    /// the history of the file showing, and the diff of a commit's tab.
    pub(super) fn prepare_repo_tabs(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.sidebar.repo_page.as_ref().map(|page| page.repo.clone()) else { return };
        let active = self.active_tab(&repo);
        // The settings say where its remotes are, which the graph follows too.
        let graph = self.repo_graph(&repo, cx);
        let outside = self.outside_git(&repo, cx);
        if let Some(of) = active.as_ref().and_then(RepoTab::history).filter(|_| !outside) {
            let open = match &active {
                Some(RepoTab::Commit { commit, .. }) => Some(commit.clone()),
                _ => None,
            };
            self.repo_history(&repo, cx).update(cx, |history, cx| history.show(of, open, cx));
        } else if active.is_none() {
            let picked = graph.read(cx).picked(cx);
            let merged = picked.as_ref().map_or_default(|picked| graph.read(cx).links().merged(&picked.id));
            self.repo_commit(&repo, cx).update(cx, |commit, cx| {
                commit.show(picked, cx);
                commit.set_merged(merged, cx);
            });
        }
        let of = match active {
            Some(RepoTab::Commit { commit, path, .. }) => DiffOf::Commit { commit, path },
            Some(RepoTab::Working { area, path }) => DiffOf::Working((area, path)),
            _ => return,
        };
        self.repo_diff(&repo, cx).update(cx, |diff, cx| diff.show(of, cx));
    }

    /// Says to each repo's uncommitted changes what's on screen of them, making those of the repo shown.
    pub(super) fn show_workings(&mut self, cx: &mut Context<Self>) {
        let page = self.sidebar.repo_page.as_ref().map(|page| page.repo.clone());
        let on_screen = page.filter(|_| self.rail() == Rail::Repos && self.review_screen.is_none());
        let on_screen = on_screen.filter(|repo| !self.outside_git(repo, cx)).and_then(|repo| {
            let showing = match self.active_tab(&repo) {
                None => Showing::Graph,
                Some(RepoTab::Working { area, path }) => Showing::Diff((area, path)),
                Some(_) => return None,
            };
            Some((repo, showing))
        });
        if let Some((repo, _)) = &on_screen {
            self.repo_working(repo, cx);
        }
        for (repo, working) in &self.repo_workings {
            let shown = on_screen.as_ref().filter(|(shown, _)| shown == repo);
            let showing = shown.map_or_default(|(_, showing)| showing.clone());
            working.update(cx, |working, cx| working.set_showing(showing, cx));
        }
    }

    fn repo_working(&mut self, repo: &Path, cx: &mut Context<Self>) -> Entity<RepoWorking> {
        if let Some(working) = self.repo_workings.get(repo) {
            return working.clone();
        }
        let folder = self.folder(repo, cx);
        let working = cx.new(|cx| RepoWorking::new(repo.to_path_buf(), &folder, cx));
        let at = repo.to_path_buf();
        cx.subscribe(&working, move |this, _, event: &WorkingEvent, cx| match event {
            WorkingEvent::Open(area, path) => {
                this.show_tab(&at, RepoTab::Working { area: *area, path: path.clone() }, cx);
            }
            WorkingEvent::History(area, path) => {
                this.open_file_history(&at, RepoTab::Working { area: *area, path: path.clone() }, cx);
            }
        })
        .detach();
        self.repo_workings.insert(repo.to_path_buf(), working.clone());
        working
    }

    fn repo_history(&mut self, repo: &Path, cx: &mut Context<Self>) -> Entity<RepoHistory> {
        if let Some(history) = self.repo_history.get(repo) {
            return history.clone();
        }
        let history = cx.new(|cx| RepoHistory::new(repo.to_path_buf(), cx));
        let at = repo.to_path_buf();
        cx.subscribe(&history, move |this, _, event: &HistoryEvent, cx| match event {
            HistoryEvent::Open { commit, path } => this.pick_from_history(&at, commit, path, cx),
            HistoryEvent::ShowInGraph { commit } => this.show_in_graph(&at, commit.clone(), cx),
        })
        .detach();
        self.repo_history.insert(repo.to_path_buf(), history.clone());
        history
    }

    /// `repo`'s graph, made when first needed, as it was left.
    pub(super) fn repo_graph(&mut self, repo: &Path, cx: &mut Context<Self>) -> Entity<RepoGraph> {
        if let Some(graph) = self.repo_graphs.get(repo) {
            return graph.clone();
        }
        let view = self.sidebar.repo_views.get(repo).cloned().unwrap_or_default();
        let on_screen = self.graph_on_screen().is_some_and(|shown| shown == repo);
        let graph = cx.new(|cx| {
            let mut graph = RepoGraph::new(repo.to_path_buf(), &view, cx);
            graph.set_on_screen(on_screen, cx);
            graph
        });
        cx.observe(&graph, |_, _, cx| cx.notify()).detach();
        self.repo_graphs.insert(repo.to_path_buf(), graph.clone());
        graph
    }

    fn repo_commit(&mut self, repo: &Path, cx: &mut Context<Self>) -> Entity<RepoCommit> {
        if let Some(commit) = self.repo_commits.get(repo) {
            return commit.clone();
        }
        let commit = cx.new(|cx| RepoCommit::new(repo.to_path_buf(), cx));
        let at = repo.to_path_buf();
        cx.subscribe(&commit, move |this, _, event: &CommitEvent, cx| match event {
            CommitEvent::Open { commit, path } => this.open_commit_tab(&at, commit, path, cx),
            CommitEvent::History { commit, path } => {
                let (commit, path) = (commit.clone(), path.clone());
                this.open_file_history(&at, RepoTab::Commit { commit, path, history: None }, cx);
            }
            CommitEvent::Go { commit } => {
                this.repo_graph(&at, cx).update(cx, |graph, cx| graph.go(commit.clone(), None, cx));
            }
        })
        .detach();
        self.repo_commits.insert(repo.to_path_buf(), commit.clone());
        commit
    }

    fn repo_diff(&mut self, repo: &Path, cx: &mut Context<Self>) -> Entity<RepoDiff> {
        if let Some(diff) = self.repo_diffs.get(repo) {
            return diff.clone();
        }
        let diff = cx.new(|cx| RepoDiff::new(repo.to_path_buf(), cx));
        self.repo_diffs.insert(repo.to_path_buf(), diff.clone());
        diff
    }

    /// The tab row of `repo`: History, which has no close button, then each tab with one,
    /// the one showing highlighted (a middle click closes one), and the repo's settings.
    fn render_tab_row(&self, repo: &Path, cx: &mut Context<Self>) -> AnyElement {
        let tabs = self.tabs_of(repo);
        let theme = cx.theme().clone();
        let mut row = h_flex().id("repo-tabs").flex_1().min_w_0().h_full().gap_0p5().items_center().overflow_x_scroll();
        for (index, tab) in tabs.tabs.iter().enumerate() {
            let active = tabs.active == Some(index);
            let label = SharedString::from(label(tab));
            let glyph = match tab {
                RepoTab::File { .. } => IconName::File,
                RepoTab::Commit { .. } => IconName::GitCommitVertical,
                RepoTab::Working { .. } => IconName::FileDiff,
                RepoTab::Settings => IconName::Settings,
            };
            let (select, middle, close) = (repo.to_path_buf(), repo.to_path_buf(), repo.to_path_buf());
            row = row.child(
                h_flex()
                    .id(("repo-tab", index))
                    .role(gpui::Role::Tab)
                    .aria_label(label.clone())
                    .flex_none()
                    .h(px(28.))
                    .pl_2()
                    .pr_0p5()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .text(Text::Sm, cx)
                    .text_color(if active { theme.foreground } else { theme.muted_foreground })
                    .when(active, |tab| tab.bg(theme.accent))
                    .hover(|tab| tab.bg(theme.accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.select_tab(&select, index, cx)))
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, cx| {
                            this.close_tab(&middle, index, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(icon(glyph, IconSize::Sm))
                    .child(div().max_w(px(220.)).truncate().child(label.clone()))
                    .child(
                        Button::new(("close-repo-tab", index))
                            .icon(icon(IconName::X, IconSize::Sm))
                            .ghost()
                            .small()
                            .tooltip("Close")
                            .accessibility_label(format!("Close {label}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_tab(&close, index, cx);
                            })),
                    ),
            );
        }
        let (graph, settings) = (repo.to_path_buf(), repo.to_path_buf());
        let history = tabs.active.is_none();
        h_flex()
            .flex_none()
            .h(px(36.))
            .px_1()
            .gap_0p5()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .id("repo-history-tab")
                    .role(gpui::Role::Tab)
                    .aria_label("History")
                    .flex_none()
                    .h(px(28.))
                    .px_2()
                    .gap_1p5()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .text(Text::Sm, cx)
                    .text_color(if history { theme.foreground } else { theme.muted_foreground })
                    .when(history, |tab| tab.bg(theme.accent))
                    .hover(|tab| tab.bg(theme.accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.show_graph(&graph, cx)))
                    .child(icon(IconName::Network, IconSize::Sm))
                    .child("History"),
            )
            .child(row)
            .child(
                Button::new("repo-settings")
                    .icon(icon(IconName::Settings, IconSize::Sm))
                    .ghost()
                    .small()
                    // Named apart from the repo menu's Settings.
                    .accessibility_label(SharedString::from(format!("Settings of {}", path_name(repo))))
                    .tooltip("Settings")
                    .on_click(cx.listener(move |this, _, _, cx| this.open_settings_tab(&settings, cx))),
            )
            .into_any_element()
    }

    /// The tab of a diff, `tab`: the file, and `of` which commit or area, over the diff.
    fn render_diff_tab(&mut self, repo: &Path, tab: &RepoTab, cx: &mut Context<Self>) -> AnyElement {
        let (of, path, commit) = match tab {
            RepoTab::Commit { commit, path, .. } => (commit.get(..7).unwrap_or(commit), path, Some(commit)),
            RepoTab::Working { area, path } => (area_name(*area), path, None),
            RepoTab::File { .. } | RepoTab::Settings => return div().into_any_element(),
        };
        let theme = cx.theme().clone();
        let (dir, name) = split_path(path);
        let diff = self.repo_diff(repo, cx);
        let (view, menu_repo, menu_tab) = (cx.weak_entity(), repo.to_path_buf(), tab.clone());
        v_flex()
            .id("repo-diff-tab")
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .h(px(40.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .id("diff-path")
                            .role(gpui::Role::Heading)
                            .aria_label(SharedString::from(path.clone()))
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(name.clone())),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text(Text::Sm, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(dir.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text(Text::Sm, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(of.to_owned())),
                    )
                    .child(div().flex_1())
                    .when(!pane_visible(Pane::RepoHistory), |header| {
                        header.child(history_button(|_, window, _| {
                            show_pane(Pane::RepoHistory);
                            window.refresh();
                        }))
                    })
                    .children(commit.map(|commit| {
                        let (repo, commit) = (repo.to_path_buf(), commit.clone());
                        Button::new("show-in-graph")
                            .icon(icon(IconName::Network, IconSize::Sm))
                            .label("Show in graph")
                            .ghost()
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| this.show_in_graph(&repo, commit.clone(), cx)))
                    })),
            )
            .child(div().flex_1().min_h_0().child(diff))
            .context_menu(move |menu, _, _| {
                // Of a file that's gone, it's here already.
                let gone = menu_tab.path().is_none_or(|path| !menu_repo.join(path).is_file());
                if gone && pane_visible(Pane::RepoHistory) {
                    return menu;
                }
                let (view, repo, tab) = (view.clone(), menu_repo.clone(), menu_tab.clone());
                menu.item(history_item(move |cx| {
                    let _ = view.update(cx, |this, cx| this.open_file_history(&repo, tab.clone(), cx));
                }))
            })
            .into_any_element()
    }

    /// Where a repo and its remotes are.
    fn render_places(&self, repo: &Path, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let line = |id: SharedString, glyph, label: String, value: String| {
            h_flex()
                .id(id)
                .role(gpui::Role::Label)
                .aria_value(SharedString::from(format!("{label}: {value}")))
                .min_h_7()
                .gap_2()
                .child(icon(glyph, IconSize::Sm).text_color(theme.muted_foreground))
                .child(div().w_20().flex_none().truncate().text_color(theme.muted_foreground).child(label))
                .child(div().flex_1().min_w_0().truncate().child(SharedString::from(value)))
        };
        let refs = self.repo_graphs.get(repo).and_then(|graph| graph.read(cx).refs(cx));
        let remotes = refs.map(|refs| {
            let set_up = refs.remotes.iter().filter_map(|remote| Some((remote.name.clone(), remote.url.clone()?)));
            let mut remotes: Vec<_> = set_up.collect();
            if remotes.is_empty() {
                remotes.push(("Remote".to_owned(), "None".to_owned()));
            }
            remotes
        });
        v_flex()
            .flex_1()
            .min_w_0()
            .text(Text::Sm, cx)
            .child(line("repo-path".into(), IconName::Folder, "Path".to_owned(), repo.display().to_string()))
            .children(
                remotes
                    .into_iter()
                    .flatten()
                    .map(|(name, url)| line(format!("repo-remote-{name}").into(), IconName::Globe, name, url)),
            )
            .into_any_element()
    }

    /// A repo's settings tab: where it is, its worktrees and agent setup, and Remove repo.
    fn render_settings_tab(&mut self, repo: &Path, cx: &mut Context<Self>) -> AnyElement {
        // Follows the agents enabled now: a view made for another agent is made again.
        let own = self.agents.iter().find(|agent| agent.kind == ar_agents::AgentKind::Hub);
        let agent = own.or(self.agents.first()).cloned();
        let current = self
            .repo_settings_tabs
            .get(repo)
            .filter(|view| view.read(cx).agent_kind() == agent.as_ref().map(|agent| agent.kind));
        let view = if let Some(view) = current {
            view.clone()
        } else {
            let at = repo.to_path_buf();
            let view = cx.new(|cx| {
                let mut view = RepoSettingsView::new(at, agent, cx);
                view.embed();
                view
            });
            self.repo_settings_tabs.insert(repo.to_path_buf(), view.clone());
            view
        };
        // Taking it off the list leaves its folder and its chats alone.
        let removed = repo.to_path_buf();
        let remove = Button::new("remove-repo")
            .icon(icon(IconName::X, IconSize::Sm))
            .label("Remove repo")
            .small()
            .outline()
            .on_click(cx.listener(move |this, _, window, cx| this.remove_repo(&removed, window, cx)));
        v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(
                h_flex()
                    .w_full()
                    .max_w(px(760.))
                    .mx_auto()
                    .px_4()
                    .pt_8()
                    .pb_4()
                    .gap_3()
                    .items_start()
                    .child(self.render_places(repo, cx))
                    .child(remove),
            )
            .child(div().w_full().max_w(px(760.)).mx_auto().px_4().pb_8().child(view))
            .into_any_element()
    }

    /// The main area of a repo open in Repos: its tabs over the tab showing (the graph
    /// with none), and the panel beside, while it's shown.
    pub(super) fn render_repo_tabs(&mut self, repo: &Path, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let body = match self.active_tab(repo) {
            Some(tab @ (RepoTab::Commit { .. } | RepoTab::Working { .. })) => {
                Some(self.render_diff_tab(repo, &tab, cx))
            }
            Some(RepoTab::Settings) => Some(self.render_settings_tab(repo, cx)),
            Some(RepoTab::File { .. }) => {
                let panel = self.repo_files.get(repo).cloned();
                panel.and_then(|panel| panel.update(cx, |panel, cx| panel.render_file(None, window, cx)))
            }
            None => None,
        };
        let outside = self.outside_git(repo, cx);
        let on_graph = body.is_none();
        let body = body.unwrap_or_else(|| {
            if outside {
                let hint = "Its files are in the sidebar.";
                return div()
                    .id("not-a-repo")
                    .role(gpui::Role::Status)
                    .aria_label("Not a Git repo")
                    .size_full()
                    .child(empty_state(IconName::FolderGit2, "Not a Git repo", hint, None, cx))
                    .into_any_element();
            }
            self.repo_graph(repo, cx).into_any_element()
        });
        let tabs = self.render_tab_row(repo, cx);
        let main = v_flex().flex_1().min_w_0().h_full().child(tabs).child(div().flex_1().min_h_0().child(body));
        if !pane_visible(Pane::RepoHistory) || self.beside_tab(repo, cx).is_none() {
            return main.into_any_element();
        }
        let split = beside_split(window, cx);
        let beside = if on_graph && self.repo_graph(repo, cx).read(cx).uncommitted_picked() {
            self.repo_working(repo, cx).into_any_element()
        } else if on_graph {
            self.repo_commit(repo, cx).into_any_element()
        } else {
            self.repo_history(repo, cx).into_any_element()
        };
        let stepped = repo.to_path_buf();
        h_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_start()
            .on_key_down(cx.listener(move |this, event, window, cx| this.step_history(&stepped, event, window, cx)))
            .child(main)
            .child(
                div()
                    .id("repo-history")
                    .w(split.width)
                    .flex_none()
                    .h_full()
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .child(beside),
            )
            .child(split.handle(window, cx, None))
            .into_any_element()
    }
}
