//! The commit picked in a repo's graph, in the panel beside it: what it says
//! and the files it changed, each opening its diff in a tab. It reads the
//! commit's diff from the content cache (`ar_store::git_content`) and asks the
//! git connector for it when it isn't there; nothing here runs git.

use std::path::PathBuf;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::files::split_path;
use super::repo_history::{HistoryEvent, note};
use crate::clock::now;
use crate::data::Live;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::Entity as _;
use ar_repo::files::FileChange;
use ar_store::git_content::{self, Content, ContentRequest, GitContentAction};
use ar_store::threads::relative_time;

/// A commit picked, with what's known of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub id: String,
    /// None for one no row is read of.
    pub subject: Option<String>,
    /// Who made it (or which stash it is), and when.
    pub about: Option<(String, i64)>,
}

impl Picked {
    fn short_id(&self) -> &str {
        self.id.get(..7).unwrap_or(&self.id)
    }
}

/// How far reading its files got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Files {
    /// Being read; whether the connector was asked for them.
    Reading {
        asked: bool,
    },
    Read(Vec<FileChange>),
    Failed(String),
}

/// The commit panel of one repo.
pub struct RepoCommit {
    root: PathBuf,
    picked: Option<Picked>,
    files: Files,
    content: Entity<Live<Vec<ContentRequest>>>,
    scroll: UniformListScrollHandle,
    reading: Task<()>,
}

impl EventEmitter<HistoryEvent> for RepoCommit {}

impl RepoCommit {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let content = Live::new(&[ContentRequest::KIND], git_content::all_requests, cx);
        // The files came, or couldn't.
        cx.observe(&content, |this: &mut Self, _, cx| {
            if this.files == (Files::Reading { asked: true }) {
                this.read_files(cx);
            }
        })
        .detach();
        Self {
            root,
            picked: None,
            files: Files::Reading { asked: false },
            content,
            scroll: UniformListScrollHandle::new(),
            reading: Task::ready(()),
        }
    }

    /// Shows `picked`, reading its files unless it's the one shown.
    pub fn show(&mut self, picked: Option<Picked>, cx: &mut Context<Self>) {
        if self.picked == picked {
            return;
        }
        let same = matches!((&self.picked, &picked), (Some(shown), Some(picked)) if shown.id == picked.id);
        // Its row left memory as the graph scrolled on: what it said stays.
        if !(same && picked.as_ref().is_some_and(|picked| picked.subject.is_none())) {
            self.picked = picked;
        }
        if !same {
            self.files = Files::Reading { asked: false };
            self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
            self.read_files(cx);
        }
        cx.notify();
    }

    fn read_files(&mut self, cx: &mut Context<Self>) {
        let Some(commit) = self.picked.as_ref().map(|picked| picked.id.clone()) else { return };
        let content = Content::Commit { commit: commit.clone() };
        let cache = git_content::cache_dir();
        let wanted = content.clone();
        let read = cx.background_spawn(async move { git_content::diff(&cache, &wanted).map(|diff| diff.files()) });
        let failed = self.content.read(cx).get().iter().find(|request| request.content == content);
        let failed = failed.and_then(|request| request.failed.clone());
        let root = self.root.clone();
        self.reading = cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                match (read, &this.files) {
                    (Some(files), _) => this.files = Files::Read(files),
                    (None, Files::Reading { asked: false }) => {
                        this.files = Files::Reading { asked: true };
                        crate::data::apply(ar_data::Actor::App, GitContentAction::Ask { root, content }, cx);
                    }
                    (None, _) => {
                        if let Some(failed) = failed {
                            this.files = Files::Failed(failed);
                        }
                    }
                }
                cx.notify();
            });
        });
    }

    fn render_file(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let (Files::Read(files), Some(picked)) = (&self.files, &self.picked) else {
            return div().into_any_element();
        };
        let theme = cx.theme().clone();
        let (commit, path) = (picked.id.clone(), files[index].path.clone());
        let (dir, name) = split_path(&path);
        h_flex()
            .id(("commit-file", index))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(path.clone()))
            .w_full()
            .h_7()
            .px_3()
            .gap_2()
            .text(Text::Sm, cx)
            .tab_index(0)
            .cursor_pointer()
            .hover(|row| row.bg(theme.list_hover))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(HistoryEvent::Open { commit: commit.clone(), path: path.clone() });
            }))
            .child(icon(IconName::File, IconSize::Sm).text_color(theme.muted_foreground))
            .child(div().flex_none().max_w_full().truncate().child(SharedString::from(name)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(dir)),
            )
            .into_any_element()
    }
}

impl Render for RepoCommit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let Some(picked) = &self.picked else {
            return v_flex().size_full().child(note("Pick a commit to see its files".to_owned(), cx));
        };
        let subject = SharedString::from(picked.subject.clone().unwrap_or_else(|| picked.short_id().to_owned()));
        let about = picked.about.iter().flat_map(|(who, time)| [who.clone(), relative_time(now(), *time)]);
        let about = about.chain([picked.short_id().to_owned()]).collect::<Vec<_>>().join(" · ");
        let count = match &self.files {
            Files::Read(files) => files.len(),
            _ => 0,
        };
        let header = v_flex()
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
            .child(
                div()
                    .id("commit-about")
                    .role(gpui::Role::Label)
                    .aria_value(SharedString::from(about.clone()))
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(about)),
            );
        let body = match &self.files {
            Files::Reading { .. } => div().into_any_element(),
            Files::Failed(error) => note(format!("Couldn't read this commit: {error}"), cx),
            Files::Read(files) if files.is_empty() => note("It changed no files".to_owned(), cx),
            Files::Read(_) => uniform_list(
                "commit-files",
                count,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range.map(|index| this.render_file(index, cx)).collect()
                }),
            )
            .track_scroll(&self.scroll)
            .py(px(4.))
            .size_full()
            .into_any_element(),
        };
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(body))
    }
}
