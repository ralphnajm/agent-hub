//! A thread's file viewer: beside the chat, where its work stands
//! (`ui::work_panel`) over what changed in the thread's workspace, its checks,
//! its app and its files; on a page of its own, the file opened from them,
//! as its diff (unified or side by side) or its whole contents with the
//! changes in place. Reviews have their own screen (`ui::pull_request`).
//!
//! A [`Folder`] follows one workspace folder (shared by the threads working
//! in it) and refreshes when files change; each thread has its own
//! [`FilesPanel`], so what it shows stays with the thread.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, UniformListScrollHandle, WeakEntity, Window,
    canvas, div, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_base::SelectableText;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use crate::data::Live;

use crate::ui::app_panel::AppPanel;
use crate::ui::avatar::Who;
use crate::ui::empty::empty_state;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Selectable as _, SidebarRow, Tab as Choice, Tabs, heading_button, text_width};
use crate::ui::repo_graph::NARROW;
use crate::ui::resize_handle::{Split, pane_visible};
use crate::ui::syntax;
use crate::ui::work_panel::WorkPanel;

use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Text, Type, space};
use ar_data::{Actor, Entity as _};
use ar_repo::changes::ChangeKind;
use ar_repo::diff::{DiffLine, FileDiff, LineKind};
use ar_repo::files::{self, Changes, Contents, Entry, FileChange, WorkspaceInfo};
use ar_repo::git::Repo;
use ar_repo::watcher::{self, WatchHandle};
use ar_store::git_data::{self, GitAction, GitState};
use ar_store::processes::Status;
use ar_store::threads::relative_time;
use ar_store::ui_state::Pane;
use ar_syntax::Language;
use ar_syntax::rows::{self as syntax_row, RowHighlights, cached_rows, highlight_rows};

/// The workspace folders made so far, by path. A repo's own folder is kept
/// while the repo is open; any other (a thread's worktree, a chat's own
/// folder) lives only while something shows or uses it (a thread, a file
/// panel, a review), and its watch goes with it.
#[derive(Default)]
pub struct Folders {
    by_path: HashMap<PathBuf, HeldFolder>,
}

struct HeldFolder {
    folder: WeakEntity<Folder>,
    /// Set for a repo's own folder.
    kept: Option<Entity<Folder>>,
}

impl Folders {
    /// The folder `path`, while something has it.
    pub fn get(&self, path: &Path) -> Option<Entity<Folder>> {
        self.by_path.get(path)?.folder.upgrade()
    }

    /// The folder `path`, made when first needed or again once let go; with
    /// `keep`, kept until [`Self::release`].
    pub fn folder(&mut self, path: &Path, keep: bool, cx: &mut App) -> Entity<Folder> {
        self.by_path.retain(|_, held| held.kept.is_some() || held.folder.upgrade().is_some());
        let folder = self.get(path).unwrap_or_else(|| cx.new(|cx| Folder::new(path, cx)));
        let held = self
            .by_path
            .entry(path.to_path_buf())
            .or_insert_with(|| HeldFolder { folder: folder.downgrade(), kept: None });
        held.folder = folder.downgrade();
        if keep {
            held.kept = Some(folder.clone());
        }
        folder
    }

    /// No longer keeps the folder `path`: it goes once nothing uses it.
    pub fn release(&mut self, path: &Path) {
        if let Some(held) = self.by_path.get_mut(path) {
            held.kept = None;
        }
    }
}

/// A workspace folder, its branch and what changed there, kept up to date:
/// as the git connector last read them (`ar_store::git_data`), read again when
/// its files change.
pub struct Folder {
    pub info: WorkspaceInfo,
    pub changes: Changes,
    /// For a linked worktree: whether it could be removed, as last read.
    pub removal: Option<ar_repo::worktree::Removal>,
    /// Every file and folder, for finding them by name; read when first
    /// asked for, and again after files change.
    index: Option<Arc<[Entry]>>,
    /// The files of the index, for telling whether a path names one.
    files: HashSet<String>,
    index_stale: bool,
    indexing: bool,
    listings: HashMap<String, Listing>,
    /// Watches the repository's files, once its git folder is known.
    watch: Option<WatchHandle>,
    _changes_task: Option<Task<()>>,
    /// Hears the watcher, from its own thread.
    changed: async_channel::Sender<()>,
    git: Entity<Live<Option<GitState>>>,
    /// A plain folder, never read as a repository: a chat's with no repo,
    /// even where a repository holds the app's data.
    plain: bool,
}

#[derive(Default)]
struct Listing {
    entries: Option<Arc<[Entry]>>,
    stale: bool,
    task: Option<Task<()>>,
}

struct ListingReady;

/// Its files, or its repository's index or refs, may have changed.
pub struct Touched;

impl gpui::EventEmitter<Touched> for Folder {}

impl gpui::EventEmitter<ListingReady> for Folder {}

impl Folder {
    pub fn new(folder: &Path, cx: &mut Context<Self>) -> Self {
        let plain = folder.starts_with(ar_store::settings::no_repo_dir());
        let id = folder.to_path_buf();
        let git = Live::new(&[GitState::KIND], move |read| git_data::state(read, &id), cx);
        cx.observe(&git, |this: &mut Self, git, cx| {
            if this.plain {
                return;
            }
            if let Some(state) = git.read(cx).get().clone() {
                this.take(state, cx);
            }
        })
        .detach();
        // The watcher reports from its own thread; the folder is read again on the app's.
        let (changed, heard) = async_channel::unbounded::<()>();
        let task = cx.spawn(async move |this, cx| {
            while heard.recv().await.is_ok() {
                if this.update(cx, Self::refresh).is_err() {
                    break;
                }
            }
        });
        let known = git.read(cx).get().clone().filter(|_| !plain);
        let mut this = Self {
            info: WorkspaceInfo {
                folder: folder.to_path_buf(),
                root: None,
                worktree_of: None,
                branch: None,
                base_branch: None,
            },
            changes: Changes::default(),
            removal: None,
            index: None,
            files: HashSet::new(),
            index_stale: false,
            indexing: false,
            listings: HashMap::new(),
            watch: None,
            _changes_task: Some(task),
            changed,
            git,
            plain,
        };
        // What was read last time shows at once; it's read again now.
        if let Some(state) = known {
            this.take(state, cx);
        }
        this.refresh(cx);
        this
    }

    /// Takes what git last said of the folder, and watches its repository once known.
    fn take(&mut self, state: GitState, cx: &mut Context<Self>) {
        if self.watch.is_none()
            && let (Some(root), Some(git_dir)) = (state.info.root.clone(), state.git_dir.clone())
        {
            let sender = self.changed.clone();
            // The shared refs too, in the main checkout as in a linked worktree: a
            // branch moved anywhere (a commit in another worktree, a fetch) is read
            // again, and the reviews on it with it.
            let common_dir = state.info.worktree_of.as_ref().map_or_else(|| git_dir.clone(), |main| main.join(".git"));
            let repo = Repo::new(root, git_dir);
            self.watch = Some(watcher::watch(repo, Some(common_dir), move || {
                let _ = sender.try_send(());
            }));
        }
        self.info = state.info;
        self.changes = state.changes;
        self.removal = state.removal;
        self.files_changed(cx);
    }

    /// Asks for the branch and the changes to be read again (by the git
    /// connector, in the background); they come through the live query.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.plain {
            // No watcher: its files are listed again once asked for.
            self.files_changed(cx);
            return;
        }
        crate::data::apply(Actor::App, GitAction::Ask { folder: self.info.folder.clone() }, cx);
        cx.emit(Touched);
    }

    fn files_changed(&mut self, cx: &mut Context<Self>) {
        self.index_stale = true;
        for listing in self.listings.values_mut() {
            listing.stale = true;
        }
        cx.notify();
    }

    /// Returns the last listing and queues a read when first shown or stale.
    fn entries(&mut self, relative: &str, cx: &mut Context<Self>) -> Option<Arc<[Entry]>> {
        let listing = self.listings.entry(relative.to_owned()).or_default();
        if (listing.entries.is_none() || listing.stale) && listing.task.is_none() {
            listing.stale = false;
            let (folder, git) = (self.info.folder.clone(), !self.plain);
            let path = relative.to_owned();
            let read = path.clone();
            let work = cx.background_spawn(async move { files::list_of(&folder, &read, git).unwrap_or_default() });
            listing.task = Some(cx.spawn(async move |this, cx| {
                let entries = work.await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(listing) = this.listings.get_mut(&path) {
                        listing.entries = Some(entries.into());
                        listing.task = None;
                        cx.emit(ListingReady);
                    }
                });
            }));
        }
        listing.entries.clone()
    }

    pub fn path(&self) -> &Path {
        &self.info.folder
    }

    /// Whether it was found to be in no repository.
    pub fn outside_git(&self, cx: &App) -> bool {
        self.plain || self.git.read(cx).get().as_ref().is_some_and(|state| state.info.root.is_none())
    }

    /// Every file and folder in the workspace, as last read; reads them again
    /// in the background when files changed since, and notifies when done.
    /// `None` until the first read finishes.
    pub fn index(&mut self, cx: &mut Context<Self>) -> Option<Arc<[Entry]>> {
        if (self.index.is_none() || self.index_stale) && !self.indexing {
            self.indexing = true;
            self.index_stale = false;
            let (folder, git) = (self.info.folder.clone(), !self.plain);
            let work = cx.background_spawn(async move { files::index_of(&folder, git) });
            cx.spawn(async move |this, cx| {
                let index = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.indexing = false;
                    match index {
                        Ok(index) => {
                            this.files = index.iter().filter(|entry| !entry.is_dir).map(|e| e.path.clone()).collect();
                            this.index = Some(index.into());
                        }
                        Err(err) => {
                            tracing::warn!("Couldn't list the files of {}: {err:#}", this.info.folder.display());
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        self.index.clone()
    }

    /// Whether `path`, relative to the folder, is one of its files, as last
    /// read by [`Self::index`]; `false` before that.
    pub fn has_file(&self, path: &str) -> bool {
        self.files.contains(path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Changes,
    Checks,
    App,
    Files,
}

impl Tab {
    fn name(self) -> &'static str {
        match self {
            Self::Changes => "changes",
            Self::Checks => "checks",
            Self::App => "app",
            Self::Files => "files",
        }
    }

    fn named(name: &str) -> Self {
        let tabs = [Self::Checks, Self::App, Self::Files];
        tabs.into_iter().find(|tab| tab.name() == name).unwrap_or(Self::Changes)
    }
}

/// Gives the keys back to what had them.
type GiveBack = Rc<dyn Fn(&mut Window, &mut App)>;

/// Where the work of the chat's folder stands, over the tabs.
struct FolderWork {
    panel: Entity<WorkPanel>,
    /// What has the keys once a tab is picked.
    keys: GiveBack,
    _follow: Subscription,
}

/// How an open file shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    /// Its changes only.
    Diff,
    /// The whole file, its changes in place.
    File,
}

/// A line of the file view.
#[derive(Debug, Clone)]
enum Row {
    /// A diff hunk's header.
    Hunk(String),
    Line {
        kind: LineKind,
        old: Option<u32>,
        new: Option<u32>,
        text: String,
    },
    /// Why there's nothing to show.
    Note(&'static str),
}

/// How a file's changes lay out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Removed and added lines one under the other.
    Unified,
    /// The version before on the left, the one now on the right.
    Split,
}

impl Layout {
    fn name(self) -> &'static str {
        match self {
            Self::Unified => "unified",
            Self::Split => "split",
        }
    }

    fn named(name: &str) -> Option<Self> {
        match name {
            "unified" => Some(Self::Unified),
            "split" => Some(Self::Split),
            _ => None,
        }
    }
}

/// The narrowest file view that shows changes side by side, until the user picks a layout.
const SPLIT_WIDTH: f32 = 960.;
/// What a chat's tabs take of their row, with the button at its end.
const TABS_ROOM: Pixels = px(232.);
/// The dot of a file that isn't committed, and of a commit.
const DOT: Pixels = px(6.);
/// The height of a line of the file view.
const ROW_HEIGHT: f32 = 22.;

/// One side of a side-by-side row: a line of the version before or of the one now.
#[derive(Debug, Clone)]
struct Half {
    /// The row of the unified view it is, for its highlights.
    row: usize,
    kind: LineKind,
    /// Its number on its side.
    number: Option<u32>,
    /// Its number in the file now, if it's still there.
    new: Option<u32>,
    text: String,
}

/// A line of the side-by-side view.
#[derive(Debug, Clone)]
enum SplitRow {
    Hunk(String),
    /// The lines beside each other; `None` where a side has none.
    Pair(Option<Half>, Option<Half>),
    Note(&'static str),
}

impl SplitRow {
    /// The line of the file now that the row shows, if any.
    fn line(&self) -> Option<u32> {
        match self {
            Self::Pair(old, new) => new.as_ref().and_then(|half| half.new).or_else(|| old.as_ref()?.new),
            _ => None,
        }
    }
}

/// Lays `rows` out side by side: unchanged lines beside themselves, and each
/// run of removed lines beside the added lines that follow it.
fn split_rows(rows: &[Row]) -> Vec<SplitRow> {
    fn flush(run: &mut Vec<DiffLine>, at: &mut Vec<usize>, out: &mut Vec<SplitRow>) {
        for (old, new) in ar_repo::split::pairs(run) {
            let half = |index: Option<usize>, left: bool| {
                index.map(|index| {
                    let line = &run[index];
                    Half {
                        row: at[index],
                        kind: line.kind,
                        number: if left { line.old_no.or(line.new_no) } else { line.new_no },
                        new: line.new_no,
                        text: line.text.clone(),
                    }
                })
            };
            out.push(SplitRow::Pair(half(old, true), half(new, false)));
        }
        run.clear();
        at.clear();
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut run = Vec::new();
    let mut at = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        match row {
            Row::Line { kind, old, new, text } => {
                run.push(DiffLine { kind: *kind, old_no: *old, new_no: *new, text: text.clone() });
                at.push(index);
            }
            Row::Hunk(header) => {
                flush(&mut run, &mut at, &mut out);
                out.push(SplitRow::Hunk(header.clone()));
            }
            Row::Note(note) => {
                flush(&mut run, &mut at, &mut out);
                out.push(SplitRow::Note(note));
            }
        }
    }
    flush(&mut run, &mut at, &mut out);
    out
}

struct OpenFile {
    path: String,
    mode: Mode,
    /// The way the user asked to see it, if they picked one; else the diff when there is one.
    requested: Option<Mode>,
    rows: Arc<Vec<Row>>,
    /// The rows' syntax highlights, once ready.
    highlights: Option<Arc<RowHighlights>>,
    /// The same rows side by side.
    split: Rc<Vec<SplitRow>>,
    /// Whether any row is added or removed, so that a side-by-side layout means something.
    has_changes: bool,
    /// The line to bring into view once shown.
    line: Option<u32>,
}

/// How wide the lines added and removed are in a list of files, so that they line up: as the widest of each.
#[derive(Clone, Copy)]
struct Columns {
    added: Pixels,
    removed: Pixels,
}

impl Columns {
    fn of_all(files: &[FileChange], window: &Window, cx: &App) -> Self {
        let widest = |most: Option<u32>, sign: &str| {
            let most = most.filter(|most| *most > 0);
            most.map_or(px(0.), |most| text_width(&format!("{sign}{most}").into(), Type::Meta, window, cx))
        };
        Self {
            added: widest(files.iter().map(|file| file.additions).max(), "+"),
            removed: widest(files.iter().map(|file| file.deletions).max(), "-"),
        }
    }

    /// The place of a file's added or removed lines, empty where there are none.
    fn cell(width: Pixels, count: u32, sign: &str, color: Hsla, cx: &App) -> gpui::Div {
        let cell = div().flex_none().w(width).text_right().typeset(Type::Meta, cx).text_color(color);
        cell.when(count > 0, |cell| cell.child(SharedString::from(format!("{sign}{count}"))))
    }

    fn render(self, file: &FileChange, cx: &App) -> impl IntoElement + use<> {
        let (theme, none) = (cx.theme(), px(0.));
        let added = Self::cell(self.added, file.additions, "+", theme.success, cx);
        let removed = Self::cell(self.removed, file.deletions, "-", theme.danger, cx);
        h_flex()
            .flex_none()
            .gap(space::S)
            .children((self.added > none).then_some(added))
            .children((self.removed > none).then_some(removed))
    }
}

/// What a [`FilesPanel`] tells whoever shows it.
pub enum FileEvent {
    /// The file at this path was opened, from the panel's lists or a link in the chat.
    Opened(String),
    /// The user went on to this changed file from the one before or after it.
    Stepped(String),
    /// The user wants the history of the file at this path.
    History(String),
}

impl gpui::EventEmitter<FileEvent> for FilesPanel {}

/// A thread's file viewer, or a repo's in Repos.
pub struct FilesPanel {
    folder: Entity<Folder>,
    tab: Tab,
    /// The keyboard on the tabs.
    tabs_focus: FocusHandle,
    expanded: BTreeSet<String>,
    open: Option<OpenFile>,
    scroll: UniformListScrollHandle,
    /// The line to bring into view once the open file is drawn, and where.
    scroll_to: Option<(u32, ScrollStrategy)>,
    /// The layout the user picked; else side by side when the view is wide enough.
    layout: Option<Layout>,
    /// The measured width of the file view, excluding the side panels.
    view_width: Pixels,
    /// The open file's view, for its keys; focused when a file opens.
    focus: FocusHandle,
    want_focus: bool,
    /// The header's choices, Diff or File and the layout, which the arrows move in.
    modes: FocusHandle,
    layouts: FocusHandle,
    subscriptions: [Subscription; 2],
    /// Highlighting the open file, off the UI thread.
    highlighting: Option<Task<()>>,
    /// How the file open before a restart showed, and the row at its top, until it opens again.
    left: Option<(String, usize)>,
    /// The app of the chat's folder, for a chat in a repo.
    app: Option<(Entity<AppPanel>, Subscription)>,
    /// Where the chat's work stands, for a chat in a repo.
    work: Option<FolderWork>,
    /// Whether it leads to files' histories ([`FileEvent::History`]), as a repo's does.
    histories: bool,
}

impl FilesPanel {
    pub fn new(folder: Entity<Folder>, cx: &mut Context<Self>) -> Self {
        let subscriptions = Self::follow(&folder, cx);
        Self {
            folder,
            tab: Tab::Changes,
            tabs_focus: cx.focus_handle(),
            expanded: BTreeSet::new(),
            open: None,
            scroll: UniformListScrollHandle::new(),
            scroll_to: None,
            layout: None,
            view_width: Pixels::ZERO,
            focus: cx.focus_handle(),
            want_focus: false,
            modes: cx.focus_handle(),
            layouts: cx.focus_handle(),
            subscriptions,
            highlighting: None,
            left: None,
            app: None,
            work: None,
            histories: false,
        }
    }

    fn follow(folder: &Entity<Folder>, cx: &mut Context<Self>) -> [Subscription; 2] {
        [
            cx.observe(folder, |this, _, cx| {
                if let Some(open) = &this.open {
                    let (path, line) = (open.path.clone(), open.line);
                    let requested = open.requested.clone();
                    this.show(path, requested, line, cx);
                }
                cx.notify();
            }),
            cx.subscribe(folder, |_, _, _: &ListingReady, cx| cx.notify()),
        ]
    }

    /// Shows the files of `folder` instead, as when the thread moves to a worktree.
    pub fn set_folder(&mut self, folder: Entity<Folder>, cx: &mut Context<Self>) {
        self.subscriptions = Self::follow(&folder, cx);
        if let Some((app, _)) = &self.app {
            app.update(cx, |app, cx| app.set_folder(&folder, cx));
        }
        if let Some(work) = &self.work {
            work.panel.update(cx, |panel, cx| panel.set_folder(folder.clone(), cx));
        }
        self.folder = folder;
        self.expanded.clear();
        self.open = None;
        cx.notify();
    }

    /// Gives it a tab for the folder's app.
    pub fn show_app(&mut self, app: Entity<AppPanel>, cx: &mut Context<Self>) {
        let follow = cx.observe(&app, |_, _, cx| cx.notify());
        self.app = Some((app, follow));
    }

    /// Has it say where the chat's work stands, over its tabs, with a tab for the checks. A tab picked gives the keys
    /// back with `keys`.
    pub fn show_work(
        &mut self,
        panel: Entity<WorkPanel>,
        keys: impl Fn(&mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let follow = cx.observe(&panel, |_, _, cx| cx.notify());
        self.work = Some(FolderWork { panel, keys: Rc::new(keys), _follow: follow });
    }

    /// Where the chat's work stands and what's next, for the title bar.
    pub fn compact_work(&self, cx: &mut App) -> Option<AnyElement> {
        self.work.as_ref()?.panel.update(cx, WorkPanel::compact)
    }

    /// The tab shown: the app's and the checks' only while the chat has them.
    fn shown(&self, cx: &App) -> Tab {
        let there = match self.tab {
            Tab::App => self.app.as_ref().is_some_and(|(app, _)| app.read(cx).waits(cx).is_none()),
            Tab::Checks => self.work.is_some(),
            Tab::Changes | Tab::Files => true,
        };
        if there { self.tab } else { Tab::Changes }
    }

    /// Whether it's on the folder's app.
    pub fn on_app(&self, cx: &App) -> bool {
        self.shown(cx) == Tab::App
    }

    /// Has it lead to files' histories.
    pub fn lead_to_histories(&mut self) {
        self.histories = true;
    }

    /// The folders open in the tree, by their paths.
    pub fn expanded(&self) -> &BTreeSet<String> {
        &self.expanded
    }

    /// Opens the folders `paths` in the tree.
    pub fn expand(&mut self, paths: impl IntoIterator<Item = String>, cx: &mut Context<Self>) {
        self.expanded.extend(paths);
        cx.notify();
    }

    /// Whether a file is open.
    pub fn has_open(&self) -> bool {
        self.open.is_some()
    }

    /// What the open file's keys go to.
    pub fn focus_file(&self) -> &FocusHandle {
        &self.focus
    }

    /// Gives the open file the keys now, rather than once it's drawn.
    pub fn take_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.want_focus = false;
        self.focus.focus(window, cx);
    }

    /// Closes the open file.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        self.scroll_to = None;
        cx.notify();
    }

    /// Where the viewer is, to open it there again: its tab, and how the open file shows.
    pub fn place(&self, panel_hidden: bool) -> ar_store::ui_state::FileViewer {
        ar_store::ui_state::FileViewer {
            tab: self.tab.name().to_owned(),
            mode: match (&self.open, &self.left) {
                (Some(OpenFile { mode: Mode::File, .. }), _) => "file".to_owned(),
                (None, Some((mode, _))) => mode.clone(),
                _ => "diff".to_owned(),
            },
            top: if self.open.is_some() {
                let state = self.scroll.0.borrow();
                state
                    .deferred_scroll_to_item
                    .as_ref()
                    .map_or_else(|| state.base_handle.logical_scroll_top().0, |to| to.item_index)
            } else {
                self.left.as_ref().map_or(0, |(_, top)| *top)
            },
            layout: self.layout.map_or_default(|layout| layout.name().to_owned()),
            panel_hidden,
        }
    }

    /// Puts the viewer as `place` says, as [`Self::place`] gave it. The file it had open opens with
    /// [`Self::open_again`], once its page shows.
    pub fn go_to(&mut self, place: &ar_store::ui_state::FileViewer, cx: &mut Context<Self>) {
        self.tab = Tab::named(&place.tab);
        self.layout = Layout::named(&place.layout);
        self.left = Some((place.mode.clone(), place.top));
        cx.notify();
    }

    /// Opens `path` as it was left, when its page shows again after a restart.
    pub fn open_again(&mut self, path: String, cx: &mut Context<Self>) {
        let (mode, top) = self.left.take().unwrap_or_default();
        self.show(path, (mode == "file").then_some(Mode::File), None, cx);
        if top > 0 {
            self.scroll.scroll_to_item(top, ScrollStrategy::Top);
        }
    }

    /// [`Self::reveal`] for a click in the chat, whoever shows the file hears of it.
    pub fn open(&mut self, path: String, line: Option<u32>, cx: &mut Context<Self>) {
        self.reveal(path.clone(), line, cx);
        cx.emit(FileEvent::Opened(path));
    }

    /// Opens `path`, on its diff if it changed (unless `line` isn't in it), scrolled to `line`.
    pub fn reveal(&mut self, path: String, line: Option<u32>, cx: &mut Context<Self>) {
        self.show(path, None, line, cx);
    }

    fn pick_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let absolute = self.folder.read(cx).path().join(path);
        if super::attachments::is_image(&absolute) && absolute.is_file() {
            super::lightbox::open_file(&absolute, &[], window, cx);
        } else {
            self.open(path.to_owned(), None, cx);
        }
    }

    fn show(&mut self, path: String, requested: Option<Mode>, line: Option<u32>, cx: &mut Context<Self>) {
        let folder = self.folder.read(cx);
        let diff = self.diff_of(&folder.changes, &path);
        let mode = match &requested {
            Some(Mode::File) => Mode::File,
            // The line asked for is among those the diff leaves out.
            None if line.is_some_and(|line| diff.is_some_and(|diff| !has_line(diff, line))) => Mode::File,
            _ if diff.is_some() => Mode::Diff,
            _ => Mode::File,
        };
        let rows = match &mode {
            Mode::Diff => diff.map_or_else(|| whole_rows(folder.path(), &path, None), diff_rows),
            Mode::File => whole_rows(folder.path(), &path, diff),
        };
        // Opening another file takes the keys, for Esc and [ ].
        if self.open.as_ref().is_none_or(|open| open.path != path) {
            self.want_focus = true;
            if line.is_none() {
                self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
        }
        self.scroll_to = line.map(|line| (line, ScrollStrategy::Center));
        let has_changes =
            rows.iter().any(|row| matches!(row, Row::Line { kind: LineKind::Added | LineKind::Removed, .. }));
        let split = Rc::new(split_rows(&rows));
        let rows = Arc::new(rows);
        // Highlighted at once when this version was before, else off the UI thread.
        let language = syntax_language(&path, &rows);
        let highlights = language.and_then(|language| cached_rows(language, &syntax_rows(&rows)).map(Arc::new));
        self.highlighting = None;
        if let (Some(language), None) = (language, &highlights) {
            let shown = rows.clone();
            let work = cx.background_spawn(async move { highlight_rows(language, &syntax_rows(&shown)) });
            let shown = rows.clone();
            self.highlighting = Some(cx.spawn(async move |this, cx| {
                let highlights = work.await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(open) = this.open.as_mut().filter(|open| Arc::ptr_eq(&open.rows, &shown)) {
                        open.highlights = Some(Arc::new(highlights));
                        cx.notify();
                    }
                });
            }));
        }
        self.open = Some(OpenFile { path, mode, requested, rows, highlights, split, has_changes, line });
        cx.notify();
    }

    /// Opens the changed file `delta` places from the open one, in the order of
    /// the list of changes.
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let (at, count) = self.changed_position(self.open_path(), cx);
        let next = match at {
            Some(at) => at.checked_add_signed(delta),
            None if delta > 0 => Some(0),
            None => count.checked_sub(1),
        };
        let Some(path) = next.and_then(|next| self.files(cx).get(next)).map(|f| f.path.clone()) else {
            return;
        };
        // How it shows stays, unless it's since a version of the file left.
        let requested = self.open.as_ref().and_then(|open| open.requested.clone()).filter(|mode| *mode == Mode::File);
        self.show(path.clone(), requested, None, cx);
        cx.emit(FileEvent::Stepped(path));
    }

    /// The place of `path` among the changed files, and how many there are.
    fn changed_position(&self, path: Option<&str>, cx: &App) -> (Option<usize>, usize) {
        let files = self.files(cx);
        let at = path.and_then(|path| files.iter().position(|file| file.path == path));
        (at, files.len())
    }

    /// The layout `open` shows in.
    fn layout_of(&self, open: &OpenFile) -> Layout {
        match self.layout {
            _ if !open.has_changes => Layout::Unified,
            Some(layout) => layout,
            None if self.view_width >= px(SPLIT_WIDTH) => Layout::Split,
            None => Layout::Unified,
        }
    }

    /// Shows the open file in `layout`, keeping the line at the top in view.
    fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        if let Some(open) = &self.open {
            let top = self.scroll.0.borrow().base_handle.logical_scroll_top().0;
            let line = match self.layout_of(open) {
                Layout::Unified => open.rows.iter().skip(top).find_map(|row| match row {
                    Row::Line { new, .. } => *new,
                    _ => None,
                }),
                Layout::Split => open.split.iter().skip(top).find_map(SplitRow::line),
            };
            if let Some(line) = line {
                self.scroll_to = Some((line, ScrollStrategy::Top));
            }
        }
        self.layout = Some(layout);
        cx.notify();
    }

    fn toggle_dir(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.expanded.remove(&path) {
            self.expanded.insert(path);
        }
        cx.notify();
    }

    /// The tree's visible rows, with a placeholder wherever a listing is pending.
    fn tree(&self, relative: &str, depth: usize, rows: &mut Vec<(usize, Option<Entry>)>, cx: &mut App) {
        if let Some(entries) = self.folder.update(cx, |folder, cx| folder.entries(relative, cx)) {
            for entry in &*entries {
                rows.push((depth, Some(entry.clone())));
                if entry.is_dir && self.expanded.contains(&entry.path) {
                    self.tree(&entry.path, depth + 1, rows, cx);
                }
            }
        } else {
            rows.push((depth, None));
        }
    }

    /// The open file's path.
    pub fn open_path(&self) -> Option<&str> {
        self.open.as_ref().map(|open| open.path.as_str())
    }

    /// The files listed as changed: the whole work of a chat, committed or not, and in Repos what isn't.
    fn files<'a>(&self, cx: &'a App) -> &'a [FileChange] {
        let changes = &self.folder.read(cx).changes;
        if self.histories { &changes.files } else { changes.work_files() }
    }

    /// What changed in `path`, of those.
    fn diff_of<'a>(&self, changes: &'a Changes, path: &str) -> Option<&'a FileDiff> {
        if self.histories { changes.diff(path) } else { changes.work_diff(path) }
    }

    /// The commits since the base branch, newest first, on the line they make.
    fn render_commits(&self, cx: &App) -> Option<AnyElement> {
        let theme = cx.theme();
        let commits = &self.folder.read(cx).changes.commits;
        let (last, now) = (commits.len().checked_sub(1)?, crate::clock::now());
        let rows = commits.iter().enumerate().map(|(index, commit)| {
            let subject = SharedString::from(commit.subject.clone());
            let name = crate::ui::avatar::name(Who::commit(&commit.author, &commit.email), cx);
            let tip = SharedString::from(format!("{subject}\n{name} · {}", commit.short_id()));
            let line = |shown: bool| div().w(px(1.)).flex_1().when(shown, |line| line.bg(theme.primary));
            h_flex()
                .id(("work-commit", index))
                .role(gpui::Role::ListItem)
                .aria_label(subject.clone())
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .h(RowHeight::Heading.px(cx))
                .px(space::S)
                .gap(space::S)
                .child(
                    v_flex()
                        .flex_none()
                        .w(IconSize::Md.px())
                        .h_full()
                        .items_center()
                        .child(line(index > 0))
                        .child(div().flex_none().size(DOT).rounded_full().bg(theme.primary))
                        .child(line(index < last)),
                )
                .child(div().flex_1().min_w_0().truncate().child(subject))
                .child(
                    div()
                        .flex_none()
                        .typeset(Type::Meta, cx)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(relative_time(now, commit.time))),
                )
        });
        let column = v_flex().id("work-commits").role(gpui::Role::List).aria_label("Commits").children(rows);
        Some(column.into_any_element())
    }

    /// A changed file: what became of it by its icon, its name and folder, a dot while it isn't committed, and its
    /// lines.
    fn render_change(&self, index: usize, file: &FileChange, lines: Columns, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (dir, name) = split_path(&file.path);
        let uncommitted = self.folder.read(cx).changes.is_uncommitted(&file.path);
        let label = format!("{}, {}", file.path, file.kind.label().to_lowercase());
        let label = if uncommitted { format!("{label}, not committed") } else { label };
        let glyph = match file.kind {
            ChangeKind::Added => IconName::FilePlus,
            ChangeKind::Deleted => IconName::FileMinus,
            ChangeKind::Modified | ChangeKind::Renamed => IconName::File,
        };
        let path = file.path.clone();
        let dot = div().id(("uncommitted", index)).flex_none().size(DOT).when(uncommitted, |dot| {
            dot.rounded_full().bg(theme.warning).tooltip(|window, cx| Tooltip::new("Not committed").build(window, cx))
        });
        h_flex()
            .id(("change", index))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(label))
            .h(RowHeight::Heading.px(cx))
            .px(space::S)
            .gap(space::S)
            .rounded(theme.radius)
            .cursor_pointer()
            .selectable(self.open_path() == Some(file.path.as_str()), cx)
            .on_click(cx.listener(move |this, _, window, cx| this.pick_file(&path, window, cx)))
            .child(icon(glyph, IconSize::Md).flex_none().text_color(kind_color(file.kind, cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(space::S)
                    .child(div().flex_shrink_0().max_w_full().truncate().child(SharedString::from(name)))
                    .child(
                        div().min_w_0().truncate().text_color(theme.muted_foreground).child(SharedString::from(dir)),
                    ),
            )
            .child(dot)
            .child(lines.render(file, cx))
            .into_any_element()
    }

    fn render_changes(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let files = self.files(cx).to_vec();
        let commits = self.render_commits(cx);
        if files.is_empty() && commits.is_none() {
            let branch = self.folder.read(cx).info.branch.clone();
            let empty = empty_state(IconName::PlusMinus, "No changes", None, branch, cx);
            let said = div().id("no-changes").role(gpui::Role::Status).aria_label("No changes");
            return said.size_full().child(empty).into_any_element();
        }
        let line = !files.is_empty() && commits.is_some();
        let border = cx.theme().border;
        let lines = Columns::of_all(&files, window, cx);
        let rows: Vec<_> =
            files.iter().enumerate().map(|(index, file)| self.render_change(index, file, lines, cx)).collect();
        v_flex()
            .id("changes")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .when(line, |list| list.child(div().flex_none().h(px(1.)).mx(space::S).my(space::M).bg(border)))
            .children(commits)
            .into_any_element()
    }

    fn render_files(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.render_tree(false, true, cx);
        if rows.is_empty() {
            return empty_state(IconName::FileTree, "No files", None, None, cx).into_any_element();
        }
        v_flex().id("tree").size_full().overflow_y_scroll().children(rows).into_any_element()
    }

    /// The rows of the file tree, its open folders' entries under them,
    /// indented: a folder's row opens or closes it, a file's opens it. In a
    /// `sidebar` they're its rows, under the repo's. `mark_open` marks the open file's row. Folders are read
    /// when first shown, without what git ignores.
    pub fn render_tree(&mut self, sidebar: bool, mark_open: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let mut rows = Vec::new();
        self.tree("", usize::from(sidebar), &mut rows, cx);
        let changed = self.files(cx).to_vec();
        let open = self.open_path().filter(|_| mark_open).map(str::to_owned);
        let items = rows.into_iter().enumerate().map(|(index, (depth, entry))| {
            #[allow(clippy::cast_precision_loss)]
            let indent = px(8. + depth as f32 * 14.);
            let Some(entry) = entry else {
                if sidebar {
                    let row = SidebarRow::new(("loading-folder", index), "Loading…").depth(depth).keys_in_list();
                    let row = row.build(cx).role(gpui::Role::Status).cursor_default();
                    return row.text_color(theme.muted_foreground).into_any_element();
                }
                return h_flex()
                    .id(("loading-folder", index))
                    .role(gpui::Role::Status)
                    .aria_label("Loading…")
                    .pl(indent)
                    .h_7()
                    .text_color(theme.muted_foreground)
                    .child("Loading…")
                    .into_any_element();
            };
            let expanded = self.expanded.contains(&entry.path);
            let kind = changed.iter().find(|file| file.path == entry.path).map(|file| file.kind);
            // A folder holding changes is marked too.
            let holds_changes =
                entry.is_dir && changed.iter().any(|file| file.path.starts_with(&format!("{}/", entry.path)));
            let path = entry.path.clone();
            let history = (self.histories && !entry.is_dir).then(|| (cx.weak_entity(), entry.path.clone()));
            let glyph = match (entry.is_dir, expanded) {
                (true, true) => IconName::ChevronDown,
                (true, false) => IconName::ChevronRight,
                (false, _) => IconName::File,
            };
            let name = SharedString::from(entry.name.clone());
            let selected = !entry.is_dir && open.as_deref() == Some(entry.path.as_str());
            let color = kind.map(|kind| kind_color(kind, cx)).or(holds_changes.then_some(theme.warning));
            let badge = kind.map(|kind| kind_badge(kind, cx));
            let glyph = icon(glyph, IconSize::Sm);
            let row = if sidebar {
                let mut row = SidebarRow::new(("file", index), name).depth(depth).selected(selected).leading(glyph);
                if let Some(color) = color {
                    row = row.color(color);
                }
                if let Some(badge) = badge {
                    row = row.trailing(badge);
                }
                row.build(cx)
            } else {
                h_flex()
                    .id(("file", index))
                    .aria_label(name.clone())
                    .pl(indent)
                    .pr_2()
                    .h_7()
                    .gap_1p5()
                    .rounded_md()
                    .cursor_pointer()
                    .selectable(selected, cx)
                    .child(glyph.text_color(theme.muted_foreground))
                    .child(div().flex_1().min_w_0().truncate().when_some(color, gpui::Styled::text_color).child(name))
                    .children(badge)
            };
            let row = row.role(gpui::Role::TreeItem).on_click(cx.listener(move |this, _, window, cx| {
                if entry.is_dir {
                    this.toggle_dir(path.clone(), cx);
                } else {
                    this.pick_file(&path, window, cx);
                }
            }));
            let Some((view, path)) = history else { return row.into_any_element() };
            row.context_menu(move |menu, _, _| {
                let (view, path) = (view.clone(), path.clone());
                menu.item(history_item(move |cx| {
                    let _ = view.update(cx, |_, cx| cx.emit(FileEvent::History(path.clone())));
                }))
            })
            .into_any_element()
        });
        items.collect()
    }

    /// The open file: a header with its place among the changes and how it
    /// shows, and its lines. `None` with no file open.
    pub fn render_file(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if std::mem::take(&mut self.want_focus) && !window.has_focused_input(cx) {
            self.focus.focus(window, cx);
        }
        let open = self.open.take()?;
        let element = self.render_open(&open, window, cx);
        self.open = Some(open);
        Some(element)
    }

    /// The one row over the open file: its path, then how it shows, and the ways to the other changed
    /// files, whose arrows are always in the same place.
    fn render_header(&self, open: &OpenFile, layout: Layout, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        const MODES: [Mode; 2] = [Mode::Diff, Mode::File];
        const LAYOUTS: [Layout; 2] = [Layout::Unified, Layout::Split];
        // Not measured yet, it has the room it mostly has.
        let narrow = self.view_width > px(0.) && self.view_width < px(NARROW);
        let changed = self.diff_of(&self.folder.read(cx).changes, &open.path).is_some();
        let modes = changed.then(|| {
            let (view, path) = (cx.weak_entity(), open.path.clone());
            let choices = vec![Choice::label("mode-diff", "Diff", "Diff"), Choice::label("mode-file", "File", "File")];
            let selected = MODES.iter().position(|mode| *mode == open.mode).unwrap_or_default();
            Tabs::new("file-modes", self.modes.clone(), choices, selected, move |index, _, cx| {
                let _ = view.update(cx, |this, cx| this.show(path.clone(), Some(MODES[index].clone()), None, cx));
            })
        });
        let layouts = open.has_changes.then(|| {
            let view = cx.weak_entity();
            let choices = vec![
                Choice::icon("layout-unified", "Unified", IconName::Rows2),
                Choice::icon("layout-split", "Side by side", IconName::Columns2),
            ];
            let selected = LAYOUTS.iter().position(|one| *one == layout).unwrap_or_default();
            Tabs::new("file-layouts", self.layouts.clone(), choices, selected, move |index, _, cx| {
                let _ = view.update(cx, |this, cx| this.set_layout(LAYOUTS[index], cx));
            })
        });
        let history = (self.histories && !pane_visible(Pane::RepoHistory)).then(|| {
            let path = open.path.clone();
            history_button(
                narrow,
                cx.listener(move |_, _, _, cx| {
                    cx.emit(FileEvent::History(path.clone()));
                }),
            )
        });
        let absolute = self.folder.read(cx).path().join(&open.path);
        let preview = (super::attachments::is_image(&absolute) && absolute.is_file()).then(|| {
            header_button("preview-file-image", IconName::Image, "Preview image", narrow)
                .on_click(move |_, window, cx| super::lightbox::open_file(&absolute, &[], window, cx))
        });
        file_header("open-file-name", &open.path, None, cx)
            .children(preview)
            .children(modes)
            .children(layouts)
            .children(history)
            .children(self.render_steps(open, narrow, window, cx))
            .into_any_element()
    }

    /// The ways to the changed files before and after `open`, and its place among them where there's room.
    fn render_steps(
        &self,
        open: &OpenFile,
        narrow: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (at, count) = self.changed_position(Some(&open.path), cx);
        if count == 0 {
            return None;
        }
        let place = at.filter(|_| !narrow).map(|at| {
            let of = |at: usize| SharedString::from(format!("{at} of {count}"));
            div()
                .min_w(text_width(&of(count), Type::Meta, window, cx))
                .text_right()
                .typeset(Type::Meta, cx)
                .text_color(cx.theme().muted_foreground)
                .child(of(at + 1))
        });
        let steps = h_flex()
            .flex_none()
            .gap(space::XS)
            .children(place)
            .child(
                heading_button("previous-file", IconName::ChevronUp, "Previous changed file")
                    .tooltip("Previous changed file  [")
                    .disabled(at.is_some_and(|at| at == 0))
                    .on_click(cx.listener(|this, _, _, cx| this.step(-1, cx))),
            )
            .child(
                heading_button("next-file", IconName::ChevronDown, "Next changed file")
                    .tooltip("Next changed file  ]")
                    .disabled(at.is_some_and(|at| at + 1 == count))
                    .on_click(cx.listener(|this, _, _, cx| this.step(1, cx))),
            );
        Some(steps.into_any_element())
    }

    #[allow(clippy::too_many_lines)]
    fn render_open(&mut self, open: &OpenFile, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let layout = self.layout_of(open);

        // The line asked for, brought into view now that the layout is known.
        if let Some((line, strategy)) = self.scroll_to.take() {
            let index = match layout {
                Layout::Unified => {
                    open.rows.iter().position(|row| matches!(row, Row::Line { new, .. } if *new == Some(line)))
                }
                Layout::Split => open.split.iter().position(|row| row.line() == Some(line)),
            };
            if let Some(index) = index {
                self.scroll.scroll_to_item(index, strategy);
            }
        }

        let header = self.render_header(open, layout, window, cx);

        let line = open.line;
        let (list, split) = match layout {
            Layout::Unified => {
                let rows = open.rows.clone();
                let highlights = open.highlights.clone();
                // A file without changes has only its lines' numbers now.
                let old_numbers = open.has_changes || open.mode != Mode::File;
                let list = uniform_list("file-lines", rows.len(), move |range, _, cx| {
                    let started = std::time::Instant::now();
                    let shown = range
                        .map(|index| render_row(&rows[index], highlights.as_deref(), line, old_numbers, index, cx))
                        .collect();
                    log_timing(started, highlights.is_some());
                    shown
                });
                (list, None)
            }
            Layout::Split => {
                let split = Split::diff(self.view_width, window, cx);
                let old_width = split.width;
                let rows = open.split.clone();
                let highlights = open.highlights.clone();
                let list = uniform_list("file-pairs", rows.len(), move |range, _, cx| {
                    range
                        .map(|index| match &rows[index] {
                            SplitRow::Hunk(header) => {
                                render_row(&Row::Hunk(header.clone()), None, None, true, index, cx)
                            }
                            SplitRow::Note(note) => render_row(&Row::Note(note), None, None, true, index, cx),
                            SplitRow::Pair(old, new) => {
                                let side = |half: Option<&Half>, id: &'static str| {
                                    render_half(half, highlights.as_deref(), line, (id, index), cx)
                                };
                                h_flex()
                                    .w_full()
                                    .h(px(ROW_HEIGHT))
                                    .child(
                                        div()
                                            .w(old_width)
                                            .flex_none()
                                            .h_full()
                                            .overflow_hidden()
                                            .child(side(old.as_ref(), "old-line")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .overflow_hidden()
                                            .border_l_1()
                                            .border_color(cx.theme().border)
                                            .child(side(new.as_ref(), "new-line")),
                                    )
                                    .into_any_element()
                            }
                        })
                        .collect()
                });
                (list, Some(split))
            }
        };
        let list = list.track_scroll(&self.scroll).size_full();
        // The available width controls the automatic layout and the two column limits.
        let entity = cx.entity().downgrade();
        let previous_width = self.view_width;
        let measure = canvas(
            move |bounds, window, cx| {
                let width = bounds.size.width;
                if width != previous_width {
                    window.defer(cx, move |_, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.view_width = width;
                            cx.notify();
                        });
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();

        v_flex()
            .id("file-view")
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers != gpui::Modifiers::default()
                    || window.has_focused_input(cx)
                    || window.has_active_dialog(cx)
                {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "[" => this.step(-1, cx),
                    "]" => this.step(1, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .text(Text::Sm, cx)
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .font_family(theme.mono_font_family.clone())
                    .child(measure)
                    .child(list)
                    .when_some(split, |body, split| body.child(split.handle(window, cx, None))),
            )
            .into_any_element()
    }
}

impl FilesPanel {
    /// The tabs there are, in order, each as it shows itself.
    fn tabs(&self, cx: &App) -> Vec<(Tab, Choice)> {
        let count = Some(self.files(cx).len()).filter(|count| *count > 0);
        let changes = Choice::icon("tab-changes", "Changes", IconName::PlusMinus).count(count);
        let checks = self.work.as_ref().map(|work| (Tab::Checks, work.panel.read(cx).checks_tab(cx)));
        let app = self.app.as_ref().map(|(app, _)| {
            let (waits, process) = (app.read(cx).waits(cx), app.read(cx).process(cx));
            let theme = cx.theme();
            let (color, name) = match process {
                Some(process) if process.status == Status::Running => (Some(theme.success), "App, running"),
                Some(process) if process.failed() => (Some(theme.danger), "App, failed"),
                _ => (None, "App"),
            };
            (Tab::App, Choice::icon("tab-app", name, IconName::AppWindow).colored(color).off(waits))
        });
        let files = Choice::icon("tab-files", "Files", IconName::FileTree);
        let first = std::iter::once((Tab::Changes, changes));
        first.chain(checks).chain(app).chain([(Tab::Files, files)]).collect()
    }

    /// What's done to the tab `shown`, for the end of the tabs' row.
    fn tab_actions(&self, shown: Tab, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match (shown, &self.app, &self.work) {
            (Tab::App, Some((app, _)), _) => return AppPanel::actions(app, cx),
            (Tab::Checks, _, Some(work)) => {
                let again = work.panel.update(cx, |panel, cx| panel.render_run_again(cx));
                return again.into_iter().map(IntoElement::into_any_element).collect();
            }
            _ => {}
        }
        let totals = (shown == Tab::Changes).then(|| {
            let add = |(a, d), file: &FileChange| (a + file.additions, d + file.deletions);
            let (additions, deletions) = self.files(cx).iter().fold((0, 0), add);
            let words = SharedString::from(format!("+{additions} -{deletions}"));
            // They give way first: the tabs stay whole.
            let fits = Split::chat_panel(window, cx).width - TABS_ROOM >= text_width(&words, Type::Meta, window, cx);
            fits.then(|| line_counts(additions, deletions, cx).into_any_element())
        });
        // A terminal in the folder, as the right panel's way to one.
        let folder = self.folder.read(cx).info.folder.clone();
        let terminal = heading_button("open-terminal", IconName::Terminal, "Open a terminal here")
            .on_click(move |_, window, cx| crate::ui::terminal::open_shell(&folder, window, cx));
        totals.flatten().into_iter().chain([terminal.into_any_element()]).collect()
    }
}

impl Render for FilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let shown = self.shown(cx);
        let (kinds, choices): (Vec<Tab>, Vec<Choice>) = self.tabs(cx).into_iter().unzip();
        let selected = kinds.iter().position(|tab| *tab == shown).unwrap_or_default();
        let view = cx.weak_entity();
        let tabs = Tabs::new("panel-tabs", self.tabs_focus.clone(), choices, selected, move |index, window, cx| {
            let back = view.update(cx, |this, cx| {
                this.tab = kinds[index];
                cx.notify();
                this.work.as_ref().map(|work| work.keys.clone())
            });
            // The keys go back to what had them.
            if let Ok(Some(back)) = back {
                back(window, cx);
            }
        });
        // As tall as the buttons a tab may have at its end, which come and go.
        let row = h_flex()
            .flex_none()
            .h(px(28.) + space::S * 2.)
            .px(space::S)
            .gap(space::S)
            .child(tabs)
            .child(div().flex_1())
            .children(self.tab_actions(shown, window, cx));
        let content = match (shown, &self.app, &self.work) {
            (Tab::App, Some((app, _)), _) => div().child(app.clone()),
            (Tab::Checks, _, Some(work)) => {
                let checks = work.panel.update(cx, |panel, cx| panel.render_checks(cx));
                div().child(div().size_full().overflow_y_scrollbar().child(checks))
            }
            (Tab::Files, ..) => div().px(space::S).pb(space::S).child(self.render_files(cx)),
            _ => div().px(space::S).pb(space::S).child(self.render_changes(window, cx)),
        };
        v_flex()
            .size_full()
            .text(Text::Sm, cx)
            .bg(theme.background)
            .border_l_1()
            .border_color(theme.border)
            .children(self.work.as_ref().map(|work| div().flex_none().w_full().child(work.panel.clone())))
            .child(row)
            .child(content.flex_1().min_h_0())
    }
}

/// The one row over a file or its diff: what's before its name, then its path, which takes the room
/// that what's added to the row leaves.
pub(super) fn file_header(id: &'static str, path: &str, before: Option<AnyElement>, cx: &App) -> gpui::Div {
    h_flex()
        .flex_none()
        .h(RowHeight::Heading.px(cx) + space::S)
        .pl(if before.is_some() { space::S } else { space::L })
        .pr(space::S)
        .gap(space::S)
        .border_b_1()
        .border_color(cx.theme().border)
        .children(before)
        .child(path_title(id, path, cx))
}

/// A button of a [`file_header`]: its icon and words, or the icon alone where it's `narrow`.
pub(super) fn header_button(id: &'static str, glyph: IconName, name: &'static str, narrow: bool) -> Button {
    if narrow {
        return heading_button(id, glyph, name);
    }
    Button::new(id).icon(icon(glyph, IconSize::Sm)).label(name).accessibility_label(name).ghost().small()
}

/// The file at `path` in the row over it: its name, then its folder, which gives way first.
fn path_title(id: &'static str, path: &str, cx: &App) -> impl IntoElement + use<> {
    let (dir, name) = split_path(path);
    let full = SharedString::from(path.to_owned());
    h_flex()
        .id(id)
        .role(gpui::Role::Heading)
        .aria_label(full.clone())
        .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .gap(space::S)
        .typeset(Type::Body, cx)
        .child(
            div()
                .flex_shrink_0()
                .max_w_full()
                .truncate()
                .font_weight(Type::Section.weight())
                .child(SharedString::from(name)),
        )
        .child(div().min_w_0().truncate().text_color(cx.theme().muted_foreground).child(SharedString::from(dir)))
}

/// A menu's way to a file's history.
pub(super) fn history_item(open: impl Fn(&mut App) + 'static) -> PopupMenuItem {
    PopupMenuItem::new("File history").icon(icon(IconName::History, IconSize::Sm)).on_click(move |_, _, cx| open(cx))
}

/// The way to a file's history in its header, for while it isn't beside it.
pub(super) fn history_button(
    narrow: bool,
    open: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    header_button("file-history", IconName::History, "File history", narrow).on_click(open)
}

/// One side of a side-by-side row: blank where that side has no line; `highlight` is the line the view
/// was opened at.
fn render_half(
    half: Option<&Half>,
    highlights: Option<&RowHighlights>,
    highlight: Option<u32>,
    id: (&'static str, usize),
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let Some(half) = half else {
        return div().size_full().bg(theme.muted.opacity(0.4)).into_any_element();
    };
    let (sign, background): (&str, Option<Hsla>) = match half.kind {
        LineKind::Added => ("+", Some(theme.success.opacity(0.14))),
        LineKind::Removed => ("-", Some(theme.danger.opacity(0.14))),
        LineKind::Context => (" ", None),
    };
    let highlighted = highlight.is_some() && half.new == highlight;
    h_flex()
        .w_full()
        .h(px(ROW_HEIGHT))
        .when_some(background, gpui::Styled::bg)
        .when(highlighted, |this| this.bg(theme.primary.opacity(0.18)))
        .pl(px(18.))
        .child(
            div()
                .w(px(40.))
                .flex_none()
                .text_right()
                .pr_2()
                .text_color(theme.muted_foreground)
                .child(SharedString::from(half.number.map_or_default(|n| n.to_string()))),
        )
        .child(div().w(px(14.)).flex_none().text_color(theme.muted_foreground).child(sign))
        .child(div().whitespace_nowrap().child(code_line(id, &half.text, highlights, half.row, cx)))
        .into_any_element()
}

/// A row of the unified view; `old_numbers` shows the lines' numbers before beside those now, and
/// `highlight` is the line the view was opened at.
fn render_row(
    row: &Row,
    highlights: Option<&RowHighlights>,
    highlight: Option<u32>,
    old_numbers: bool,
    index: usize,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let number = |n: Option<u32>| {
        div()
            .w(px(40.))
            .flex_none()
            .text_right()
            .pr_2()
            .text_color(theme.muted_foreground)
            .child(SharedString::from(n.map_or_default(|n| n.to_string())))
    };
    match row {
        Row::Hunk(header) => h_flex()
            .h(px(ROW_HEIGHT))
            .px_2()
            .bg(theme.muted)
            .text_color(theme.muted_foreground)
            .child(div().truncate().child(SharedString::from(header.clone())))
            .into_any_element(),
        Row::Note(note) => div().p_3().text_color(theme.muted_foreground).child(*note).into_any_element(),
        Row::Line { kind, old, new, text } => {
            let (sign, background): (&str, Option<Hsla>) = match kind {
                LineKind::Added => ("+", Some(theme.success.opacity(0.14))),
                LineKind::Removed => ("-", Some(theme.danger.opacity(0.14))),
                LineKind::Context => (" ", None),
            };
            let highlighted = highlight.is_some() && *new == highlight;
            h_flex()
                .w_full()
                .h(px(ROW_HEIGHT))
                .when_some(background, gpui::Styled::bg)
                .when(highlighted, |this| this.bg(theme.primary.opacity(0.18)))
                .pl(px(18.))
                .when(old_numbers, |this| this.child(number(*old)))
                .child(number(*new))
                .child(div().w(px(14.)).flex_none().text_color(theme.muted_foreground).child(sign))
                .child(div().whitespace_nowrap().child(code_line(("file-text", index), text, highlights, index, cx)))
                .into_any_element()
        }
    }
}

/// A test hook (debug builds): with `AR_TEST_TIMING` set, logs how long the
/// rows shown took to lay out, to measure scrolling a large file.
fn log_timing(started: std::time::Instant, highlighted: bool) {
    #[cfg(debug_assertions)]
    if std::env::var_os("AR_TEST_TIMING").is_some() {
        tracing::info!(micros = started.elapsed().as_micros(), highlighted, "file rows laid out");
    }
    #[cfg(not(debug_assertions))]
    let _ = (started, highlighted);
}

/// A line of code, selectable, with row `row`'s highlights.
fn code_line(
    id: (&'static str, usize),
    text: &str,
    highlights: Option<&RowHighlights>,
    row: usize,
    cx: &App,
) -> SelectableText {
    let (shown, styles) = syntax::line(text, syntax::row_runs(highlights, row), &cx.theme().highlight_theme);
    SelectableText::new(id, shown).highlights(styles)
}

/// The language to highlight a file's rows in: by its name, else by its first line.
fn syntax_language(path: &str, rows: &[Row]) -> Option<Language> {
    let first = rows.iter().find_map(|row| match row {
        Row::Line { new: Some(1), text, .. } => Some(text.as_str()),
        _ => None,
    });
    Language::detect(path, first.unwrap_or_default())
}

/// The rows as the highlighter sees them: each hunk's sides, apart.
fn syntax_rows(rows: &[Row]) -> Vec<syntax_row::Row<'_>> {
    rows.iter()
        .map(|row| match row {
            Row::Line { kind: LineKind::Added, text, .. } => syntax_row::Row::New(text),
            Row::Line { kind: LineKind::Removed, text, .. } => syntax_row::Row::Old(text),
            Row::Line { kind: LineKind::Context, text, .. } => syntax_row::Row::Both(text),
            Row::Hunk(_) | Row::Note(_) => syntax_row::Row::Break,
        })
        .collect()
}

/// Whether `diff` shows line `line` of the file now.
fn has_line(diff: &FileDiff, line: u32) -> bool {
    diff.hunks.iter().flat_map(|hunk| &hunk.lines).any(|shown| shown.new_no == Some(line))
}

/// A changed file as diff rows.
fn diff_rows(diff: &FileDiff) -> Vec<Row> {
    if diff.is_binary {
        return vec![Row::Note("Binary file")];
    }
    let mut rows = Vec::new();
    for hunk in &diff.hunks {
        rows.push(Row::Hunk(hunk.header.clone()));
        rows.extend(hunk.lines.iter().map(|line| Row::Line {
            kind: line.kind,
            old: line.old_no,
            new: line.new_no,
            text: line.text.clone(),
        }));
    }
    if rows.is_empty() {
        rows.push(Row::Note("No changes to the contents"));
    }
    rows
}

/// A file as rows: every line, with its changes in place when it changed.
fn whole_rows(folder: &Path, path: &str, diff: Option<&FileDiff>) -> Vec<Row> {
    match (files::read(folder, path), diff) {
        (_, Some(diff)) if diff.is_binary => vec![Row::Note("Binary file")],
        (Ok(Contents::Text(text)), Some(diff)) => {
            let lines: Vec<&str> = text.lines().collect();
            lines_rows(diff.whole_file(&lines))
        }
        (Ok(Contents::Missing), Some(diff)) if diff.is_deleted => lines_rows(diff.whole_file::<&str>(&[])),
        (Ok(Contents::Text(text)), None) => (1..)
            .zip(text.lines())
            .map(|(number, line)| Row::Line {
                kind: LineKind::Context,
                old: None,
                new: Some(number),
                text: line.to_owned(),
            })
            .collect(),
        (Ok(Contents::Binary), _) => vec![Row::Note("Binary file")],
        (Ok(Contents::TooLarge), _) => vec![Row::Note("Too large to show")],
        _ => vec![Row::Note("Not in the workspace")],
    }
}

fn lines_rows(lines: Vec<DiffLine>) -> Vec<Row> {
    if lines.is_empty() {
        return vec![Row::Note("Empty file")];
    }
    lines
        .into_iter()
        .map(|line| Row::Line { kind: line.kind, old: line.old_no, new: line.new_no, text: line.text })
        .collect()
}

pub(crate) fn split_path(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some((dir, name)) => (dir.to_owned(), name.to_owned()),
        None => (String::new(), path.to_owned()),
    }
}

pub(crate) fn kind_color(kind: ChangeKind, cx: &App) -> Hsla {
    let theme = cx.theme();
    match kind {
        ChangeKind::Added => theme.success,
        ChangeKind::Modified => theme.warning,
        ChangeKind::Deleted => theme.danger,
        ChangeKind::Renamed => theme.info,
    }
}

/// The letter of a change, in its color.
pub(crate) fn kind_badge(kind: ChangeKind, cx: &App) -> impl IntoElement {
    div()
        .w(px(16.))
        .flex_none()
        .text_center()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(kind_color(kind, cx))
        .child(kind.letter())
}

pub(crate) fn line_counts(additions: u32, deletions: u32, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    h_flex()
        .flex_none()
        .gap_1()
        .text(Text::Xs, cx)
        .when(additions > 0, |this| this.child(div().text_color(theme.success).child(format!("+{additions}"))))
        .when(deletions > 0, |this| this.child(div().text_color(theme.danger).child(format!("-{deletions}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_by_side_puts_removed_lines_beside_the_added_ones() {
        let line = |kind, old, new, text: &str| Row::Line { kind, old, new, text: text.into() };
        let rows = [
            Row::Hunk("@@ -1,3 +1,3 @@".into()),
            line(LineKind::Context, Some(1), Some(1), "a"),
            line(LineKind::Removed, Some(2), None, "b"),
            line(LineKind::Added, None, Some(2), "B"),
            line(LineKind::Added, None, Some(3), "C"),
        ];
        let split = split_rows(&rows);
        assert_eq!(split.len(), 4);
        assert!(matches!(&split[0], SplitRow::Hunk(_)));
        let SplitRow::Pair(Some(old), Some(new)) = &split[2] else { panic!("{:?}", split[2]) };
        assert_eq!((old.text.as_str(), old.number, new.text.as_str(), new.number), ("b", Some(2), "B", Some(2)));
        assert!(matches!(&split[3], SplitRow::Pair(None, Some(new)) if new.text == "C"));
        assert_eq!(split[3].line(), Some(3));
    }

    #[test]
    fn splits_paths_into_folder_and_name() {
        assert_eq!(split_path("src/ui/chat.rs"), ("src/ui".into(), "chat.rs".into()));
        assert_eq!(split_path("README.md"), (String::new(), "README.md".into()));
    }

    /// Waits up to a few seconds for `done`.
    fn wait_until(done: impl Fn() -> bool) -> bool {
        let start = std::time::Instant::now();
        while !done() {
            if start.elapsed() > std::time::Duration::from_secs(5) {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        true
    }

    /// What git says of `repo`'s folder: where the repository is, which has the folder watch it.
    fn known(repo: &Repo) -> GitState {
        GitState {
            folder: repo.root.clone(),
            info: WorkspaceInfo {
                folder: repo.root.clone(),
                root: Some(repo.root.clone()),
                worktree_of: None,
                branch: None,
                base_branch: None,
            },
            changes: Changes::default(),
            git_dir: Some(repo.git_dir.clone()),
            branches: Vec::new(),
            removal: None,
            at: 0,
        }
    }

    #[test]
    fn an_open_review_holds_its_folder_and_watch() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::data::use_hub(Arc::new(ar_data::Hub::in_memory().unwrap()), cx);
        });
        let dir = tempfile::tempdir().unwrap();
        // A thread's worktree, whose thread isn't loaded: nothing else holds its folder.
        let repo = Repo::init(dir.path()).unwrap();
        let reviews = cx.new(crate::pull_requests::PullRequests::new);
        let window = cx.add_empty_window();
        let mut folders = Folders::default();
        let folder = window.update(|_, cx| folders.folder(&repo.root, false, cx));
        window.update(|_, cx| folder.update(cx, |folder, cx| folder.take(known(&repo), cx)));
        assert!(wait_until(|| watcher::is_followed(&repo.root)), "the folder is watched");

        // The review opens with the folder, and the one who asked for it lets go.
        let screen = window.update(|window, cx| {
            cx.new(|cx| {
                let id = ar_tasks::PullRequestId(1);
                crate::ui::pull_request::PullRequestScreen::new(id, None, reviews, &folder, window, cx)
            })
        });
        drop(folder);
        window.update(|_, _| {});
        // The review holds it: it isn't made again on the next look, and its watch goes on.
        let held = folders.get(&repo.root).expect("the open review holds its folder");
        drop(held);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(watcher::is_followed(&repo.root), "the open review's folder is still watched");

        // Closed, it lets the folder go, and its watch with it.
        let closed = screen.downgrade();
        drop(screen);
        // Released entities are dropped as effects are flushed, at the end of an update.
        window.update(|_, _| {});
        assert!(closed.upgrade().is_none(), "the screen is gone");
        assert!(folders.get(&repo.root).is_none());
        assert!(wait_until(|| !watcher::is_followed(&repo.root)), "the closed review's folder is still watched");
    }

    #[test]
    fn a_folder_nothing_uses_goes_with_its_watch() {
        let mut cx = gpui::TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        // A repo, kept while it's open, and a thread's worktree, used only by its thread.
        let repos = ["repo", "worktree"].map(|name| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            Repo::init(&path).unwrap()
        });
        let mut folders = Folders::default();
        let [repo, worktree] = [(&repos[0], true), (&repos[1], false)].map(|(repo, keep)| {
            let folder = cx.update(|cx| folders.folder(&repo.root, keep, cx));
            folder.update(&mut cx, |folder, cx| folder.take(known(repo), cx));
            folder
        });
        // Watched with the notifier, or by looking every few seconds when there's none.
        let watched = |repo: &Repo| watcher::is_followed(&repo.root);
        assert!(wait_until(|| repos.iter().all(watched)), "both are watched");

        // The thread closes: its worktree's folder goes, and its watch with it; the repo's stays.
        drop((repo, worktree));
        cx.update(|_| {});
        assert!(folders.get(&repos[1].root).is_none());
        assert!(wait_until(|| !watched(&repos[1])), "the worktree is still watched");
        assert!(folders.get(&repos[0].root).is_some());
        assert!(watched(&repos[0]));

        // Asked for again, it's made again.
        let again = cx.update(|cx| folders.folder(&repos[1].root, false, cx));
        assert_eq!(folders.get(&repos[1].root).map(|folder| folder.entity_id()), Some(again.entity_id()));

        // The repo removed, its folder goes too.
        folders.release(&repos[0].root);
        cx.update(|_| {});
        assert!(folders.get(&repos[0].root).is_none());
        assert!(wait_until(|| !watched(&repos[0])), "the removed repo is still watched");
    }
}
