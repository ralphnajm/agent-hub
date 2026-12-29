//! What changed in one file, in Repos: in a commit (the diff of a "repos.rs @
//! 1a2b3c4" tab, against the commit's first parent), or not committed yet. It
//! reads the diff from the content cache (`ar_store::git_content`,
//! `git_working`) and, when a commit's isn't there, asks the git connector for
//! it: nothing here runs git. One that isn't committed follows the file as it
//! changes, but once the reader has moved in it, it waits to be told. The tab's
//! header is the caller's, with the parts of it that follow the diff made here;
//! this is its body.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, MouseDownEvent,
    ParentElement as _, Render, ScrollEvent, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window,
    canvas, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::diff::{DiffFile, DiffFileStatus, DiffMode, DiffState};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use crate::data::Live;
use crate::ui::files::line_counts;
use crate::ui::icons::icon;
use crate::ui::repo_history::note;
use crate::ui::repo_working::area_name;
use crate::ui::sidebar::chevron;
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use crate::ui::{diff_view, places};
use ar_data::Entity as _;
use ar_repo::commit::{FilePatch, LeftOut};
use ar_store::git_content::{self, Content, ContentRequest, GitContentAction};
use ar_store::git_working::{self, OpenFile, WorkingDiff};
use ar_store::ui_state::ReviewLayout;

/// What a diff is of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffOf {
    Commit { commit: String, path: String },
    Working(OpenFile),
}

/// How far reading the diff got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Status {
    /// Being read; the body stays empty until it is.
    Loading,
    Ready,
    /// There are no lines to show, and why.
    Nothing(String),
}

/// The diff open in a repo's diff tab.
pub struct RepoDiff {
    root: PathBuf,
    diff: Entity<DiffState>,
    content: Entity<Live<Vec<ContentRequest>>>,
    working: Entity<Live<Option<WorkingDiff>>>,
    /// What's shown, or being read.
    shown: Option<DiffOf>,
    /// Of what isn't committed, which read is shown.
    read: Option<WorkingDiff>,
    status: Status,
    /// Whether the connector was asked for the commit's diff, and it hasn't come yet.
    waiting: bool,
    /// Whether the reader scrolled or clicked in what's shown.
    moved: Rc<Cell<bool>>,
    /// Takes the keys (Escape, to go back) as a diff opens.
    focus: FocusHandle,
    want_focus: bool,
    loading: Task<()>,
}

impl RepoDiff {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let mode = match places::store().read(|state| state.review_layout) {
            ReviewLayout::Unified => DiffMode::Unified,
            ReviewLayout::Split => DiffMode::Split,
        };
        let diff = diff_view::state(mode, cx);
        let content = Live::new(&[ContentRequest::KIND], git_content::all_requests, cx);
        // The diff it waits for came, or couldn't.
        cx.observe(&content, |this, _, cx| {
            if this.waiting {
                this.load(cx);
            }
        })
        .detach();
        let at = root.clone();
        let working = Live::new(&[WorkingDiff::KIND], move |read| git_working::diff(read, &at), cx);
        // Folded or open, which the tab's header shows.
        cx.observe(&diff, |_, _, cx| cx.notify()).detach();
        cx.observe(&working, |this, _, cx| {
            if matches!(this.shown, Some(DiffOf::Working(_))) {
                if !(this.status == Status::Ready && this.moved.get()) {
                    this.load(cx);
                }
                cx.notify();
            }
        })
        .detach();
        Self {
            root,
            diff,
            content,
            working,
            shown: None,
            read: None,
            status: Status::Loading,
            waiting: false,
            moved: Rc::default(),
            focus: cx.focus_handle(),
            want_focus: false,
            loading: Task::ready(()),
        }
    }

    /// Shows what changed in `of`.
    pub fn show(&mut self, of: DiffOf, cx: &mut Context<Self>) {
        if self.shown.as_ref() == Some(&of) {
            return;
        }
        self.shown = Some(of);
        self.want_focus = true;
        self.status = Status::Loading;
        self.waiting = false;
        self.read = None;
        self.diff.update(cx, |diff, cx| diff.set_files(Vec::new(), cx));
        self.load(cx);
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        match self.shown.clone() {
            Some(DiffOf::Commit { commit, path }) => self.load_commit(commit, path, cx),
            Some(DiffOf::Working(file)) => self.load_working(&file, cx),
            None => {}
        }
    }

    fn load_commit(&mut self, commit: String, path: String, cx: &mut Context<Self>) {
        let content = Content::File { commit: commit.clone(), path: path.clone() };
        let cache = git_content::cache_dir();
        // Read and parsed off the UI thread.
        let read = cx.background_spawn(async move { git_content::file(&cache, &commit, &path).map(parsed) });
        let asked = self.content.read(cx).get().iter().find(|request| request.content == content).cloned();
        let root = self.root.clone();
        // Another opened meanwhile takes this task's place.
        self.loading = cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                if let Some((file, files)) = read {
                    this.waiting = false;
                    this.set(&file, files, "This commit left the file's lines as they were", cx);
                } else if !this.waiting {
                    // Not in the cache: the git connector reads it, and it's shown then.
                    this.waiting = true;
                    crate::data::apply(ar_data::Actor::App, GitContentAction::Ask { root, content }, cx);
                } else if let Some(failed) = asked.and_then(|asked| asked.failed) {
                    this.waiting = false;
                    this.status = Status::Nothing(format!("Couldn't read this commit: {failed}"));
                }
                cx.notify();
            });
        });
    }

    /// The last read of the file shown, when what isn't committed of it is.
    fn latest(&self, cx: &App) -> Option<WorkingDiff> {
        let Some(DiffOf::Working(file)) = &self.shown else { return None };
        self.working.read(cx).get().clone().filter(|read| read.file == *file)
    }

    fn load_working(&mut self, file: &OpenFile, cx: &mut Context<Self>) {
        // Being read: `ui::repo_working` asked as the tab opened.
        let Some(latest) = self.latest(cx).filter(|latest| self.read.as_ref() != Some(latest)) else { return };
        let Some(key) = latest.key.clone() else {
            self.status = Status::Nothing(match &latest.failed {
                Some(failed) => format!("Couldn't read this file: {failed}"),
                None => format!("Nothing is {} in this file now", area_name(file.0).to_lowercase()),
            });
            self.read = Some(latest);
            return;
        };
        let cache = git_content::cache_dir();
        let read = cx.background_spawn(async move { git_working::patch(&cache, &key).map(parsed) });
        self.loading = cx.spawn(async move |this, cx| {
            // Gone from the cache already, it's told of the next.
            let Some((file, files)) = read.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.read = Some(latest);
                this.set(&file, files, "The file's lines are as they were", cx);
                cx.notify();
            });
        });
    }

    fn set(&mut self, file: &FilePatch, files: Vec<DiffFile>, unchanged: &str, cx: &mut Context<Self>) {
        self.moved.set(false);
        self.status = match file.left_out {
            Some(LeftOut::Binary) => Status::Nothing("This is a binary file".to_owned()),
            Some(LeftOut::TooLarge) => Status::Nothing("This file is too large to show".to_owned()),
            None if files.iter().all(|file| !file.has_changes()) => Status::Nothing(unchanged.to_owned()),
            None => Status::Ready,
        };
        self.diff.update(cx, |diff, cx| diff.set_files(files, cx));
    }

    /// Folds the file's lines or opens them, in the tab's header; its place is kept where there are none.
    pub fn render_fold(&self, cx: &App) -> impl IntoElement + use<> {
        let diff = self.diff.read(cx);
        let file = diff.files().first().filter(|_| self.status == Status::Ready);
        let fold = file.map(|file| {
            let (path, folded) = (file.path().clone(), diff.is_file_collapsed(file.path()));
            let words = if folded { "Expand" } else { "Collapse" };
            let diff = self.diff.clone();
            Button::new("fold-file")
                .icon(icon(chevron(!folded), IconSize::Sm))
                .ghost()
                .small()
                .tooltip(words)
                .accessibility_label(format!("{words} {path}"))
                .on_click(move |_, _, cx| diff.update(cx, |diff, cx| diff.set_file_collapsed(&path, !folded, cx)))
        });
        h_flex().flex_none().size_7().justify_center().children(fold)
    }

    /// What became of the file, and its lines added and removed, in the tab's header.
    pub fn render_counts(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let file = self.diff.read(cx).files().first()?;
        let count = |lines: usize| u32::try_from(lines).unwrap_or(u32::MAX);
        let became = match file.status() {
            DiffFileStatus::Added => Some("Added".to_owned()),
            DiffFileStatus::Deleted => Some("Deleted".to_owned()),
            DiffFileStatus::Renamed => file.original_path().map(|from| format!("Renamed from {from}")),
            DiffFileStatus::Copied => file.original_path().map(|from| format!("Copied from {from}")),
            _ => None,
        };
        let became = became.map(|became| {
            let became = SharedString::from(became);
            let full = became.clone();
            div()
                .id("diff-became")
                .role(gpui::Role::Label)
                .aria_value(became.clone())
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                .min_w_0()
                .truncate()
                .text(Text::Xs, cx)
                .text_color(cx.theme().muted_foreground)
                .child(became)
        });
        let lines = line_counts(count(file.additions()), count(file.deletions()), cx);
        Some(h_flex().min_w_0().max_w_1_2().gap_2().children(became).child(lines))
    }

    /// Over a diff whose file changed since the reader moved in it.
    fn render_changed(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let changed = self.status == Status::Ready
            && self.read.is_some()
            && self.latest(cx).is_some_and(|latest| self.read.as_ref() != Some(&latest));
        changed.then(|| {
            h_flex()
                .flex_none()
                .h_9()
                .px_3()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .text(Text::Sm, cx)
                .text_color(cx.theme().muted_foreground)
                .child("The file changed")
                .child(
                    Button::new("show-changed")
                        .label("Show the latest")
                        .ghost()
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                )
        })
    }
}

/// `file` with its patch as the diff view has it.
fn parsed(file: FilePatch) -> (FilePatch, Vec<DiffFile>) {
    let files = DiffFile::parse(&file.patch).unwrap_or_else(|err| {
        tracing::warn!("Couldn't read a file's diff: {err}");
        Vec::new()
    });
    (file, files.into_iter().map(diff_view::with_language).collect())
}

impl Render for RepoDiff {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.want_focus) && !window.has_focused_input(cx) {
            self.focus.focus(window, cx);
        }
        let body = div().id("repo-diff").track_focus(&self.focus).size_full().min_h_0();
        match &self.status {
            Status::Loading => body,
            Status::Nothing(why) => body.child(note(why.clone(), cx)),
            Status::Ready => {
                let moved = self.moved.clone();
                // The view keeps where it's scrolled to itself, so this hears what moves it.
                let hears = canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let scrolled = moved.clone();
                        window.on_mouse_event(move |event: &ScrollEvent, _, _, _| {
                            if bounds.contains(&event.position) {
                                scrolled.set(true);
                            }
                        });
                        window.on_mouse_event(move |event: &MouseDownEvent, _, _, _| {
                            if bounds.contains(&event.position) {
                                moved.set(true);
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
                .size_full();
                // The tab's header names the file, counts its lines and folds them.
                let view = diff_view::view(&self.diff).header_visible(false).size_full();
                body.child(
                    v_flex()
                        .size_full()
                        .children(self.render_changed(cx))
                        .child(div().relative().flex_1().min_h_0().child(view).child(hears)),
                )
            }
        }
    }
}
