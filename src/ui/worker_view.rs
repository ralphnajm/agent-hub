//! A bot's thread, read over the page it was opened from (its ticket's), as a
//! review is: with Back, and gone once that page is. It isn't kept across
//! restarts; the ticket is. The ticket's menu is the way in, or the pill of the bot's
//! sessions for one without a ticket: a link to such a thread opens its ticket (`thread_route`). The operator only reads it: see
//! `chat::read_only`.

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Sizable as _, h_flex};

use super::board::Rail;
use super::chat::ChatView;
use super::tickets_view::TicketScope;
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::ui_state::TicketsPage;
use ar_tasks::{TaskId, ThreadRef};

/// A bot's thread shown over a page.
pub(super) struct WorkerView {
    thread: ThreadRef,
    /// The page it's read over; it goes with it.
    over: Page,
}

/// What the main area shows, as far as leaving it closes what's read over it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Page {
    rail: Rail,
    tickets: TicketsPage,
    scope: TicketScope,
    ticket: Option<TaskId>,
    history: bool,
    chat: Option<(PathBuf, String)>,
    bot: Option<String>,
    review: Option<u64>,
    review_history: bool,
}

impl WorkspaceView {
    fn page_now(&self) -> Page {
        Page {
            rail: self.rail(),
            tickets: self.tickets_page(),
            scope: self.board.view().scope,
            ticket: self.task_page_open(),
            history: self.sidebar.history_open,
            chat: self.workspace.active().and_then(|repo| Some((repo.to_path_buf(), self.open.get(repo)?.clone()))),
            bot: self.open_bot_id.clone(),
            review: self.sidebar.review,
            review_history: self.sidebar.review_history_open,
        }
    }

    /// Reads bot's thread `thread` over the page shown.
    pub(super) fn open_worker_view(&mut self, thread: &ThreadRef, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.loaded_chat(thread, window, cx) else { return };
        self.worker_view = Some(WorkerView { thread: thread.clone(), over: self.page_now() });
        chat.update(cx, |chat, cx| chat.focus_input(window, cx));
        cx.notify();
    }

    /// The chat of the thread read over the page shown, while one is.
    pub(super) fn worker_chat(&self) -> Option<&Entity<ChatView>> {
        let view = self.worker_view.as_ref().filter(|view| view.over == self.page_now())?;
        self.chats.get(&view.thread.id)
    }

    /// Lets go of the thread read over a page that isn't shown any more. The
    /// settings only cover it: it's there again after them.
    pub(super) fn leave_worker_view(&mut self) {
        if self.rail() != Rail::Settings && self.worker_chat().is_none() {
            self.worker_view = None;
        }
    }

    /// Back from the thread to the page under it.
    pub(super) fn close_worker_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.worker_view.take().is_none() {
            return;
        }
        if self.tickets_shown() && self.task_page_open().is_some() {
            self.focus_board(window, cx);
        } else {
            self.focus_main(window, cx);
        }
        cx.notify();
    }

    /// Closes what's read over the page, a review and a bot's thread, to go elsewhere.
    pub(super) fn close_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.worker_view = None;
        self.close_review(window, cx);
    }

    /// The top bar over `chat`, a bot's thread: back, its title, and its files.
    pub(super) fn render_worker_header(&self, chat: &Entity<ChatView>, cx: &mut Context<Self>) -> AnyElement {
        let title = self
            .worker_view
            .as_ref()
            .and_then(|view| self.workspace.thread(&view.thread.repo, &view.thread.id))
            .map_or_default(|meta| meta.title.clone());
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl_2()
            .gap_2()
            .text(Text::Sm, cx)
            .child(
                Button::new("worker-back")
                    .icon(icon(IconName::ArrowLeft, IconSize::Md))
                    .ghost()
                    .small()
                    .accessibility_label("Back")
                    .tooltip("Back (Esc)")
                    .on_click(cx.listener(|this, _, window, cx| this.close_worker_view(window, cx))),
            )
            .child(
                div()
                    .id("worker-title")
                    .role(gpui::Role::Label)
                    .aria_value(title.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(title)),
            )
            .child(div().flex_none().h_full().child(chat.update(cx, ChatView::render_header)))
            .into_any_element()
    }
}
