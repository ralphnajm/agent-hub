//! Repos: the repos added, listed in the sidebar by name with their branch,
//! each opening onto its files (the file viewer's tree, `ui::files`); in the
//! header, the repo's name, which opens its settings, and its branches
//! (`ui::repo_branches`); in the main area, its commit graph or the file
//! opened from its tree.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::board::Rail;
use super::empty::empty_state;
use super::files::{FileEvent, FilesPanel};
use super::resize_handle::{Side, pane_toggle, workspace_width};
use super::sidebar::{chevron, path_name};
use super::workspace::WorkspaceView;
use crate::app_usage::ran;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::app_usage::{Command, How};
use ar_store::ui_state::{Pane, RepoPage, RepoTab, RepoView, SidebarGroup, SidebarState};

impl WorkspaceView {
    /// The repos, by name.
    fn repos_by_name(&self) -> Vec<PathBuf> {
        let mut repos = self.workspace.repos().to_vec();
        repos.sort_by_cached_key(|repo| (path_name(repo).to_lowercase(), repo.clone()));
        repos
    }

    /// Makes what Repos shows before it's drawn: each repo's folder, for its
    /// branch and changes, and the file tree of those open; forgets repos removed.
    pub(super) fn prepare_repos(&mut self, cx: &mut Context<Self>) {
        let repos = self.workspace.repos().to_vec();
        self.repo_files.retain(|repo, _| repos.contains(repo));
        self.repo_graphs.retain(|repo, _| repos.contains(repo));
        self.repo_workings.retain(|repo, _| repos.contains(repo));
        if self.sidebar.repo_page.as_ref().is_some_and(|page| !repos.contains(&page.repo)) {
            self.sidebar.repo_page = None;
        }
        self.follow_branch_picker();
        let on_screen = self.graph_on_screen();
        for (repo, graph) in &self.repo_graphs {
            let on_screen = on_screen.as_ref() == Some(repo);
            graph.update(cx, |graph, cx| graph.set_on_screen(on_screen, cx));
        }
        self.show_workings(cx);
        if self.rail() != Rail::Repos {
            return;
        }
        for repo in &repos {
            self.folder(repo, cx);
            if self.sidebar.expanded.contains(&SidebarGroup::Repo(repo.clone())) {
                self.repo_panel(repo, cx);
            }
        }
        self.prepare_repo_tabs(cx);
        // Only where they show: the graph, the commit beside it, and the branch dropdown.
        let listed = self.branch_picker.as_ref().map(|(repo, _)| repo.clone());
        if let Some(repo) = on_screen.or(listed) {
            self.follow_links(&repo, cx);
        }
    }

    /// Puts Repos back as it was: the file open, or the graph.
    pub(super) fn restore_repos(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.sidebar.repo_page.clone() else { return };
        if !self.workspace.repos().contains(&page.repo) {
            self.sidebar.repo_page = None;
            return;
        }
        self.restore_tabs(&page.repo, page.file);
        self.tab_shown(&page.repo, cx);
    }

    /// Notes in `sidebar` the folders open in each repo's tree and where its graph is.
    pub(super) fn note_repos(&self, sidebar: &mut SidebarState, cx: &App) {
        for (repo, panel) in &self.repo_files {
            sidebar.expanded.retain(|group| !matches!(group, SidebarGroup::RepoFolder(of, _) if of == repo));
            let open = panel.read(cx).expanded().iter();
            sidebar.expanded.extend(open.map(|path| SidebarGroup::RepoFolder(repo.clone(), path.clone())));
        }
        for (repo, graph) in &self.repo_graphs {
            graph.read(cx).note(sidebar.repo_views.entry(repo.clone()).or_default());
        }
        sidebar.repo_views.retain(|_, view| *view != RepoView::default());
    }

    /// The file tree and file view of `repo`, made when first needed, with its folders open as they were.
    pub(super) fn repo_panel(&mut self, repo: &Path, cx: &mut Context<Self>) -> Entity<FilesPanel> {
        if let Some(panel) = self.repo_files.get(repo) {
            return panel.clone();
        }
        let folder = self.folder(repo, cx);
        let open: Vec<String> = self
            .sidebar
            .expanded
            .iter()
            .filter_map(|group| match group {
                SidebarGroup::RepoFolder(of, path) if of == repo => Some(path.clone()),
                _ => None,
            })
            .collect();
        let panel = cx.new(|cx| {
            let mut panel = FilesPanel::new(folder, repo.to_path_buf(), cx);
            panel.set_back("Back to history  Esc");
            panel.lead_to_histories();
            panel.expand(open, cx);
            panel
        });
        let at = repo.to_path_buf();
        cx.subscribe(&panel, move |this, _, event: &FileEvent, cx| match event {
            FileEvent::Opened(path) => this.open_file_tab(&at, path, cx),
            FileEvent::Back => this.back_to_graph(cx),
            FileEvent::History(path) => this.open_file_history(&at, RepoTab::File { path: path.clone() }, cx),
        })
        .detach();
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        self.repo_files.insert(repo.to_path_buf(), panel.clone());
        panel
    }

    /// Opens `path` of `repo` in Repos, as a file picked from its tree, at `line`.
    pub(super) fn open_repo_file(&mut self, repo: &Path, path: String, line: Option<u32>, cx: &mut Context<Self>) {
        let panel = self.repo_panel(repo, cx);
        self.open_file_tab(repo, &path, cx);
        panel.update(cx, |panel, cx| panel.reveal(path, line, cx));
        self.show_rail(Rail::Repos, cx);
    }

    /// Shows `repo`'s files under its row, or hides them.
    fn toggle_repo(&mut self, repo: &Path, cx: &mut Context<Self>) {
        let group = SidebarGroup::Repo(repo.to_path_buf());
        if !self.sidebar.expanded.remove(&group) {
            self.sidebar.expanded.insert(group);
            self.repo_panel(repo, cx);
        }
        cx.notify();
    }

    /// Opens `repo`'s commit graph in Repos.
    pub(super) fn open_repo_graph(&mut self, repo: &Path, cx: &mut Context<Self>) {
        self.sidebar.repo_page = Some(RepoPage { repo: repo.to_path_buf(), file: None });
        self.show_graph(repo, cx);
        // What no watch reports (a worktree without a branch, say) is read again.
        self.folder(repo, cx).update(cx, super::files::Folder::refresh);
        self.show_rail(Rail::Repos, cx);
    }

    /// Opens `repo`'s settings, as a tab of Repos.
    fn open_repo_settings(&mut self, repo: &Path, cx: &mut Context<Self>) {
        self.open_settings_tab(repo, cx);
        self.show_rail(Rail::Repos, cx);
    }

    /// Starts a chat working in `repo`'s checkout.
    fn new_chat_in(&mut self, repo: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.new_thread(repo, window, cx);
        Self::note_pick(repo, false);
        if let Some(chat) = self.active_chat().cloned() {
            chat.update(cx, |chat, cx| chat.focus_input(window, cx));
        }
    }

    /// The sidebar's top row in Repos: its name and Add repo.
    pub(super) fn render_repos_bar(cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        h_flex()
            .pl_3()
            .pr_2()
            .justify_between()
            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted_foreground).child("Repos"))
            .child(
                Button::new("add-repo")
                    .icon(icon(IconName::Plus, IconSize::Sm))
                    .ghost()
                    .small()
                    .accessibility_label("Add repo")
                    .tooltip("Add repo")
                    .on_click(cx.listener(|_, _, window, cx| Self::add_repo_to_repos(window, cx))),
            )
    }

    /// The repos, by name, each with its files under it while open.
    pub(super) fn render_repos_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let repos = self.repos_by_name();
        if repos.is_empty() {
            return div()
                .px_3()
                .py_2()
                .text_color(cx.theme().muted_foreground)
                .child("No repos yet")
                .into_any_element();
        }
        let mut list = v_flex().gap_0p5();
        for (index, repo) in repos.iter().enumerate() {
            list = list.child(self.render_repo_row(index, repo, cx));
            if self.sidebar.expanded.contains(&SidebarGroup::Repo(repo.clone()))
                && let Some(panel) = self.repo_files.get(repo).cloned()
            {
                let page = self.sidebar.repo_page.as_ref();
                let mark_open = page.is_some_and(|page| page.repo == *repo);
                let rows = panel.update(cx, |panel, cx| panel.render_tree(1, mark_open, cx));
                let tree = if rows.is_empty() {
                    div()
                        .pl_10()
                        .h_7()
                        .flex()
                        .items_center()
                        .text_color(cx.theme().muted_foreground)
                        .child("No files")
                        .into_any_element()
                } else {
                    v_flex().mx_1().children(rows).into_any_element()
                };
                list = list.child(div().id(("repo-tree", index)).child(tree));
            }
        }
        list.into_any_element()
    }

    fn render_repo_row(&self, index: usize, repo: &Path, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let name = path_name(repo);
        let folder = self.folders.get(repo).map(|folder| folder.read(cx));
        let branch = folder.and_then(|folder| folder.info.branch.clone());
        let dirty = folder.is_some_and(|folder| !folder.changes.files.is_empty());
        let open = self.sidebar.expanded.contains(&SidebarGroup::Repo(repo.to_path_buf()));
        let selected = self.sidebar.repo_page.as_ref().is_some_and(|page| page.repo == repo)
            && self.repo_files.get(repo).is_none_or(|panel| !panel.read(cx).has_open());
        let (toggled, clicked) = (repo.to_path_buf(), repo.to_path_buf());
        let view = cx.weak_entity();
        let menu_repo = repo.to_path_buf();
        let hide_or_show = if open { "Hide files" } else { "Show files" };
        let label = [Some(name.clone()), branch.clone(), dirty.then(|| "Uncommitted changes".to_owned())]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        h_flex()
            .id(("repo", index))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(label))
            .mx_1()
            .h_8()
            .pl_0p5()
            .pr_2()
            .gap_1()
            .rounded_md()
            .tab_index(0)
            .cursor_pointer()
            .when(selected, |row| row.bg(theme.sidebar_accent).text_color(theme.sidebar_accent_foreground))
            .hover(|style| style.bg(theme.sidebar_accent))
            .on_click(cx.listener(move |this, _, _, cx| this.open_repo_graph(&clicked, cx)))
            .child(
                Button::new("repo-toggle")
                    .icon(icon(chevron(open), IconSize::Sm))
                    .ghost()
                    .small()
                    .accessibility_label(SharedString::from(format!("{hide_or_show} of {name}")))
                    .tooltip(hide_or_show)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_repo(&toggled, cx);
                    })),
            )
            .child(icon(IconName::FolderGit2, IconSize::Md).text_color(if selected {
                theme.primary
            } else {
                theme.muted_foreground
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(selected, |name| name.font_weight(FontWeight::SEMIBOLD))
                    .child(SharedString::from(name.clone())),
            )
            .when_some(branch, |row, branch| {
                row.child(
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .max_w_1_2()
                        .truncate()
                        .text(Text::Xs, cx)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(branch)),
                )
            })
            .when(dirty, |row| {
                row.child(
                    div()
                        .id("repo-dirty")
                        .flex_none()
                        .size(px(6.))
                        .rounded_full()
                        .bg(theme.warning)
                        .tooltip(|window, cx| Tooltip::new("Uncommitted changes").build(window, cx)),
                )
            })
            .context_menu(move |menu, _, _| {
                let (chat, reveal, settings) = (view.clone(), menu_repo.clone(), view.clone());
                let (chat_repo, settings_repo) = (menu_repo.clone(), menu_repo.clone());
                menu.item(
                    PopupMenuItem::new("New chat in this repo")
                        .icon(icon(IconName::MessagesSquare, IconSize::Sm))
                        .on_click(move |_, window, cx| {
                            let _ = chat.update(cx, |this, cx| {
                                ran(Command::NewChat, How::Menu);
                                this.new_chat_in(&chat_repo, window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Reveal in folder")
                        .icon(icon(IconName::FolderOpen, IconSize::Sm))
                        .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                )
                .item(
                    PopupMenuItem::new("Settings").icon(icon(IconName::Settings, IconSize::Sm)).on_click(
                        move |_, _, cx| {
                            let _ = settings.update(cx, |this, cx| this.open_repo_settings(&settings_repo, cx));
                        },
                    ),
                )
            })
            .into_any_element()
    }

    /// The title bar's header in Repos: the repo shown, whose name opens its settings, the branch
    /// checked out over the dropdown of the others, and when its remotes were fetched.
    pub(super) fn render_repos_header(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let bar = h_flex().flex_1().min_w_0().h_full().text(Text::Sm, cx);
        let muted = cx.theme().muted_foreground;
        let titled = |name: String| {
            h_flex()
                .min_w_0()
                .gap_2()
                .child(icon(IconName::FolderGit2, IconSize::Sm).flex_none().text_color(muted))
                .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(name)))
        };
        let Some(repo) = self.sidebar.repo_page.as_ref().map(|page| page.repo.clone()) else {
            return bar.pl_4().child(titled("Repos".to_owned())).into_any_element();
        };
        let beside = self.beside_tab(&repo, cx);
        let narrow = workspace_width(window, cx) < px(720.);
        let settings = repo.clone();
        let name = Button::new("repo-name")
            .ghost()
            .h_7()
            // A long branch gives way before the repo's name does.
            .flex_none()
            .max_w(px(if narrow { 140. } else { 240. }))
            .px_2()
            .accessibility_label("Repo settings")
            .tooltip("Repo settings")
            .on_click(cx.listener(move |this, _, _, cx| this.open_settings_tab(&settings, cx)))
            .child(titled(path_name(&repo)).text(Text::Sm, cx));
        let fetch = (!self.outside_git(&repo, cx)).then(|| self.render_fetch_slot(&repo, narrow, cx));
        bar.pl_2()
            .gap_2()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    .child(name)
                    .children(self.render_branch_picker(&repo, cx).into_iter().flatten()),
            )
            .children(fetch)
            .children(beside.map(|what| pane_toggle(Pane::RepoHistory, Side::Right, what)))
            .into_any_element()
    }

    /// When the remotes were fetched and the button that fetches them, over the graph. Its place is the
    /// same whatever it says, on every tab, so the branch beside it keeps its room.
    fn render_fetch_slot(&self, repo: &Path, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let width = if narrow { 132. } else { 280. };
        let graph = self.repo_graphs.get(repo).filter(|_| self.active_tab(repo).is_none()).cloned();
        let fetch = graph.and_then(|graph| graph.update(cx, |graph, cx| graph.render_fetch(cx)));
        h_flex().flex_none().w(px(width)).gap_1().justify_end().children(fetch.into_iter().flatten()).into_any_element()
    }

    /// Repos' main area: the file open, or the repo's graph.
    pub(super) fn render_repos_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(page) = self.sidebar.repo_page.clone() else {
            let (title, hint) = if self.workspace.repos().is_empty() {
                ("No repos", "Add a repo to see its files here.")
            } else {
                ("No repo open", "Pick a repo or one of its files in the sidebar.")
            };
            return div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(empty_state(IconName::FolderGit2, title, hint, None, cx))
                .into_any_element();
        };
        let body = self.render_repo_tabs(&page.repo, window, cx);
        div().flex_1().min_w_0().h_full().child(body).into_any_element()
    }
}
