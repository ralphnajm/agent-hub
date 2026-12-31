//! The pages opened over a section's own: a ticket, a pull request, a document, a bot's thread, a
//! process's output, a file. Each fills the main area, with the path to it in the top bar
//! (`trail.rs`, `breadcrumbs.rs`) as the way back, and keeps its state while it's in a path. The
//! section, with what's picked in its sidebar, stays as it is under them.
//!
//! What's clicked in the content area opens from what shows ([`WorkspaceView::open_page`]). The
//! sidebars, the global search and notifications open afresh ([`WorkspaceView::open_fresh`]).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Styled as _, Subscription,
    Window, div, px,
};

use super::board::{Rail, Showing, TaskPage};
use super::breadcrumbs::{self, Crumb, Go, Mark};
use super::chat::ChatView;
use super::documents::DocPage;
use super::files::{FileEvent, FilesPanel};
use super::filter::quick::QuickEdit;
use super::post_page::PostPage;
use super::processes::{ProcessLog, SectionEvent};
use super::pull_request::PullRequestScreen;
use super::resize_handle::workspace_width;
use super::sidebar::path_name;
use super::tickets_sidebar::TicketsPage;
use super::tickets_view::TicketScope;
use super::trail;
use super::workspace::WorkspaceView;
use crate::connectors::OnScreenTask;
use crate::ui::icons::IconName;
use ar_store::processes;
use ar_store::ui_state::{ChatRef, PageStep, SectionPage};
use ar_tasks::documents::DocId;
use ar_tasks::{BotPostId, PullRequestId, PullRequestRef, TaskId, ThreadRef};

/// The view a ticket opened afresh is in: of all tickets.
const ALL_TICKETS: &str = "all";

/// The live state of the pages that are in a path. A pull request's screens are the Pull requests
/// section's too (`pull_requests_page`), and the open file is its chat's files panel's.
#[derive(Default)]
pub(super) struct Pages {
    pub tickets: std::collections::HashMap<TaskId, TaskPage>,
    pub posts: std::collections::HashMap<BotPostId, PostPage>,
    pub documents: std::collections::HashMap<DocId, Entity<DocPage>>,
    pub processes: std::collections::HashMap<String, (Entity<ProcessLog>, Subscription)>,
    /// The files panels with a file open, by chat.
    files: std::collections::HashMap<String, Entity<FilesPanel>>,
    /// Keeps the ticket on screen followed on its host.
    followed: Option<(TaskId, OnScreenTask)>,
    /// Escape took a step back and is still held: what it repeats is nobody's, or it would run on
    /// and stop the turn of the chat it came back to.
    escape_spent: Rc<Cell<bool>>,
}

impl Pages {
    /// Swallows what a held Escape repeats once it took a step back.
    pub fn watch_escape(&self, cx: &mut App) -> Subscription {
        let spent = self.escape_spent.clone();
        cx.intercept_keystrokes(move |event, _, cx| {
            if event.keystroke.key != "escape" {
                spent.set(false);
            } else if spent.get() {
                cx.stop_propagation();
            }
        })
    }

    /// Escape was let go.
    pub fn escape_up(&self) {
        self.escape_spent.set(false);
    }
}

/// Opens `step` from the content area, once what's drawn or changed now is done: a click in a chat
/// comes while the workspace, or the chat, is at work.
pub(crate) fn open_page(step: PageStep, window: &mut Window, cx: &mut App) {
    let Some(workspace) = super::hover_card::workspace(cx) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_page(step, window, cx));
    });
}

/// Opens pull request `id` from the content area on its files, where it's answered: at `file`, or the first.
pub(crate) fn open_review(id: PullRequestId, file: Option<String>, window: &mut Window, cx: &mut App) {
    let Some(workspace) = super::hover_card::workspace(cx) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_page(trail::pull_request(id), window, cx);
            if let Some(screen) = workspace.reviews_page.screen(id).cloned() {
                screen.update(cx, |screen, cx| {
                    screen.show_files(window, cx);
                    if let Some(file) = file {
                        screen.select(&file, cx);
                    }
                });
            }
        });
    });
}

fn document_key(key: &str) -> Option<DocId> {
    key.parse().ok()
}

impl WorkspaceView {
    /// What `section` shows by itself, under the pages opened over it.
    pub(super) fn section_page(&self, section: Rail) -> SectionPage {
        match section {
            Rail::Conversations => {
                if self.sidebar.history_open || self.bot_form.is_some() || self.bot_settings.is_some() {
                    return SectionPage::Plain;
                }
                if let Some(id) = &self.open_bot_id {
                    return SectionPage::Bot { id: id.clone() };
                }
                let chat = self.workspace.active().filter(|_| self.repo_settings.is_none());
                chat.and_then(|repo| Some(ChatRef { repo: repo.to_path_buf(), id: self.open.get(repo)?.clone() }))
                    .map_or(SectionPage::Plain, SectionPage::Chat)
            }
            Rail::Tasks => match self.tickets_page() {
                TicketsPage::All if self.board.showing == Showing::Deleted => SectionPage::DeletedTickets,
                TicketsPage::All => SectionPage::Tickets,
                TicketsPage::Projects => SectionPage::Plain,
                TicketsPage::Project => {
                    self.sidebar.project.clone().map_or(SectionPage::Plain, |key| SectionPage::Project { key })
                }
            },
            Rail::Reviews => self.sidebar.review.map_or(SectionPage::Plain, |id| SectionPage::PullRequest { id }),
            Rail::Repos => (self.sidebar.repo_page.as_ref())
                .map_or(SectionPage::Plain, |page| SectionPage::Repo { repo: page.repo.clone() }),
            Rail::Documents => {
                self.sidebar.document.clone().map_or(SectionPage::Plain, |key| SectionPage::Document { key })
            }
            // What's open in Inbox is the first page of its path.
            Rail::Inbox | Rail::Settings => SectionPage::Plain,
        }
    }

    /// The pages open over the section on screen.
    fn steps(&self) -> &[PageStep] {
        self.trails.steps(self.rail(), &self.section_page(self.rail()))
    }

    /// The page on screen, when it isn't the section's own. The new ticket form covers what's open
    /// in Tickets while it fills the main area.
    pub(super) fn page_on_top(&self) -> Option<&PageStep> {
        if self.rail() == Rail::Tasks && self.writing_ticket() { None } else { self.steps().last() }
    }

    /// The ticket on screen.
    pub(super) fn ticket_on_top(&self) -> Option<TaskId> {
        match self.page_on_top() {
            Some(PageStep::Ticket { id }) => Some(TaskId(*id)),
            _ => None,
        }
    }

    /// The pull request on screen: opened over another page, or picked in Pull requests.
    pub(super) fn review_on_screen(&self) -> Option<PullRequestId> {
        match self.page_on_top() {
            Some(PageStep::PullRequest { id }) => Some(PullRequestId(*id)),
            Some(_) => None,
            None => self.sidebar.review.map(PullRequestId).filter(|_| self.rail() == Rail::Reviews),
        }
    }

    /// Its screen.
    pub(super) fn review_page(&self) -> Option<&Entity<PullRequestScreen>> {
        self.reviews_page.screen(self.review_on_screen()?)
    }

    /// The chat whose file is on screen, or the chat itself.
    pub(super) fn chat_at_hand(&self) -> Option<&Entity<ChatView>> {
        match self.page_on_top() {
            Some(PageStep::File { chat, .. }) => self.chats.get(&chat.id),
            _ => self.visible_chat(),
        }
    }

    /// The nearest chat in the path, under whatever is open over it.
    pub(super) fn chat_under_page(&self) -> Option<&Entity<ChatView>> {
        let chat = self.steps().iter().rev().find_map(|step| match step {
            PageStep::Thread(chat) | PageStep::Process { chat, .. } | PageStep::File { chat, .. } => Some(chat),
            _ => None,
        });
        match chat {
            Some(chat) => self.chats.get(&chat.id),
            None => self.section_chat(),
        }
    }

    // ---- opening and going back ----

    /// Whether what `step` opens is there, over the section's `page`. A ticket in the trash opens
    /// only from Recently deleted.
    fn is_there(&self, page: &SectionPage, step: &PageStep, cx: &App) -> bool {
        let known = |chat: &ChatRef| self.workspace.thread(&chat.repo, &chat.id).is_some();
        match step {
            PageStep::Ticket { id } => self
                .tasks
                .tasks()
                .get_including_deleted(TaskId(*id))
                .is_some_and(|task| task.deleted == (*page == SectionPage::DeletedTickets)),
            PageStep::PullRequest { id } => self.tasks.tasks().review(PullRequestId(*id)).is_some(),
            PageStep::Post { id } => {
                let id = BotPostId(*id);
                match self.post_page(id) {
                    Some(page) => page.is_there(cx),
                    None => self.inbox_title(id, cx).is_some(),
                }
            }
            PageStep::Document { key } => document_key(key).is_some_and(|key| self.documents.read(cx).has(key)),
            PageStep::Thread(chat) => known(chat) || self.runners.contains_key(&chat.id),
            PageStep::Process { id, .. } => match self.pages.processes.get(id) {
                Some((log, _)) => log.read(cx).is_there(cx),
                None => {
                    crate::data::database().read(|read| processes::get(read, id)).is_ok_and(|found| found.is_some())
                }
            },
            // A new chat isn't kept until something is sent.
            PageStep::File { chat, .. } => self.chats.contains_key(&chat.id) || known(chat),
        }
    }

    /// `step`, with a pull request from when they were tickets under its own name.
    fn renamed(&self, step: PageStep) -> PageStep {
        let tasks = self.tasks.tasks();
        match step {
            PageStep::Ticket { id } if tasks.get_including_deleted(TaskId(id)).is_none() => tasks
                .review_named(PullRequestRef::Task(TaskId(id)))
                .map_or(PageStep::Ticket { id }, |review| trail::pull_request(review.id)),
            step => step,
        }
    }

    /// Opens `step` from what's on screen, at the end of its path, or goes back to it if it's
    /// already in there.
    pub(super) fn open_page(&mut self, step: PageStep, window: &mut Window, cx: &mut Context<Self>) {
        let step = self.renamed(step);
        let section = self.rail();
        if section == Rail::Settings {
            self.open_fresh(step, window, cx);
            return;
        }
        let page = self.section_page(section);
        if !self.is_there(&page, &step, cx) {
            tracing::info!(?step, "A link has nothing to open");
            return;
        }
        self.trails.open(section, &page, step);
        self.path_changed(window, cx);
    }

    /// Opens `step` in its own section, with nothing before it: from the sidebar, the search or a
    /// notification. The path of the section on screen stays.
    pub(super) fn open_fresh(&mut self, step: PageStep, window: &mut Window, cx: &mut Context<Self>) {
        match self.renamed(step) {
            step @ PageStep::Ticket { id } => {
                let Some(deleted) = self.tasks.tasks().get_including_deleted(TaskId(id)).map(|task| task.deleted)
                else {
                    return;
                };
                self.show_ticket_board(cx);
                self.show_tickets(TicketScope::All, window, cx);
                if deleted {
                    self.show_deleted(cx);
                } else {
                    // The view that has it, whatever the one last shown leaves out.
                    self.edit_quick(TicketScope::All, &QuickEdit::Apply(ALL_TICKETS.into()), cx);
                }
                self.leave_pages(Rail::Tasks, cx);
                self.open_page(step, window, cx);
            }
            PageStep::PullRequest { id } => {
                self.show_rail(Rail::Reviews, cx);
                self.select_review(PullRequestId(id), true, window, cx);
            }
            PageStep::Document { key } => {
                let Some(key) = document_key(&key) else { return };
                self.show_rail(Rail::Documents, cx);
                self.documents.update(cx, |documents, cx| documents.open_document(key, cx));
                self.picked_document(cx);
            }
            // These have no section of their own.
            PageStep::Post { .. } | PageStep::Thread(_) | PageStep::Process { .. } | PageStep::File { .. } => {}
        }
    }

    /// Goes back to the page `steps` pages over the section's own: none is that one.
    pub(super) fn go_to(&mut self, steps: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.trails.back_to(self.rail(), steps);
        self.path_changed(window, cx);
    }

    /// Goes back to the page this one was opened from; whether there was one.
    pub(super) fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.on_entry() {
            self.back_to_inbox(window, cx);
            return true;
        }
        let Some(steps) = self.steps().len().checked_sub(1) else { return false };
        self.go_to(steps, window, cx);
        true
    }

    /// [`Self::go_back`], by Escape: one step, however long it's held.
    pub(super) fn escape_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.go_back(window, cx) {
            self.pages.escape_spent.set(true);
        }
    }

    /// Stops what runs in the chat open from the inbox, as in Conversations, while the keys are in it:
    /// voice input, the find bar, its turn; whether there was something. What it asks isn't stopped:
    /// Escape leaves that for the list.
    pub(super) fn stop_in_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(chat) = self.entry_chat_with_keys(window).cloned() else { return false };
        let stopped = chat.update(cx, |chat, cx| {
            chat.voice_cancel(cx)
                || chat.close_find(window, cx)
                || (!chat.runner().read(cx).asks_operator() && chat.stop_turn(cx))
        });
        if stopped {
            self.pages.escape_spent.set(true);
        }
        stopped
    }

    /// Closes what's open over `section`'s own page, as something in it is picked.
    pub(super) fn leave_pages(&mut self, section: Rail, cx: &mut Context<Self>) {
        self.trails.back_to(section, 0);
        self.settle_pages(cx);
        cx.notify();
    }

    /// A document was picked in Documents: it shows, with nothing over it.
    pub(super) fn picked_document(&mut self, cx: &mut Context<Self>) {
        self.follow_document(cx);
        self.leave_pages(Rail::Documents, cx);
    }

    /// Notes the document open in Documents, whose page the section's path is over.
    pub(super) fn follow_document(&mut self, cx: &App) {
        self.sidebar.document = self.documents.read(cx).open(cx).map(DocId::key);
    }

    fn close_document(&mut self, cx: &mut Context<Self>) {
        self.documents.update(cx, super::documents::Documents::close);
        self.picked_document(cx);
    }

    /// Takes what's gone out of the paths: a deleted ticket, say. The page before it shows.
    pub(super) fn drop_gone(&mut self, cx: &mut Context<Self>) {
        let mut trails = std::mem::take(&mut self.trails);
        let dropped = trails.retain(|_, page, step| self.is_there(page, step, cx));
        self.trails = trails;
        if dropped {
            self.board.picker = None;
            self.settle_pages(cx);
            cx.notify();
        }
    }

    fn path_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.board.picker = None;
        self.settle_pages(cx);
        self.prepare_page(window, cx);
        self.focus_main(window, cx);
        cx.notify();
    }

    /// Lets go of the pages in no path, and saves what's typed in the documents not on screen.
    pub(super) fn settle_pages(&mut self, cx: &mut Context<Self>) {
        let shown = self.page_on_top().cloned();
        let open: Vec<PageStep> = self.trails.all().cloned().collect();
        self.pages.tickets.retain(|id, _| open.contains(&trail::ticket(*id)));
        self.pages.posts.retain(|id, _| open.contains(&trail::post(*id)));
        self.pages
            .processes
            .retain(|id, _| open.iter().any(|s| matches!(s, PageStep::Process { id: of, .. } if of == id)));
        let mut left = Vec::new();
        self.pages.documents.retain(|key, page| {
            let step = trail::document(*key);
            if shown.as_ref() != Some(&step) {
                page.update(cx, |page, cx| page.pane.update(cx, super::documents::DocPane::flush));
            }
            let kept = open.contains(&step);
            if !kept {
                left.push(page.clone());
            }
            kept
        });
        // A plan is saved through the ticket's rules, by an event the page has to outlive.
        cx.defer(move |_| drop(left));
        self.pages.files.retain(|id, panel| {
            let kept = open.iter().any(|step| matches!(step, PageStep::File { chat, .. } if chat.id == *id));
            if !kept {
                panel.update(cx, FilesPanel::close);
            }
            kept
        });
    }

    // ---- showing ----

    /// Makes the page on screen the first time it's shown (its path may be from before a restart),
    /// and has only it followed on its host.
    pub(super) fn prepare_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(step) = self.page_on_top().cloned() {
            if self.make_page(&step, window, cx) {
                break;
            }
            // What it needs is gone.
            self.trails.retain(|_, _, open| *open != step);
        }
        let ticket = self.ticket_on_top();
        if self.pages.followed.as_ref().map(|(id, _)| *id) != ticket {
            self.pages.followed = ticket.map(|id| (id, OnScreenTask::new(id)));
        }
    }

    fn make_page(&mut self, step: &PageStep, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match step {
            PageStep::Ticket { id } => {
                let id = TaskId(*id);
                if !self.pages.tickets.contains_key(&id) {
                    let deleted = self.tasks.tasks().get(id).is_none();
                    let comment = (!deleted).then(|| Self::comment_box(id, window, cx));
                    let replies = if deleted { BTreeMap::new() } else { Self::drafted_replies(id, window, cx) };
                    let panel = (!deleted).then(|| self.new_ticket_panel(id, cx));
                    self.pages.tickets.insert(id, TaskPage { panel, comment, replies, ..TaskPage::default() });
                    self.follow_work_folder(id, cx);
                    self.refresh_hosted(id, cx);
                }
                true
            }
            PageStep::PullRequest { id } => {
                let id = PullRequestId(*id);
                self.reviews_page.screen(id).is_some() || self.add_review_screen(id, window, cx)
            }
            PageStep::Post { id } => {
                let id = BotPostId(*id);
                self.pages.posts.entry(id).or_insert_with(|| Self::make_post_page(id, window, cx));
                true
            }
            PageStep::Document { key } => {
                let Some(key) = document_key(key) else { return false };
                self.pages.documents.entry(key).or_insert_with(|| {
                    let page = cx.new(DocPage::new);
                    cx.observe(&page, |_, _, cx| cx.notify()).detach();
                    let editor = page.read(cx).pane.clone();
                    Self::watch_doc_pane(&editor, window, cx);
                    editor.update(cx, |editor, cx| editor.open(key, cx));
                    page
                });
                true
            }
            PageStep::Thread(chat) => {
                // A bot's own chat runs as the bot.
                if let Some(bot) = self.bot_of_thread(&chat.id).cloned() {
                    self.bot_runner(&bot, cx);
                }
                self.loaded_chat(&thread_ref(chat), window, cx).is_some()
            }
            PageStep::Process { id, .. } => {
                if !self.pages.processes.contains_key(id) {
                    let log = cx.new(|cx| ProcessLog::new(id, cx));
                    let watch = cx.observe(&log, |this, log, cx| {
                        if !log.read(cx).is_there(cx) {
                            this.drop_gone(cx);
                        }
                        cx.notify();
                    });
                    self.pages.processes.insert(id.clone(), (log, watch));
                }
                true
            }
            PageStep::File { chat, path } => {
                let known = self.chats.get(&chat.id).cloned();
                let Some(view) = known.or_else(|| self.loaded_chat(&thread_ref(chat), window, cx)) else {
                    return false;
                };
                let panel = view.read(cx).panel().clone();
                if panel.read(cx).open_path() != Some(path.as_str()) {
                    panel.update(cx, |panel, cx| panel.open_again(path.clone(), cx));
                }
                self.pages.files.insert(chat.id.clone(), panel);
                true
            }
        }
    }

    /// Gives the keys to the page on screen.
    pub(super) fn focus_page(&mut self, step: &PageStep, window: &mut Window, cx: &mut Context<Self>) {
        match step {
            PageStep::Ticket { .. } => self.focus_board(window, cx),
            PageStep::Post { id } => self.focus_post(BotPostId(*id), window, cx),
            PageStep::PullRequest { .. } => {
                if let Some(screen) = self.review_page().cloned() {
                    screen.update(cx, |screen, cx| screen.focus(window, cx));
                }
            }
            PageStep::Document { key } => {
                if let Some(page) = document_key(key).and_then(|key| self.pages.documents.get(&key)) {
                    page.update(cx, |page, cx| page.pane.update(cx, super::documents::DocPane::focus));
                }
            }
            PageStep::Thread(chat) => {
                if let Some(chat) = self.chats.get(&chat.id).cloned() {
                    chat.update(cx, |chat, cx| chat.focus_input(window, cx));
                }
            }
            PageStep::Process { id, .. } => {
                if let Some((log, _)) = self.pages.processes.get(id) {
                    log.update(cx, |log, cx| log.focus(window, cx));
                }
            }
            PageStep::File { chat, .. } => {
                if let Some(panel) = self.pages.files.get(&chat.id) {
                    let focus = panel.read(cx).focus_file().clone();
                    focus.focus(window, cx);
                }
            }
        }
    }

    /// Whether the pages open in Inbox, whose list takes its part of the window, are in one column:
    /// what's beside their text elsewhere comes under it.
    pub(super) fn one_column(&self, window: &Window, cx: &App) -> bool {
        self.rail() == Rail::Inbox && workspace_width(window, cx) < px(breadcrumbs::NARROW)
    }

    pub(super) fn render_page(&mut self, step: &PageStep, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let one_column = self.one_column(window, cx);
        let page = match step {
            PageStep::Ticket { id } => self.render_ticket(TaskId(*id), window, cx),
            PageStep::Post { id } => self.render_post(BotPostId(*id), window, cx),
            PageStep::PullRequest { .. } => self.review_page().cloned().map(IntoElement::into_any_element),
            PageStep::Document { key } => {
                document_key(key).and_then(|key| self.pages.documents.get(&key).cloned()).map(|page| {
                    page.update(cx, |page, _| page.one_column = one_column);
                    page.into_any_element()
                })
            }
            PageStep::Thread(chat) => self.chats.get(&chat.id).map(|chat| chat.clone().into_any_element()),
            PageStep::Process { id, .. } => self.pages.processes.get(id).map(|(log, _)| log.clone().into_any_element()),
            PageStep::File { chat, .. } => {
                let chat = self.chats.get(&chat.id).cloned();
                chat.map(|chat| chat.update(cx, |chat, cx| chat.render_file_page(window, cx)))
            }
        };
        div().flex_1().min_w_0().h_full().children(page).into_any_element()
    }

    /// What the top bar has on the right for the page on screen.
    pub(super) fn page_actions(&mut self, step: &PageStep, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match step {
            PageStep::Ticket { id } => self.ticket_actions(TaskId(*id), window, cx),
            PageStep::Post { .. } => Vec::new(),
            PageStep::PullRequest { .. } => {
                let screen = self.review_page().cloned();
                screen.map_or_default(|screen| screen.update(cx, |s, cx| s.header_actions(window, cx)))
            }
            PageStep::Document { key } => {
                document_key(key).and_then(|key| self.plan_decision_controls(key, window, cx)).into_iter().collect()
            }
            // It has no repo, so no files.
            PageStep::Thread(chat) if self.bot_of_thread(&chat.id).is_some() => Vec::new(),
            PageStep::Thread(chat) | PageStep::File { chat, .. } => {
                let chat = self.chats.get(&chat.id).cloned();
                chat.map_or_default(|chat| chat.update(cx, ChatView::header_actions))
            }
            PageStep::Process { id, .. } => {
                let log = self.pages.processes.get(id).map(|(log, _)| log.clone());
                log.map_or_default(|log| log.update(cx, ProcessLog::header_actions))
            }
        }
    }

    /// Opens the files and processes picked in `chat`, or beside it, as pages.
    pub(super) fn open_from_chat(chat: &Entity<ChatView>, window: &mut Window, cx: &mut Context<Self>) {
        let runner = chat.read(cx).runner().read(cx);
        let of = ChatRef { repo: runner.cwd().to_path_buf(), id: runner.id().to_owned() };
        let (panel, processes) = (chat.read(cx).panel().clone(), chat.read(cx).processes().clone());
        let from = of.clone();
        cx.subscribe_in(&panel, window, move |this, _, event: &FileEvent, window, cx| match event {
            FileEvent::Opened(path) | FileEvent::Stepped(path) => {
                this.open_page(PageStep::File { chat: from.clone(), path: path.clone() }, window, cx);
            }
            FileEvent::History(_) => {}
        })
        .detach();
        cx.subscribe_in(&processes, window, move |this, _, SectionEvent::Open(id), window, cx| {
            this.open_page(PageStep::Process { chat: of.clone(), id: id.clone() }, window, cx);
        })
        .detach();
    }

    // ---- the path in the top bar ----

    /// The top bar with the path to what's on screen, and `actions` on the right.
    pub(super) fn render_path(&self, actions: Vec<AnyElement>, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        breadcrumbs::bar(&self.crumbs(cx), actions, window, cx)
    }

    /// The path to what's on screen.
    pub(super) fn crumbs(&self, cx: &mut Context<Self>) -> Vec<Crumb> {
        let mut crumbs = self.section_crumbs(cx);
        if self.page_on_top().is_some() {
            let steps = self.steps();
            crumbs.extend(steps.iter().enumerate().map(|(index, step)| Crumb {
                label: self.step_label(step, cx).into(),
                mark: None,
                go: Self::go(cx, move |this, window, cx| this.go_to(index + 1, window, cx)),
                copy: match step {
                    PageStep::Ticket { id } => Some((self.ticket_copy.clone(), TaskId(*id))),
                    _ => None,
                },
            }));
        }
        crumbs
    }

    fn go(cx: &Context<Self>, go: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> Go {
        let view = cx.weak_entity();
        Rc::new(move |window, cx| {
            let _ = view.update(cx, |this, cx| go(this, window, cx));
        })
    }

    /// The crumbs of the section's own page: its name, and what's picked in it where the section
    /// has a page without.
    fn section_crumbs(&self, cx: &mut Context<Self>) -> Vec<Crumb> {
        let own = Self::go(cx, |this, window, cx| this.go_to(0, window, cx));
        let crumb = |mark: Mark, label: String, go: &Go| Crumb {
            label: label.into(),
            mark: Some(mark),
            go: go.clone(),
            copy: None,
        };
        let picked = |label: String| Crumb { label: label.into(), mark: None, go: own.clone(), copy: None };
        match self.rail() {
            Rail::Inbox => {
                let list = Self::go(cx, Self::back_to_inbox);
                vec![crumb(Mark::Icon(IconName::Inbox), "Inbox".into(), &list)]
            }
            Rail::Conversations => {
                let chats = || Mark::Icon(IconName::Chats);
                if self.bot_form.is_some() {
                    return vec![crumb(Mark::Icon(IconName::Bot), "New bot".into(), &own)];
                }
                if self.bot_side() {
                    let bot = self.open_bot_id.as_ref().and_then(|id| self.bots.iter().find(|bot| bot.id == *id));
                    let Some(bot) = bot else {
                        return vec![crumb(Mark::Icon(IconName::Bot), "Bots".into(), &own)];
                    };
                    let mark = Mark::Bot(bot.id.clone());
                    if self.bot_settings.is_some() {
                        let id = bot.id.clone();
                        let back = Self::go(cx, move |this, window, cx| this.open_bot(&id, window, cx));
                        return vec![crumb(mark, bot.name.clone(), &back), picked("Settings".into())];
                    }
                    return vec![crumb(mark, bot.name.clone(), &own)];
                }
                let title = match self.section_page(Rail::Conversations) {
                    SectionPage::Chat(chat) => self.chat_title(&chat),
                    _ => None,
                };
                vec![crumb(chats(), title.unwrap_or_else(|| "New chat".into()), &own)]
            }
            Rail::Tasks => {
                let tickets = Mark::Icon(IconName::Kanban);
                match self.section_page(Rail::Tasks) {
                    SectionPage::DeletedTickets => vec![crumb(tickets, "Recently deleted".into(), &own)],
                    SectionPage::Project { .. } => {
                        let projects = Self::go(cx, Self::show_all_projects);
                        let name = self.open_project().map_or_default(|project| project.name.clone());
                        vec![crumb(Mark::Icon(IconName::Cube), "Projects".into(), &projects), picked(name)]
                    }
                    SectionPage::Plain => vec![crumb(Mark::Icon(IconName::Cube), "Projects".into(), &own)],
                    _ => vec![crumb(tickets, self.board.view().active().name, &own)],
                }
            }
            Rail::Reviews => {
                let list = Self::go(cx, Self::deselect_review);
                let open = self.sidebar.review.map(|id| picked(self.review_key(PullRequestId(id))));
                let list = crumb(Mark::Icon(IconName::GitPullRequest), "Pull requests".into(), &list);
                std::iter::once(list).chain(open).collect()
            }
            Rail::Repos => {
                let repo = self.sidebar.repo_page.as_ref().map_or_else(|| "Repos".into(), |page| path_name(&page.repo));
                vec![crumb(Mark::Icon(IconName::Repo), repo, &own)]
            }
            Rail::Documents => {
                let list = Self::go(cx, |this, _, cx| this.close_document(cx));
                let open = self.documents.read(cx).open(cx).map(|key| picked(key.key()));
                let list = crumb(Mark::Icon(IconName::FileText), "Documents".into(), &list);
                std::iter::once(list).chain(open).collect()
            }
            Rail::Settings => Vec::new(),
        }
    }

    fn chat_title(&self, chat: &ChatRef) -> Option<String> {
        self.workspace.thread(&chat.repo, &chat.id).map(|meta| meta.title.clone()).filter(|title| !title.is_empty())
    }

    fn review_key(&self, id: PullRequestId) -> String {
        self.tasks.tasks().review(id).map_or_else(|| id.to_string(), ar_tasks::PullRequest::key)
    }

    /// A page by its short name: its key, or what a process, file or thread is called.
    fn step_label(&self, step: &PageStep, cx: &App) -> String {
        match step {
            PageStep::Ticket { id } => self.tasks.tasks().key_of(TaskId(*id)),
            PageStep::PullRequest { id } => self.review_key(PullRequestId(*id)),
            PageStep::Post { id } => self.inbox_title(BotPostId(*id), cx).unwrap_or_default(),
            PageStep::Document { key } => key.clone(),
            PageStep::Thread(chat) => match self.bot_of_thread(&chat.id) {
                Some(bot) => bot.name.clone(),
                None => self.chat_title(chat).unwrap_or_else(|| "Chat".into()),
            },
            PageStep::Process { id, .. } => {
                let shown = self.pages.processes.get(id).and_then(|(log, _)| log.read(cx).label(cx));
                shown.unwrap_or_else(|| id.clone())
            }
            PageStep::File { path, .. } => path_name(Path::new(path)),
        }
    }
}

fn thread_ref(chat: &ChatRef) -> ThreadRef {
    ThreadRef { repo: chat.repo.clone(), id: chat.id.clone() }
}
