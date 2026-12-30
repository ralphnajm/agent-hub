//! The global search, opened over any screen with Ctrl+P (⌘P): a palette
//! with a tab for files, the text in them, tickets, documents, reviews, conversations, projects
//! and settings.
//! What each tab finds and how it ranks is in `crate::quick_open`; here are
//! the palette, where its rows come from, and what opening one does.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TextRun, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, OutdentInline};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::board::{Rail, status_icon};
use super::conversation_history::{TYPING_PAUSE as CHATS_PAUSE, find_text};
use super::files::Folder;
use super::host_mark::host_mark;
use super::icons::{IconName, icon};
use super::marks::marked;
use super::projects_page::project_icon;
use super::pull_request::ScreenTab;
use super::sidebar::path_name;
use super::sizes::{IconSize, SizeExt as _, Text};
use super::trail;
use super::workspace::WorkspaceView;
use crate::quick_open::{Hit, Index, LIMIT, Row, Tab, Target};
use crate::ui::outcomes::{Outcome, say};
use ar_data::app_usage::Count;
use ar_repo::files::Entry;
use ar_repo::grep::{self, Running};
use ar_tasks::{PullRequestId, ThreadRef};

const ROW_HEIGHT: f32 = 32.;
const ROWS: f32 = 12.;
const WIDTH: f32 = 640.;
/// Between two tabs, and on each side of a tab's label and of all of them.
const TAB_GAP: f32 = 4.;
const TAB_PADDING: f32 = 8.;
/// How long after the last key the files' text is searched.
const TYPING_PAUSE: Duration = Duration::from_millis(150);

/// What the palette asks of the window.
pub enum QuickOpenEvent {
    /// Open what the row chosen stands for.
    Open(Target),
}

impl EventEmitter<QuickOpenEvent> for QuickOpen {}

/// A search of the files' text: dropping it, for a newer one, ends its processes.
#[derive(Default)]
struct TextSearch(Running);

impl Drop for TextSearch {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// What the tabs other than Files and Contents find.
#[derive(Default)]
pub struct Sources {
    pub tickets: Vec<Row>,
    pub documents: Vec<Row>,
    pub reviews: Vec<Row>,
    pub conversations: Vec<Row>,
    pub projects: Vec<Row>,
    pub settings: Vec<Row>,
}

/// The pull request whose Files are on screen: what it changes is offered first.
pub struct Changed {
    pub review: PullRequestId,
    /// Its key as shown, such as `PR-12`.
    pub key: String,
    pub repo: Option<PathBuf>,
    pub paths: Vec<String>,
}

/// One repo's files: followed while the palette is open, an index of its own
/// that the index of all the repos borrows.
struct RepoFiles {
    path: PathBuf,
    /// What its files' rows call it.
    label: String,
    folder: Entity<Folder>,
    /// The entries the rows were made of, or are being made of.
    entries: Option<Arc<[Entry]>>,
    index: Option<Arc<Index>>,
    building: Option<Task<()>>,
    watch: Option<Subscription>,
}

pub struct QuickOpen {
    shown: bool,
    tab: Tab,
    input: Entity<InputState>,
    /// Each tab's rows, ready to rank; those of Contents are what its last search found.
    /// Files stay from one showing to the next.
    indexes: HashMap<Tab, Arc<Index>>,
    /// Every repo's files, the repo shown first at the top. While the palette is open they're followed.
    repos: Vec<RepoFiles>,
    /// The files of the pull request on screen, and its repo.
    changed: Option<(Option<PathBuf>, Arc<Index>)>,
    /// The one repo the files are narrowed to; none for all of them.
    filter: Option<PathBuf>,
    /// What the repo chip offers, as rows to search: all repos, then each.
    choices: Arc<Index>,
    choosing_repo: bool,
    hits: Vec<Hit>,
    /// Whether the last search of Contents found more than it shows.
    cut: bool,
    selected: usize,
    searching: Option<Task<()>>,
    scroll: ScrollHandle,
    previous_focus: Option<FocusHandle>,
    _input_events: Subscription,
}

impl QuickOpen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => this.search_after(TYPING_PAUSE, cx),
            InputEvent::PressEnter { .. } => this.open_selected(window, cx),
            _ => {}
        });
        Self {
            shown: false,
            tab: Tab::Files,
            input,
            indexes: HashMap::new(),
            repos: Vec::new(),
            changed: None,
            filter: None,
            choices: Arc::default(),
            choosing_repo: false,
            hits: Vec::new(),
            cut: false,
            selected: 0,
            searching: None,
            scroll: ScrollHandle::new(),
            previous_focus: None,
            _input_events: events,
        }
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// Opens on Files with nothing typed, in every repo. The files last read
    /// show at once while they're read again in the background. `primary` is
    /// the folder whose files come first, after those of `changed`.
    pub fn show(
        &mut self,
        sources: Sources,
        repos: Vec<(PathBuf, Entity<Folder>)>,
        primary: Option<Entity<Folder>>,
        changed: Option<Changed>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.previous_focus = window.focused(cx);
        self.shown = true;
        self.tab = Tab::Files;
        self.choosing_repo = false;
        self.filter = None;
        self.indexes.remove(&Tab::Contents);
        self.indexes.insert(Tab::Tickets, Arc::new(Index::new(Tab::Tickets, sources.tickets)));
        self.indexes.insert(Tab::Documents, Arc::new(Index::new(Tab::Documents, sources.documents)));
        self.indexes.insert(Tab::Reviews, Arc::new(Index::new(Tab::Reviews, sources.reviews)));
        self.indexes.insert(Tab::Conversations, Arc::new(Index::new(Tab::Conversations, sources.conversations)));
        self.indexes.insert(Tab::Projects, Arc::new(Index::new(Tab::Projects, sources.projects)));
        self.indexes.insert(Tab::Settings, Arc::new(Index::new(Tab::Settings, sources.settings)));
        self.changed = changed.map(|changed| {
            let files = Index::changed_files(changed.review, &changed.key, &changed.paths);
            (changed.repo, Arc::new(files))
        });
        let paths: Vec<PathBuf> = repos.iter().map(|(path, _)| path.clone()).collect();
        let labels = crate::quick_open::repo_labels(&paths);
        let mut entries: Vec<(PathBuf, String, Entity<Folder>)> =
            repos.into_iter().zip(labels).map(|((path, folder), label)| (path, label, folder)).collect();
        if let Some(primary) = primary {
            let path = primary.read(cx).path().to_path_buf();
            match entries.iter().position(|(repo, ..)| *repo == path) {
                Some(at) => {
                    let first = entries.remove(at);
                    entries.insert(0, first);
                }
                None => entries.insert(0, (path.clone(), path_name(&path), primary)),
            }
        }
        let mut before = std::mem::take(&mut self.repos);
        self.repos = entries
            .into_iter()
            .map(|(path, label, folder)| {
                // What was read of it before stays until it's read again.
                let had = before.iter().position(|repo| repo.path == path && repo.folder == folder);
                let kept = had.map(|at| before.swap_remove(at)).filter(|repo| repo.label == label);
                let (entries, index) = kept.map_or((None, None), |repo| (repo.entries, repo.index));
                RepoFiles { path, label, folder, entries, index, building: None, watch: None }
            })
            .collect();
        let mut choices = vec![Row::new(Target::Repo(None), "All repos")];
        choices.extend(self.repos.iter().map(|repo| {
            let detail = repo.path.parent().map_or_default(|parent| parent.display().to_string());
            Row::new(Target::Repo(Some(repo.path.clone())), path_name(&repo.path)).detail(detail)
        }));
        self.choices = Arc::new(Index::new(Tab::Conversations, choices));
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        for at in 0..self.repos.len() {
            let path = self.repos[at].path.clone();
            let folder = self.repos[at].folder.clone();
            let watched = path.clone();
            self.repos[at].watch = Some(cx.observe(&folder, move |this, _, cx| this.read_files(&watched, cx)));
            self.read_files(&path, cx);
        }
        self.merge_files();
        self.hits.clear();
        self.selected = 0;
        self.search(cx);
        cx.notify();
    }

    /// Makes `path`'s files' rows again if the repo's index is another than they were made of.
    fn read_files(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(repo) = self.repos.iter_mut().find(|repo| repo.path == path) else { return };
        let folder = repo.folder.clone();
        let Some(entries) = folder.update(cx, Folder::index) else { return };
        if repo.entries.as_ref().is_some_and(|have| Arc::ptr_eq(have, &entries)) {
            return;
        }
        repo.entries = Some(entries.clone());
        let root: Arc<Path> = Arc::from(folder.read(cx).path());
        let label = repo.label.clone();
        let changed: Vec<String> = folder.read(cx).changes.files.iter().map(|file| file.path.clone()).collect();
        let work = cx.background_spawn(async move {
            Index::new(Tab::Files, crate::quick_open::file_rows(&root, Some(&label), &entries, &changed))
        });
        let path = path.to_path_buf();
        let own = path.clone();
        let task = cx.spawn(async move |this, cx| {
            let index = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(repo) = this.repos.iter_mut().find(|repo| repo.path == own) {
                    repo.index = Some(Arc::new(index));
                    repo.building = None;
                }
                this.merge_files();
                if this.tab == Tab::Files {
                    this.search(cx);
                }
            });
        });
        if let Some(repo) = self.repos.iter_mut().find(|repo| repo.path == path) {
            repo.building = Some(task);
        }
    }

    /// The index of every repo's files, from the repos read so far; each
    /// repo's rows are shared with it, not copied.
    fn merge_files(&mut self) {
        match self.files_of(None) {
            Some(files) => self.indexes.insert(Tab::Files, files),
            None => self.indexes.remove(&Tab::Files),
        };
    }

    /// The files of the repo at `only`, or of every one, those of the pull request on screen
    /// first; none while none are read.
    fn files_of(&self, only: Option<&Path>) -> Option<Arc<Index>> {
        let changed = self.changed.as_ref().filter(|(repo, _)| only.is_none() || repo.as_deref() == only);
        let repos = self.repos.iter().filter(|repo| only.is_none_or(|only| repo.path == only));
        let parts: Vec<&Index> = changed
            .map(|(_, files)| &**files)
            .into_iter()
            .chain(repos.filter_map(|repo| repo.index.as_deref()))
            .collect();
        (!parts.is_empty()).then(|| Arc::new(Index::merge(parts)))
    }

    fn active_index(&self) -> Option<Arc<Index>> {
        if self.choosing_repo {
            return Some(self.choices.clone());
        }
        match (&self.filter, self.tab) {
            (Some(path), Tab::Files) => self.files_of(Some(path)),
            _ => self.indexes.get(&self.tab).cloned(),
        }
    }

    /// Finds what's typed, in the background; a search not done is dropped.
    fn search(&mut self, cx: &mut Context<Self>) {
        self.search_after(Duration::ZERO, cx);
    }

    /// As [`Self::search`], reading the text of files and chats only after a pause: `pause` for files.
    fn search_after(&mut self, pause: Duration, cx: &mut Context<Self>) {
        if self.tab == Tab::Contents && !self.choosing_repo {
            self.search_text(pause, cx);
        } else {
            self.rank(pause.min(CHATS_PAUSE), cx);
        }
    }

    /// Searches the files' text. What was found last stays until this ends.
    fn search_text(&mut self, pause: Duration, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        if !grep::searchable(&query) {
            self.hits.clear();
            self.selected = 0;
            self.searching = None;
            cx.notify();
            return;
        }
        let repos: Vec<(Arc<Path>, String)> = self
            .repos
            .iter()
            .filter(|repo| self.filter.as_ref().is_none_or(|path| repo.path == *path))
            .map(|repo| (Arc::from(repo.path.as_path()), repo.label.clone()))
            .collect();
        let search = TextSearch::default();
        self.searching = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(pause).await;
            let running = search.0.clone();
            let work = cx.background_spawn(async move {
                let folders: Vec<PathBuf> = repos.iter().map(|(folder, _)| folder.to_path_buf()).collect();
                let (found, cut) = grep::grep_all(&folders, &query, LIMIT, &running);
                (crate::quick_open::found_rows(&repos, found), cut)
            });
            let ((index, hits), cut) = work.await;
            // Held until here: dropped sooner, it would end the search.
            drop(search);
            let _ = this.update(cx, |this, cx| {
                this.indexes.insert(Tab::Contents, Arc::new(index));
                this.hits = hits;
                this.cut = cut;
                this.selected = 0;
                this.searching = None;
                this.scroll.scroll_to_item(0);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Ranks the rows for what's typed; chats also by their text, read after `pause`.
    fn rank(&mut self, pause: Duration, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        let Some(index) = self.active_index() else {
            self.hits.clear();
            self.searching = None;
            cx.notify();
            return;
        };
        let (tab, choosing) = (self.tab, self.choosing_repo);
        let reads_chats = tab == Tab::Conversations && !choosing && !query.trim().is_empty();
        self.searching = Some(cx.spawn(async move |this, cx| {
            if reads_chats {
                cx.background_executor().timer(pause).await;
            }
            let work = cx.background_spawn(async move {
                if !reads_chats {
                    return index.search(&query, LIMIT);
                }
                // The titles are still searched when the text can't be read.
                let chats = find_text(&index.chats(), &query).unwrap_or_default();
                index.search_chats(&query, chats, LIMIT)
            });
            let hits = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.tab == tab && this.choosing_repo == choosing {
                    this.hits = hits;
                    this.selected = 0;
                    this.searching = None;
                    this.scroll.scroll_to_item(0);
                    cx.notify();
                }
            });
        }));
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if tab == self.tab && !self.choosing_repo {
            return;
        }
        self.tab = tab;
        self.choosing_repo = false;
        // The hits are of the rows of the tab before.
        self.hits.clear();
        self.selected = 0;
        self.search(cx);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.hits.is_empty() {
            return;
        }
        self.selected = self.selected.saturating_add_signed(by).min(self.hits.len() - 1);
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing_repo {
            self.choosing_repo = false;
            self.input.update(cx, |input, cx| input.set_value("", window, cx));
            self.hits.clear();
            self.search(cx);
            cx.notify();
        } else {
            self.close(window, cx);
        }
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end(false, window, cx);
    }

    /// Closes the search, a result of it `opened` or not.
    fn end(&mut self, opened: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shown {
            return;
        }
        crate::app_usage::record(Count::Searched { tab: self.tab.counted(), opened });
        self.shown = false;
        self.choosing_repo = false;
        self.searching = None;
        // Not followed while closed: nothing reads the files again for it.
        for repo in &mut self.repos {
            repo.watch = None;
        }
        if let Some(focus) = self.previous_focus.take().filter(|focus| focus.is_rendered(window)) {
            focus.focus(window, cx);
        } else {
            window.blur(cx);
        }
        cx.notify();
    }

    fn choose_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choosing_repo = true;
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.hits.clear();
        self.search(cx);
        cx.notify();
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_at(self.selected, window, cx);
    }

    fn open_at(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.active_index() else { return };
        let Some(row) = self.hits.get(at).and_then(|hit| index.row(hit.index)) else { return };
        match row.target.clone() {
            Target::Repo(repo) => {
                self.filter = repo;
                self.choosing_repo = false;
                self.input.update(cx, |input, cx| input.set_value("", window, cx));
                self.hits.clear();
                self.search(cx);
                cx.notify();
            }
            target => {
                self.end(true, window, cx);
                cx.emit(QuickOpenEvent::Open(target));
            }
        }
    }

    /// The tabs in their order; those there's no room for are in More, whose button is named after
    /// the one shown. Nothing before it moves.
    fn render_tabs(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let room = px(WIDTH).min(window.viewport_size().width) - px(2. + 2. * TAB_PADDING);
        let widths = Tab::ALL.map(|tab| label_width(tab.label(), window, cx) + px(2. * TAB_PADDING));
        let more = label_width("More", window, cx) + px(2. * TAB_PADDING);
        let shown = tabs_that_fit(&widths, more, IconSize::Sm.px() + px(TAB_GAP), room);
        let hidden = &Tab::ALL[shown..];
        let overflow = (!hidden.is_empty()).then(|| {
            let current = hidden.iter().copied().find(|tab| *tab == self.tab && !self.choosing_repo);
            let view = cx.weak_entity();
            let hidden = hidden.to_vec();
            Button::new("quick-open-more-tabs")
                .ghost()
                .small()
                .h(px(28.))
                .px(px(TAB_PADDING))
                .when(current.is_some(), |button| button.bg(theme.accent))
                .accessibility_label("More tabs")
                .child(
                    h_flex()
                        .gap(px(TAB_GAP))
                        .text(Text::Sm, cx)
                        .text_color(if current.is_some() { theme.foreground } else { theme.muted_foreground })
                        .when(current.is_some(), |label| label.font_weight(gpui::FontWeight::MEDIUM))
                        .child(current.map_or("More", Tab::label))
                        .child(icon(IconName::ChevronDown, IconSize::Sm)),
                )
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                    hidden.iter().fold(menu, |menu, &tab| {
                        let view = view.clone();
                        menu.item(PopupMenuItem::new(tab.label()).checked(current == Some(tab)).on_click(
                            move |_, window, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.set_tab(tab, cx);
                                    this.input.update(cx, |input, cx| input.focus(window, cx));
                                });
                            },
                        ))
                    })
                })
        });
        h_flex()
            .h(px(36.))
            .flex_none()
            .px(px(TAB_PADDING))
            .gap(px(TAB_GAP))
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .children(Tab::ALL.into_iter().take(shown).enumerate().map(|(at, tab)| {
                let active = tab == self.tab && !self.choosing_repo;
                div()
                    .id(("quick-open-tab", at))
                    .role(gpui::Role::Tab)
                    .aria_label(SharedString::from(format!("Search {}", tab.label())))
                    .flex_none()
                    // As wide shown as not, so the tabs stay where they are.
                    .w(widths[at])
                    .flex()
                    .justify_center()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text(Text::Sm, cx)
                    .text_color(if active { theme.foreground } else { theme.muted_foreground })
                    .when(active, |tab| tab.bg(theme.accent).font_weight(gpui::FontWeight::MEDIUM))
                    .hover(|style| style.bg(theme.accent))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_tab(tab, cx);
                        this.input.update(cx, |input, cx| input.focus(window, cx));
                    }))
                    .child(tab.label())
            }))
            .children(overflow)
            .into_any_element()
    }

    /// The row of hit `hit`: what it is, with the letters found marked, and where it stands.
    fn render_row(&self, at: usize, hit: &Hit, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let selected = at == self.selected;
        let status = row.status.map(|status| status_icon(status, cx));
        let status = status.or_else(|| row.project.map(|status| project_icon(status, cx)));
        let detail = hit.excerpt.as_ref().unwrap_or(&row.detail);
        // A line of a file, with its place after it: the end of the place says the most.
        let found_line = matches!(row.target, Target::File { line: Some(_), .. });
        h_flex()
            .id(("quick-open-row", at))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from({
                let name = match &row.key {
                    Some(key) => format!("{key} {}", row.title),
                    None => row.title.clone(),
                };
                let name = match &row.repo {
                    Some(repo) => format!("{name} · {repo}"),
                    None => name,
                };
                if found_line || hit.excerpt.is_some() { format!("{name} · {detail}") } else { name }
            }))
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px_2()
            .gap_2()
            .items_center()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |this| this.bg(theme.accent))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected != at {
                    this.selected = at;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| this.open_at(at, window, cx)))
            .children(status.map(|(glyph, color)| div().flex_none().child(icon(glyph, IconSize::Sm).text_color(color))))
            .children(row.host.map(|host| div().flex_none().child(host_mark(host, cx))))
            .children(row.key.as_ref().map(|key| {
                div()
                    .flex_none()
                    .font_family(theme.mono_font_family.clone())
                    .text(Text::Sm, cx)
                    .text_color(theme.muted_foreground)
                    .child(marked(key, &hit.key_marks, cx))
            }))
            .child(
                div()
                    .flex_none()
                    .max_w_2_3()
                    .truncate()
                    .when(found_line, |this| this.font_family(theme.mono_font_family.clone()))
                    .child(marked(&row.title, &hit.title_marks, cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .text(Text::Sm, cx)
                    .text_color(theme.muted_foreground)
                    .children(
                        row.repo.as_ref().map(|repo| {
                            div().flex_none().max_w_1_3().truncate().child(SharedString::from(repo.clone()))
                        }),
                    )
                    .when(row.repo.is_some() && !detail.is_empty(), |this| this.child(div().flex_none().child("·")))
                    .when(!detail.is_empty(), |this| {
                        this.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when(found_line, gpui::Styled::text_ellipsis_start)
                                .child(marked(detail, &hit.detail_marks, cx)),
                        )
                    }),
            )
            .children(row.badge.as_ref().map(|badge| {
                div()
                    .flex_none()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(badge.clone()))
            }))
            .into_any_element()
    }

    /// The results, or why there are none, in the same space.
    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let index = self.active_index();
        let rows: Vec<AnyElement> = match &index {
            Some(index) => self
                .hits
                .iter()
                .enumerate()
                .filter_map(|(at, hit)| Some(self.render_row(at, hit, index.row(hit.index)?, cx)))
                .collect(),
            None => Vec::new(),
        };
        let contents = self.tab == Tab::Contents && !self.choosing_repo;
        let more = contents && self.cut && !rows.is_empty();
        let note = if !rows.is_empty() {
            None
        } else if self.choosing_repo {
            Some("No repos")
        } else if contents && !grep::searchable(&self.input.read(cx).value()) {
            Some("Type at least 2 characters")
        } else if (contents || self.tab == Tab::Conversations) && self.searching.is_some() {
            Some("Searching…")
        } else if self.tab == Tab::Files && index.is_none() {
            Some("Reading files…")
        } else if self.input.read(cx).value().trim().is_empty() {
            Some(match self.tab {
                Tab::Files | Tab::Contents => "No files",
                Tab::Tickets => "No tickets",
                Tab::Documents => "No documents",
                Tab::Reviews => "No pull requests",
                Tab::Conversations => "No conversations",
                Tab::Projects => "No projects",
                Tab::Settings => "No settings",
            })
        } else {
            Some("No matches")
        };
        let list = v_flex()
            .id("quick-open-list")
            .h(px(ROW_HEIGHT * ROWS))
            .flex_none()
            .p_1()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(rows)
            .when(more, |list| {
                let text = "Not all matches are shown";
                list.child(
                    h_flex()
                        .id("quick-open-more")
                        .role(gpui::Role::Status)
                        .aria_label(text)
                        .h(px(ROW_HEIGHT))
                        .flex_none()
                        .px_2()
                        .text(Text::Sm, cx)
                        .text_color(theme.muted_foreground)
                        .child(text),
                )
            });
        match note {
            Some(note) => list
                .items_center()
                .justify_center()
                .text(Text::Sm, cx)
                .text_color(theme.muted_foreground)
                .child(div().id("quick-open-note").role(gpui::Role::Status).aria_label(note).child(note))
                .into_any_element(),
            None => list.into_any_element(),
        }
    }

    /// The repo the files are narrowed to, to change: its slot is there on every tab.
    fn render_repo_chip(&self, cx: &mut Context<Self>) -> AnyElement {
        let name = match &self.filter {
            Some(path) => self.repos.iter().find(|repo| repo.path == *path).map(|repo| repo.label.clone()),
            None => Some("All repos".to_owned()),
        };
        let chip =
            name.filter(|_| matches!(self.tab, Tab::Files | Tab::Contents) && self.repos.len() > 1).map(|name| {
                Button::new("quick-open-repo")
                    .ghost()
                    .small()
                    .icon(icon(IconName::Repo, IconSize::Sm))
                    .label(name)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.choosing_repo {
                            this.escape(window, cx);
                        } else {
                            this.choose_repo(window, cx);
                        }
                        this.input.update(cx, |input, cx| input.focus(window, cx));
                    }))
            });
        div().w(px(180.)).flex_none().flex().justify_end().children(chip).into_any_element()
    }
}

impl Render for QuickOpen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.shown {
            return div().into_any_element();
        }
        let theme = cx.theme().clone();
        div()
            .id("quick-open")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .pt(px(80.))
            .bg(theme.overlay)
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .child(
                v_flex()
                    .id("quick-open-card")
                    .key_context("QuickOpen")
                    .w(px(WIDTH))
                    .max_w_full()
                    .h(px(ROW_HEIGHT * ROWS + 8. + 36. + 44.))
                    .flex_none()
                    .occlude()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow_lg()
                    .overflow_hidden()
                    .text(Text::Sm, cx)
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                        cx.stop_propagation();
                        this.step(-1, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                        cx.stop_propagation();
                        this.step(1, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                        cx.stop_propagation();
                        this.escape(window, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &IndentInline, _, cx| {
                        cx.stop_propagation();
                        this.set_tab(this.tab.next(), cx);
                    }))
                    .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                        cx.stop_propagation();
                        this.set_tab(this.tab.previous(), cx);
                    }))
                    .capture_action(cx.listener(|this, _: &super::QuickOpenNext, _, cx| {
                        cx.stop_propagation();
                        this.step(1, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &super::QuickOpenPrevious, _, cx| {
                        cx.stop_propagation();
                        this.step(-1, cx);
                    }))
                    .child(
                        h_flex()
                            .h(px(44.))
                            .flex_none()
                            .px_2()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.input).appearance(false).prefix(
                                        icon(IconName::Search, IconSize::Sm).text_color(theme.muted_foreground),
                                    ),
                                ),
                            )
                            .child(self.render_repo_chip(cx)),
                    )
                    .child(self.render_tabs(window, cx))
                    .child(self.render_list(cx)),
            )
            .into_any_element()
    }
}

/// How wide a tab's label is at its widest, when it's the one shown.
fn label_width(label: &'static str, window: &Window, cx: &App) -> Pixels {
    let theme = cx.theme();
    let font = gpui::Font { weight: gpui::FontWeight::MEDIUM, ..gpui::font(theme.font_family.clone()) };
    let run = TextRun {
        len: label.len(),
        font,
        color: theme.foreground,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(label.into(), Text::Sm.px(cx), &[run], None).width.ceil()
}

/// How many of the tabs, by their `widths`, fit in `room`. When not all do, the More button after
/// them fits too: `more` wide or as wide as a tab it holds, whose name it takes, and its `caret`.
fn tabs_that_fit(widths: &[Pixels], more: Pixels, caret: Pixels, room: Pixels) -> usize {
    let gap = px(TAB_GAP);
    let taken = |count: usize| widths[..count].iter().fold(px(0.), |sum, width| sum + *width + gap);
    if taken(widths.len()) - gap <= room {
        return widths.len();
    }
    let button = |count: usize| widths[count..].iter().fold(more, |widest, width| widest.max(*width)) + caret;
    (0..widths.len()).rev().find(|count| taken(*count) + button(*count) <= room).unwrap_or(0)
}

/// `path` unless it is the folder of a chat with no repo.
fn repo_of(path: Option<&PathBuf>) -> Option<PathBuf> {
    path.filter(|path| !path.starts_with(ar_store::settings::no_repo_dir())).cloned()
}

impl WorkspaceView {
    /// Opens the search over what's shown, or closes it if it's open.
    pub(super) fn toggle_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_open.read(cx).is_shown() {
            self.quick_open.update(cx, |palette, cx| palette.close(window, cx));
            return;
        }
        let sources = self.quick_sources(cx);
        let primary = self.quick_folder(cx);
        let repos: Vec<(PathBuf, Entity<Folder>)> =
            self.quick_repos().into_iter().map(|repo| (repo.clone(), self.folder(&repo, cx))).collect();
        let changed = self.quick_changed(cx);
        self.quick_open.update(cx, |palette, cx| palette.show(sources, repos, primary, changed, window, cx));
    }

    /// What the pull request on screen changes, while it shows its Files.
    fn quick_changed(&self, cx: &App) -> Option<Changed> {
        let id = self.review_on_screen()?;
        let screen = self.review_page()?.read(cx);
        let review = self.tasks.tasks().review(id).filter(|_| screen.tab == ScreenTab::Files)?;
        Some(Changed { review: id, key: review.key(), repo: review.repo.clone(), paths: screen.changed_paths() })
    }

    /// The folder whose files are searched first: the workspace of the chat on screen, else the repo
    /// the screen is on, else the one last used.
    fn quick_folder(&mut self, cx: &mut Context<Self>) -> Option<Entity<Folder>> {
        if let Some(chat) = self.chat_at_hand() {
            let folder = chat.read(cx).folder().clone();
            if repo_of(Some(&folder.read(cx).path().to_path_buf())).is_some() {
                return Some(folder);
            }
        }
        let tasks = self.tasks.tasks();
        let on_screen = if let Some(id) = self.ticket_on_top() {
            tasks.get_including_deleted(id).and_then(|task| task.repo.clone())
        } else if let Some(id) = self.review_on_screen() {
            tasks.review(id).and_then(|review| review.repo.clone())
        } else {
            self.sidebar.repo_page.as_ref().filter(|_| self.rail() == Rail::Repos).map(|page| page.repo.clone())
        };
        let known = |path: &PathBuf| self.workspace.repos().contains(path);
        let path = repo_of(on_screen.filter(known).as_ref())
            .or_else(|| repo_of(self.workspace.active().map(Path::to_path_buf).as_ref()))?;
        Some(self.folder(&path, cx))
    }

    /// The repos whose files are searched, by name.
    fn quick_repos(&self) -> Vec<PathBuf> {
        let mut repos: Vec<PathBuf> =
            self.workspace.repos().iter().filter(|repo| repo_of(Some(repo)).is_some()).cloned().collect();
        repos.sort_by_key(|repo| path_name(repo).to_lowercase());
        repos
    }

    /// What the tabs but Files find, from what's loaded: nothing is read from elsewhere.
    fn quick_sources(&self, cx: &App) -> Sources {
        let tasks = self.tasks.tasks();
        let repos = self.quick_repos();
        let labels: HashMap<PathBuf, String> =
            repos.iter().cloned().zip(crate::quick_open::repo_labels(&repos)).collect();
        let label = |repo: &Path| labels.get(repo).cloned().unwrap_or_else(|| path_name(repo));
        let mut open: Vec<&ar_tasks::Task> = tasks.all().filter(|task| task.is_open()).collect();
        let mut closed: Vec<&ar_tasks::Task> = tasks.all().filter(|task| !task.is_open()).collect();
        open.sort_by_key(|task| std::cmp::Reverse(task.updated));
        closed.sort_by_key(|task| std::cmp::Reverse(task.updated));
        let row = |task: &ar_tasks::Task| {
            let mut row = Row::new(Target::Ticket(task.id), task.title.clone())
                .key(task.key())
                .status(task.status)
                .words(super::board::search_fields(task).join("\n"));
            if let Some(remote) = &task.remote {
                row = row.host(remote.host);
            }
            if let Some(party) = task.assignee.party() {
                row = row.badge(self.party_name(&party));
            }
            if let Some(repo) = &task.repo {
                row = row.repo(label(repo));
            }
            row
        };
        let deleted = tasks.deleted().into_iter().map(|task| row(task).badge("Deleted").last());
        let tickets = open.into_iter().chain(closed).map(row).chain(deleted).collect();
        let documents = crate::quick_open::document_rows(self.documents.read(cx).for_search());
        // Found one by one, each would be looked for among all its repo's threads.
        let titles = RefCell::new(HashMap::<PathBuf, HashMap<&str, &str>>::new());
        let title = |thread: &ThreadRef| {
            let mut titles = titles.borrow_mut();
            if !titles.contains_key(&thread.repo) {
                let threads = self.workspace.threads(&thread.repo).iter();
                titles.insert(thread.repo.clone(), threads.map(|meta| (&*meta.id, &*meta.title)).collect());
            }
            titles.get(&thread.repo)?.get(&*thread.id).map(|title| (*title).to_owned())
        };
        let inbox = tasks.review_inbox();
        let reviews = [&inbox.waiting_on_you, &inbox.waiting_on_others, &inbox.done]
            .into_iter()
            .flat_map(|reviews| reviews.iter().map(|review| self.titled_review(review, title)))
            .map(|review| {
                let mut row = Row::new(Target::Review(review.id), review.title.clone())
                    .key(review.key.clone())
                    .detail(review.state_label.clone())
                    .words(review.search_fields().join("\n"));
                if let Some(repo) = &review.repo {
                    row = row.repo(repo.clone());
                }
                if let Some(host) = review.host {
                    row = row.host(host);
                }
                row
            })
            .collect();
        let active = self.chat_order(cx).into_iter().map(|(repo, id)| (ThreadRef { repo, id }, false));
        let finished = self.done_conversations(cx).into_iter().map(|(thread, _)| (thread, true));
        let conversations = active
            .chain(finished)
            .filter_map(|(thread, done)| {
                let title = title(&thread)?;
                let repo = repo_of(Some(&thread.repo)).map(|repo| label(&repo));
                let mut row = Row::new(Target::Conversation(thread), title);
                row.repo = repo;
                if done {
                    row = row.badge("Done");
                }
                Some(row)
            })
            .collect();
        let projects = crate::quick_open::project_rows(self.tasks.projects());
        let settings = crate::quick_open::setting_rows(ar_store::settings::schema::defs());
        Sources { tickets, documents, reviews, conversations, projects, settings }
    }

    /// Does what Enter on a row of the search means.
    pub(super) fn open_found(&mut self, event: &QuickOpenEvent, window: &mut Window, cx: &mut Context<Self>) {
        let QuickOpenEvent::Open(target) = event;
        match target.clone() {
            Target::Ticket(id) => self.open_fresh(trail::ticket(id), window, cx),
            Target::Document(id) => self.open_fresh(trail::document(id), window, cx),
            Target::Review(id) => self.open_fresh(trail::pull_request(id), window, cx),
            Target::Conversation(thread) => self.open_thread(&thread.repo, &thread.id, window, cx),
            Target::File { folder, path, line } => self.open_found_file(&folder, path, line, window, cx),
            Target::Project(id) => self.select_project(id, window, cx),
            Target::Setting(id) => self.open_setting(id, window, cx),
            Target::Changed { path, .. } => {
                // The search was over it, and is closed by now.
                if let Some(screen) = self.review_page() {
                    screen.update(cx, |screen, cx| screen.select(&path, cx));
                }
            }
            Target::Repo(_) => {}
        }
    }

    /// Opens a file in the open chat's viewer when the chat works in its folder, else in Repos,
    /// at `line` if one was found in it.
    fn open_found_file(
        &mut self,
        folder: &Path,
        path: String,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let absolute = folder.join(&path);
        if !absolute.is_file() {
            say(Outcome::warning(format!("{path} is gone")), cx);
            return;
        }
        if line.is_none() && super::attachments::is_image(&absolute) {
            super::lightbox::open_file(&absolute, &[], window, cx);
            return;
        }
        if let Some(chat) = self.chat_at_hand().cloned()
            && chat.read(cx).folder().read(cx).path() == folder
        {
            chat.update(cx, |chat, cx| chat.open_file(path, line, cx));
        } else if self.workspace.repos().iter().any(|repo| repo == folder) {
            self.open_repo_file(folder, path, line, cx);
        } else {
            say(Outcome::warning("That folder isn't a repo here"), cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_ticket_is_found_by_all_the_tickets_search_looks_at() {
        let task: ar_tasks::Task = serde_json::from_value(serde_json::json!({
            "id": "t7", "title": "Export the board", "purpose": "As a file", "repo": "/work/site", "status": "done",
            "aliases": ["WW-3"], "assignee": {"type": "bot", "id": "hubie"}, "created_by": {"type": "operator"},
            "created": 1, "updated": 1,
        }))
        .unwrap();
        let row = Row::new(Target::Ticket(task.id), task.title.clone())
            .key(task.key())
            .words(super::super::board::search_fields(&task).join("\n"));
        let index = Index::new(Tab::Tickets, vec![row]);
        for query in ["board", "AH-7", "ww-3", "file", "done", "Hubie", "site", "export hubie done"] {
            assert_eq!(index.search(query, LIMIT).len(), 1, "{query}");
        }
        assert_eq!(index.search("blocked", LIMIT), Vec::<Hit>::new());
    }

    #[test]
    fn tabs_without_room_go_into_more() {
        let widths = [px(40.), px(60.), px(50.), px(100.)];
        let fit = |room| tabs_that_fit(&widths, px(45.), px(18.), px(room));
        // All of them with the gaps between, and no More.
        assert_eq!(fit(262.), 4);
        // More takes the name of the widest it holds.
        assert_eq!(fit(261.), 2, "40 + 60 + 50, three gaps and 118 are 280");
        assert_eq!(fit(226.), 2);
        assert_eq!(fit(225.), 1);
        assert_eq!(fit(10.), 0);
    }
}
