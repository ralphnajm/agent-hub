//! Repos' history panel, beside the file or diff open: the commits that
//! changed the file (renames followed), newest first, with a page showing at
//! once and the next as the list scrolls. Each opens the file's diff in the
//! commit, under the name it had then, with the one open marked, and leads to
//! its place in the graph. Nothing here runs git: it follows what the git connector read
//! (`ar_store::git_history`) and asks it for more.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollStrategy, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Subscription, UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::clock::now;
use crate::data::Live;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::Entity as _;
use ar_store::git_history::{self, GitHistory, GitHistoryAction, HistoryCommit, HistoryRequest};
use ar_store::threads::relative_time;
use ar_store::ui_state::HistoryOf;

/// What the panel tells whoever shows it.
pub enum HistoryEvent {
    /// The user picked what `commit` changed in `path`.
    Open { commit: String, path: String },
    /// The user wants to see `commit` in the graph.
    ShowInGraph { commit: String },
}

impl EventEmitter<HistoryEvent> for RepoHistory {}

/// The history panel of one repo.
pub struct RepoHistory {
    root: PathBuf,
    /// Whose history it lists; none before the first.
    of: Option<HistoryOf>,
    /// The commit whose diff is open.
    open: Option<String>,
    /// Whether the list has yet to scroll to it.
    reveal: bool,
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
            of: None,
            open: None,
            reveal: false,
            history: None,
            requests,
            asked: 0,
            scroll: UniformListScrollHandle::new(),
            following: None,
        }
    }

    /// Lists the history `of` a file, asking for it, with the commit `open` marked.
    pub fn show(&mut self, of: HistoryOf, open: Option<String>, cx: &mut Context<Self>) {
        let same = self.of.as_ref() == Some(&of);
        if same && self.open == open {
            return;
        }
        self.reveal = open.is_some();
        self.open = open;
        if !same {
            self.of = Some(of.clone());
            let root = self.root.clone();
            let history = Live::new(&[GitHistory::KIND], move |read| git_history::history(read, &root, &of), cx);
            self.following = Some(cx.observe(&history, |this, _, cx| {
                this.scroll_to_open(cx);
                cx.notify();
            }));
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            // As deep as it is, so the connector has nothing to add to it.
            let kept = history.read(cx).get().as_ref().map_or(0, |history| history.commits.len());
            self.history = Some(history);
            self.asked = kept.max(git_history::PAGE);
            self.ask(self.asked, cx);
        }
        self.scroll_to_open(cx);
        cx.notify();
    }

    fn ask(&self, want: usize, cx: &mut Context<Self>) {
        let Some(of) = self.of.clone() else { return };
        let action = GitHistoryAction::Ask { root: self.root.clone(), of, want };
        crate::data::apply(ar_data::Actor::App, action, cx);
    }

    /// Scrolls to the commit open, once it's listed.
    fn scroll_to_open(&mut self, cx: &mut Context<Self>) {
        let at = self.position(cx).filter(|_| self.reveal);
        if let Some(at) = at {
            self.reveal = false;
            self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        }
    }

    /// The place of the commit open among those listed.
    fn position(&self, cx: &Context<Self>) -> Option<usize> {
        let open = self.open.as_ref()?;
        self.history(cx)?.commits.iter().position(|commit| commit.id == *open)
    }

    /// Opens the commit `delta` places down the list from the one open; the newest where that isn't listed.
    pub fn step(&self, delta: isize, cx: &mut Context<Self>) {
        let next = match self.position(cx) {
            Some(at) => at.checked_add_signed(delta),
            None => Some(0),
        };
        let commit = next.and_then(|next| self.history(cx)?.commits.get(next));
        if let Some((commit, path)) = commit.map(|commit| (commit.id.clone(), commit.path.clone())) {
            cx.emit(HistoryEvent::Open { commit, path });
        }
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

    fn render_row(&self, index: usize, history: &GitHistory, cx: &mut Context<Self>) -> AnyElement {
        let commit = &history.commits[index];
        let (id, path) = (commit.id.clone(), commit.path.clone());
        let open = self.open.as_ref() == Some(&commit.id);
        let (view, in_graph) = (cx.weak_entity(), commit.id.clone());
        let details = format!("{} · {} · {}", commit.author, relative_time(now(), commit.time), commit.short_id());
        commit_row(("history-commit", index), commit, details, open, cx)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(HistoryEvent::Open { commit: id.clone(), path: path.clone() });
            }))
            .context_menu(move |menu, _, _| {
                let (view, commit) = (view.clone(), in_graph.clone());
                menu.item(PopupMenuItem::new("Show in graph").icon(icon(IconName::Network, IconSize::Sm)).on_click(
                    move |_, _, cx| {
                        let commit = commit.clone();
                        let _ = view.update(cx, |_, cx| cx.emit(HistoryEvent::ShowInGraph { commit }));
                    },
                ))
            })
            .into_any_element()
    }
}

impl Render for RepoHistory {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let title = SharedString::from(format!("History · {}", self.of.as_ref().map_or("", |of| of.path.as_str())));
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
            .find(|request| request.root == self.root && Some(request.of()) == self.of)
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
                    range.map(|index| this.render_row(index, &history, cx)).collect()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element(),
        };
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().font_weight(FontWeight::NORMAL).child(body))
    }
}

/// The row of a commit in a flat list, its `details` under what it says: the caller's to click.
pub(super) fn commit_row(
    id: impl Into<gpui::ElementId>,
    commit: &HistoryCommit,
    details: String,
    picked: bool,
    cx: &App,
) -> Stateful<gpui::Div> {
    let theme = cx.theme().clone();
    h_flex()
        .id(id)
        .role(gpui::Role::ListItem)
        .aria_label(SharedString::from(commit.subject.clone()))
        .aria_value(SharedString::from(details.clone()))
        .w_full()
        .h(px(48.))
        .px_3()
        .tab_index(0)
        .cursor_pointer()
        .aria_selected(picked)
        .hover(|row| row.bg(theme.list_hover))
        .when(picked, |row| row.bg(theme.list_active))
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
