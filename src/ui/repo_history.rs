//! Repos' history panel, beside the file or diff open: the commits that
//! changed the file (renames followed), newest first, with a page showing at
//! once and the next as the list scrolls. Each opens the file's diff in the
//! commit. Nothing here runs git: it follows what the git connector read
//! (`ar_store::git_history`) and asks it for more.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    UniformListScrollHandle, Window, div, px, uniform_list,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::clock::now;
use crate::data::Live;
use crate::ui::sizes::{SizeExt as _, Text};
use ar_data::Entity as _;
use ar_store::git_history::{self, GitHistory, GitHistoryAction, HistoryRequest};
use ar_store::threads::relative_time;

/// What the panel tells whoever shows it.
pub enum HistoryEvent {
    /// The user picked what `commit` changed in `path`.
    Open { commit: String, path: String },
}

impl EventEmitter<HistoryEvent> for RepoHistory {}

/// The history panel of one repo.
pub struct RepoHistory {
    root: PathBuf,
    /// The file whose history it lists; none before the first.
    path: Option<String>,
    history: Option<Entity<Live<Option<GitHistory>>>>,
    /// The requests for histories, for a failure to say.
    requests: Entity<Live<Vec<HistoryRequest>>>,
    /// How deep the history was asked for, so scrolling asks for the next page once.
    asked: usize,
    scroll: UniformListScrollHandle,
    following: Option<Subscription>,
}

impl RepoHistory {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let requests = Live::new(&[HistoryRequest::KIND], crate::data::all::<HistoryRequest>, cx);
        cx.observe(&requests, |_, _, cx| cx.notify()).detach();
        Self {
            root,
            path: None,
            history: None,
            requests,
            asked: 0,
            scroll: UniformListScrollHandle::new(),
            following: None,
        }
    }

    /// Lists the history of `path`, asking for it.
    pub fn show(&mut self, path: String, cx: &mut Context<Self>) {
        if self.path.as_ref() == Some(&path) {
            return;
        }
        self.path = Some(path.clone());
        let root = self.root.clone();
        let at = root.clone();
        self.history = Some(Live::new(&[GitHistory::KIND], move |read| git_history::history(read, &at, &path), cx));
        if let Some(history) = &self.history {
            self.following = Some(cx.observe(history, |_, _, cx| cx.notify()));
        }
        self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        // As deep as it is, so the connector reads it as a page that adds nothing.
        let kept = self.history.as_ref().and_then(|history| history.read(cx).get().as_ref().map(|h| h.commits.len()));
        self.asked = kept.unwrap_or(0).max(git_history::PAGE);
        self.ask(self.asked, cx);
    }

    fn ask(&self, want: usize, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        let action = GitHistoryAction::Ask { root: self.root.clone(), path, want };
        crate::data::apply(ar_data::Actor::App, action, cx);
    }

    fn history<'a>(&'a self, cx: &'a Context<Self>) -> Option<&'a GitHistory> {
        self.history.as_ref()?.read(cx).get().as_ref()
    }

    /// Asks for the next page as the list nears its end.
    fn near_end(&mut self, shown_to: usize, cx: &mut Context<Self>) {
        let Some(history) = self.history(cx) else { return };
        let (len, more) = (history.commits.len(), history.more);
        if more && shown_to + 10 >= len && self.asked <= len {
            self.asked = len + git_history::PAGE;
            let want = self.asked;
            let this = cx.entity();
            cx.defer(move |cx| this.update(cx, |this, cx| this.ask(want, cx)));
        }
    }

    fn render_row(index: usize, history: &GitHistory, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let commit = &history.commits[index];
        let (id, path) = (commit.id.clone(), commit.path.clone());
        let details = format!("{} · {} · {}", commit.author, relative_time(now(), commit.time), commit.short_id());
        h_flex()
            .id(("history-commit", index))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(commit.subject.clone()))
            .aria_value(SharedString::from(details.clone()))
            .w_full()
            .h(px(48.))
            .px_3()
            .cursor_pointer()
            .hover(|row| row.bg(theme.list_hover))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(HistoryEvent::Open { commit: id.clone(), path: path.clone() });
            }))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(SharedString::from(commit.subject.clone())))
                    .child(
                        div()
                            .truncate()
                            .text(Text::Sm, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(details)),
                    ),
            )
            .into_any_element()
    }
}

impl Render for RepoHistory {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let title = SharedString::from(format!("History · {}", self.path.as_deref().unwrap_or_default()));
        let header = h_flex()
            .flex_none()
            .h_10()
            .px_3()
            .border_b_1()
            .border_color(theme.border)
            .text(Text::Sm, cx)
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .id("history-title")
                    .role(gpui::Role::Label)
                    .aria_value(title.clone())
                    .min_w_0()
                    .truncate()
                    .child(title),
            );

        let history = self.history(cx).cloned();
        let failed = self
            .requests
            .read(cx)
            .get()
            .iter()
            .find(|request| request.root == self.root && Some(&request.path) == self.path.as_ref())
            .and_then(|request| request.failed.clone());
        let body: AnyElement = match history {
            // Not read yet: an empty list, so nothing shifts when it is.
            None => match failed {
                Some(error) => note(format!("Couldn't read the history: {error}"), cx),
                None => div().into_any_element(),
            },
            Some(history) if history.commits.is_empty() => note("No commits yet".to_owned(), cx),
            Some(history) => uniform_list(
                "history-rows",
                history.commits.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    this.near_end(range.end, cx);
                    range.map(|index| Self::render_row(index, &history, cx)).collect()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element(),
        };
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().font_weight(FontWeight::NORMAL).child(body))
    }
}

/// `text` in the middle of a panel that has nothing else to show.
pub(super) fn note(text: String, cx: &App) -> AnyElement {
    div()
        .id("note")
        .role(gpui::Role::Label)
        .aria_value(SharedString::from(text.clone()))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px_4()
        .text(Text::Sm, cx)
        .text_color(cx.theme().muted_foreground)
        .child(div().max_w_full().text_center().child(SharedString::from(text)))
        .into_any_element()
}
