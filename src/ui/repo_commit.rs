//! The commit picked in a repo's graph, in the panel beside it: its message,
//! who made it, its parents, each a link, and the files it changed with how
//! much, each opening its diff in a tab, and the pull request it merged. It reads the commit from the content
//! cache (`ar_store::git_content`) and asks the git connector for it when it
//! isn't there; nothing here runs git.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Task, UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::menu::ContextMenuExt as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::files::{history_item, kind_badge, line_counts, split_path};
use super::repo_history::note;
use super::repo_links::{Link, link, more};
use crate::clock::now;
use crate::data::Live;
use crate::ui::avatar::{self, Who};
use crate::ui::empty::empty_state;
use crate::ui::icons::IconName;
use crate::ui::person_card::with_card;
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::Entity as _;
use ar_repo::commit::{CommitInfo, FileStat, Listed, Signature};
use ar_store::git_content::{self, Content, ContentRequest, GitContentAction};
use ar_store::threads::relative_time;

/// The most of the panel a message takes before it scrolls.
const MESSAGE: f32 = 260.;

/// A commit picked, with what's known of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub id: String,
    /// None for one no row is read of.
    pub subject: Option<String>,
    pub about: Option<Made>,
    /// Whether it's a stash, whose parents are git's own bookkeeping but for the first.
    pub stash: bool,
}

/// Who made a commit (or which stash it is), and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub name: String,
    /// The address of who made it; none for a stash.
    pub email: Option<String>,
    pub time: i64,
}

impl Made {
    pub fn by(name: &str, email: &str, time: i64) -> Self {
        Self { name: name.to_owned(), email: Some(email.to_owned()), time }
    }
}

fn short(id: &str) -> &str {
    id.get(..7).unwrap_or(id)
}

/// What the panel tells whoever shows it.
pub enum CommitEvent {
    /// The user picked what `commit` changed in `path`.
    Open { commit: String, path: String },
    /// The user wants the history of the file at `path`, as `commit` has it.
    History { commit: String, path: String },
}

/// How far reading the commit got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Info {
    /// Being read; whether the connector was asked for it.
    Reading {
        asked: bool,
    },
    Read(Box<CommitInfo>),
    Failed(String),
}

/// How long the panel keeps showing the last commit while the next is read, so that it changes at
/// once and whole.
const KEPT: Duration = Duration::from_millis(200);

/// A commit as the panel shows it.
#[derive(Clone)]
struct Shown {
    picked: Picked,
    merged: Rc<[Link]>,
    info: Info,
}

/// The commit panel of one repo.
pub struct RepoCommit {
    root: PathBuf,
    picked: Option<Picked>,
    /// The pull requests it merged.
    merged: Rc<[Link]>,
    info: Info,
    content: Entity<Live<Vec<ContentRequest>>>,
    scroll: UniformListScrollHandle,
    message: ScrollHandle,
    reading: Task<()>,
    /// What shows until the picked commit is read, or [`KEPT`] is over: the one before, or nothing.
    before: Option<Shown>,
    waiting: Option<Task<()>>,
}

impl EventEmitter<CommitEvent> for RepoCommit {}

impl RepoCommit {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let content = Live::new(&[ContentRequest::KIND], git_content::all_requests, cx);
        // It came, or couldn't.
        cx.observe(&content, |this: &mut Self, _, cx| {
            if this.info == (Info::Reading { asked: true }) {
                this.read(cx);
            }
        })
        .detach();
        Self {
            root,
            picked: None,
            merged: Rc::default(),
            info: Info::Reading { asked: false },
            content,
            scroll: UniformListScrollHandle::new(),
            message: ScrollHandle::new(),
            reading: Task::ready(()),
            before: None,
            waiting: None,
        }
    }

    /// Shows `picked`, reading it unless it's the one shown.
    pub fn show(&mut self, picked: Option<Picked>, cx: &mut Context<Self>) {
        if self.picked == picked {
            return;
        }
        if self.waiting.is_none() {
            self.before = self.current().filter(|shown| matches!(shown.info, Info::Read(_)));
        }
        let same = matches!((&self.picked, &picked), (Some(shown), Some(picked)) if shown.id == picked.id);
        // Its row left memory as the graph scrolled on: what it said stays.
        if !(same && picked.as_ref().is_some_and(|picked| picked.subject.is_none())) {
            self.picked = picked;
        }
        if !same {
            self.info = Info::Reading { asked: false };
            self.waiting = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(KEPT).await;
                let _ = this.update(cx, |this, cx| {
                    this.settle();
                    cx.notify();
                });
            }));
            self.read(cx);
        }
        cx.notify();
    }

    /// The picked commit, as far as it's read.
    fn current(&self) -> Option<Shown> {
        let picked = self.picked.clone()?;
        Some(Shown { picked, merged: self.merged.clone(), info: self.info.clone() })
    }

    /// Goes on to the picked commit, from its top.
    fn settle(&mut self) {
        if self.waiting.take().is_some() {
            self.before = None;
            self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
            self.message.set_offset(gpui::Point::default());
        }
    }

    pub fn set_merged(&mut self, merged: Rc<[Link]>, cx: &mut Context<Self>) {
        if self.merged != merged {
            self.merged = merged;
            cx.notify();
        }
    }

    /// The pull request it merged, by its key and title, which opens it.
    fn render_merged(merged: &Rc<[Link]>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let first = merged.first()?;
        let title = SharedString::from(first.title.clone());
        Some(
            h_flex()
                .gap_1p5()
                .text(Text::Xs, cx)
                .text_color(cx.theme().muted_foreground)
                .child("Merged")
                .child(link("commit-pull-request", first, false, cx).text_color(cx.theme().link))
                .child(div().min_w_0().truncate().child(title))
                .children(more("commit-more-pull-requests".into(), merged, cx))
                .into_any_element(),
        )
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let Some(commit) = self.picked.as_ref().map(|picked| picked.id.clone()) else { return };
        let content = Content::Info { commit: commit.clone() };
        let cache = git_content::cache_dir();
        let read = cx.background_spawn(async move { git_content::info(&cache, &commit) });
        let failed = self.content.read(cx).get().iter().find(|request| request.content == content);
        let failed = failed.and_then(|request| request.failed.clone());
        let root = self.root.clone();
        self.reading = cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                match (read, &this.info) {
                    (Some(info), _) => {
                        // One opened from elsewhere can be of nobody the graph has listed yet.
                        let by = &info.author;
                        let by = ar_profiles::CommitAuthor {
                            sha: info.id.clone(),
                            name: by.name.clone(),
                            email: by.email.clone(),
                        };
                        avatar::look_up_authors(&this.root, [by], cx);
                        this.info = Info::Read(Box::new(info));
                        this.settle();
                    }
                    (None, Info::Reading { asked: false }) => {
                        this.info = Info::Reading { asked: true };
                        crate::data::apply(ar_data::Actor::App, GitContentAction::Ask { root, content }, cx);
                    }
                    (None, _) => {
                        if let Some(failed) = failed {
                            this.info = Info::Failed(failed);
                            this.settle();
                        }
                    }
                }
                cx.notify();
            });
        });
    }

    fn render_row(info: &Info, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Info::Read(info) = info else { return div().into_any_element() };
        let Some(file) = info.changed.files.get(index) else { return more_row(info.changed.more, cx) };
        let (commit, path) = (info.id.clone(), file.path.clone());
        let (view, of) = (cx.weak_entity(), (info.id.clone(), file.path.clone()));
        file_row(("commit-file", index), file, None, cx)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(CommitEvent::Open { commit: commit.clone(), path: path.clone() });
            }))
            .context_menu(move |menu, _, _| {
                let (view, (commit, path)) = (view.clone(), of.clone());
                menu.item(history_item(move |cx| {
                    let history = CommitEvent::History { commit: commit.clone(), path: path.clone() };
                    let _ = view.update(cx, |_, cx| cx.emit(history));
                }))
            })
            .into_any_element()
    }

    fn render_header(&self, shown: &Shown, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Shown { picked, merged, info } = shown;
        let info = match info {
            Info::Read(info) => Some(info.as_ref()),
            _ => None,
        };
        let subject = picked.subject.clone().or_else(|| info.map(|info| info.subject.clone()));
        let subject = SharedString::from(subject.unwrap_or_else(|| short(&picked.id).to_owned()));
        let made = picked
            .about
            .clone()
            .or_else(|| info.map(|info| Made::by(&info.author.name, &info.author.email, info.committer.time)));
        let committer = info.filter(|info| {
            !picked.stash && (&info.author.name, &info.author.email) != (&info.committer.name, &info.committer.email)
        });
        let merge = info.is_some_and(|info| !picked.stash && info.parents.len() > 1);
        let body = info.map(|info| info.body.clone()).filter(|body| !body.is_empty());
        v_flex()
            .flex_none()
            .px_3()
            .py_2p5()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .text(Text::Sm, cx)
            .child(
                div()
                    .id("commit-subject")
                    .role(gpui::Role::Label)
                    .aria_value(SharedString::from(format!("Commit {subject}")))
                    .line_clamp(4)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(subject),
            )
            .child(render_about(made.as_ref(), short(&picked.id), cx))
            .children(committer.map(|info| render_committer(&info.committer, cx)))
            .children(Self::render_merged(merged, cx))
            .children(merge.then(|| words("commit-merge", "Merge, compared with its first parent", cx)))
            .children(body.map(|body| {
                let body = SharedString::from(body);
                div()
                    .id("commit-message")
                    .role(gpui::Role::Label)
                    .aria_value(body.clone())
                    .mt_1()
                    .max_h(px(MESSAGE))
                    .overflow_y_scroll()
                    .track_scroll(&self.message)
                    .child(body)
            }))
            .into_any_element()
    }
}

/// Who made the commit, when, and its short id, as the graph has them.
fn render_about(made: Option<&Made>, id: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let author = made.and_then(|made| Some(Who::commit(&made.name, made.email.as_deref()?)));
    let who = made.map(|made| author.map_or_else(|| made.name.clone(), |author| avatar::name(author, cx)));
    let age = made.map(|made| relative_time(now(), made.time));
    let said = [who.clone(), age.clone(), Some(id.to_owned())];
    let said = said.into_iter().flatten().collect::<Vec<_>>().join(" · ");
    h_flex()
        .id("commit-about")
        .role(gpui::Role::Label)
        .aria_value(SharedString::from(said))
        .gap_2()
        .text(Text::Xs, cx)
        .text_color(theme.muted_foreground)
        .children(who.zip(age).map(|(who, age)| {
            let who = h_flex()
                .min_w_0()
                .gap_1p5()
                .children(author.map(|author| avatar::face_on_card(author, IconSize::Md, cx)))
                .child(div().min_w_0().truncate().child(SharedString::from(who)));
            let who = match author {
                Some(author) => with_card("commit-author", author, who),
                None => who.into_any_element(),
            };
            h_flex().min_w_0().gap_2().child(who).child(div().flex_none().child(age))
        }))
        .child(div().flex_none().font_family(theme.mono_font_family.clone()).child(SharedString::from(id.to_owned())))
        .into_any_element()
}

/// Who committed it, where that's someone else than its author.
fn render_committer(by: &Signature, cx: &App) -> AnyElement {
    let who = Who::commit(&by.name, &by.email);
    let name = avatar::name(who, cx);
    let name = if name == avatar::YOU { "you" } else { &name };
    let said = words("commit-committer", &format!("Committed by {name}"), cx);
    // As wide as the words, for the card to be of them.
    h_flex().child(with_card("commit-committer-card", who, div().min_w_0().child(said))).into_any_element()
}

/// A muted line of the panel.
fn words(id: &'static str, text: &str, cx: &App) -> AnyElement {
    let text = SharedString::from(text.to_owned());
    div()
        .id(id)
        .role(gpui::Role::Label)
        .aria_value(text.clone())
        .truncate()
        .text(Text::Xs, cx)
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
}

pub(super) fn files_words(count: usize) -> String {
    if count == 1 { "1 file".to_owned() } else { format!("{count} files") }
}

/// How many files changed, and the lines in all of them.
pub(super) fn totals(count: usize, listed: &[&Listed], cx: &App) -> AnyElement {
    let lines = listed.iter().map(|listed| listed.lines());
    let lines = lines.fold((0_u32, 0_u32), |(a, b), (c, d)| (a.saturating_add(c), b.saturating_add(d)));
    // Where not all are listed, these would be of some of them.
    let lines = listed.iter().all(|listed| listed.more == 0).then_some(lines);
    let said = lines.map_or_default(|(added, removed)| format!(" · +{added} -{removed}"));
    h_flex()
        .id("changed-totals")
        .role(gpui::Role::Label)
        .aria_value(SharedString::from(format!("{}{said}", files_words(count))))
        .flex_none()
        .h_8()
        .px_3()
        .gap_2()
        .text(Text::Xs, cx)
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_1().child(files_words(count)))
        .children(lines.map(|(added, removed)| line_counts(added, removed, cx)))
        .into_any_element()
}

/// The row that ends a list too long to show.
pub(super) fn more_row(more: usize, cx: &App) -> AnyElement {
    let text = SharedString::from(format!("And {more} more"));
    div()
        .id("more-files")
        .role(gpui::Role::Label)
        .aria_value(text.clone())
        .h_7()
        .px_3()
        .text(Text::Sm, cx)
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
}

/// The row of a file that changed, `of` saying in which list where there are several: the caller's to click.
pub(super) fn file_row(
    id: impl Into<gpui::ElementId>,
    file: &FileStat,
    of: Option<&str>,
    cx: &App,
) -> Stateful<gpui::Div> {
    let theme = cx.theme().clone();
    let (dir, name) = split_path(&file.path);
    let full = match &file.from {
        Some(from) => format!("{from} → {}", file.path),
        None => file.path.clone(),
    };
    let lines = file.lines.map(|(added, removed)| format!("+{added} -{removed}"));
    let details = [Some(file.kind.label().to_owned()), lines];
    h_flex()
        .id(id)
        .role(gpui::Role::ListItem)
        .aria_label(SharedString::from(of.map_or_else(|| file.path.clone(), |of| format!("{of} {}", file.path))))
        .aria_value(SharedString::from(details.into_iter().flatten().collect::<Vec<_>>().join(" · ")))
        .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
        .w_full()
        .h_7()
        .px_3()
        .gap_2()
        .text(Text::Sm, cx)
        .tab_index(0)
        .cursor_pointer()
        .hover(|row| row.bg(theme.list_hover))
        .child(kind_badge(file.kind, cx))
        .child(div().flex_none().max_w_3_4().truncate().child(SharedString::from(name)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text(Text::Xs, cx)
                .text_color(theme.muted_foreground)
                .child(SharedString::from(dir)),
        )
        .when_some(file.lines, |row, (added, removed)| row.child(line_counts(added, removed, cx)))
}

impl Render for RepoCommit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = if self.waiting.is_some() { self.before.clone() } else { self.current() };
        let Some(shown) = shown else {
            let empty = self.picked.is_none().then(|| {
                let title = "Pick a commit to see its files";
                let empty = empty_state(IconName::GitCommitVertical, title, None, None, cx);
                div().id("no-commit").role(gpui::Role::Label).aria_value(title).size_full().child(empty)
            });
            return v_flex().size_full().children(empty);
        };
        let header = self.render_header(&shown, cx);
        let (count, body) = match &shown.info {
            Info::Reading { .. } => (None, div().into_any_element()),
            Info::Failed(error) => (None, note(format!("Couldn't read this commit: {error}"), cx)),
            Info::Read(info) if info.changed.count() == 0 => (None, note("It changed no files".to_owned(), cx)),
            Info::Read(info) => {
                let rows = info.changed.files.len() + usize::from(info.changed.more > 0);
                let files = shown.info.clone();
                let list = uniform_list(
                    "commit-files",
                    rows,
                    cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                        range.map(|index| Self::render_row(&files, index, cx)).collect()
                    }),
                )
                .track_scroll(&self.scroll)
                .pb(px(4.))
                .size_full()
                .into_any_element();
                (Some(totals(info.changed.count(), &[&info.changed], cx)), list)
            }
        };
        v_flex().size_full().child(header).children(count).child(div().flex_1().min_h_0().child(body))
    }
}
