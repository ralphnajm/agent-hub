//! The command dispatch: what has a shortcut and works on the whole window
//! runs through [`WorkspaceView::run`], whether by its keys, a button or a
//! menu, which counts it ([`crate::app_usage`]). And which screens and tabs
//! are shown, looked at as the window draws, so every way to one is counted.

use std::collections::BTreeSet;

use gpui::{App, Context, Entity, EntityId, Window};
use gpui_component::WindowExt as _;

use super::board::{Rail, Showing};
use super::pull_request::{PullRequestScreen, ScreenTab};
use super::tickets_sidebar::TicketsPage;
use super::tickets_view::TicketScope;
use super::workspace::{WorkspaceView, show_shortcuts};
use crate::app_usage::{ran, record};
use ar_data::app_usage::{Command, Count, How, Place};
use ar_store::settings::schema::Tab;
use ar_store::ui_state::{PageStep, ProjectTab, RepoTab, ViewLayout};
use ar_tasks::PullRequestId;

/// How an action came about: by its keys, or from a button that dispatches it.
pub(super) fn dispatched(window: &Window) -> How {
    if window.last_input_was_keyboard() { How::Shortcut } else { How::Button }
}

/// What the window shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Shown {
    /// The screen in the main area, on its tab.
    screen: Option<Place>,
    /// The chat on it.
    chat: Option<EntityId>,
    /// What's open beside or over it.
    beside: BTreeSet<Place>,
}

impl Shown {
    /// What was opened since `before`. On another screen or chat, what's beside it came
    /// back with it rather than being opened.
    fn opened_since(&self, before: &Self) -> Vec<Place> {
        if self.screen != before.screen {
            return self.screen.into_iter().collect();
        }
        if self.chat != before.chat {
            return Vec::new();
        }
        self.beside.difference(&before.beside).copied().collect()
    }
}

fn review_tab(screen: &PullRequestScreen) -> Place {
    match screen.tab {
        ScreenTab::Overview => Place::PullRequestOverview,
        ScreenTab::Files => Place::PullRequestFiles,
    }
}

fn settings_tab(tab: Tab) -> Place {
    match tab {
        Tab::General => Place::SettingsGeneral,
        Tab::Appearance => Place::SettingsAppearance,
        Tab::Models => Place::SettingsModels,
        Tab::Integrations => Place::SettingsIntegrations,
        Tab::Tasks => Place::SettingsTickets,
        Tab::Keyboard => Place::SettingsKeyboard,
        Tab::Storage => Place::SettingsStorage,
        Tab::About => Place::SettingsAbout,
    }
}

impl WorkspaceView {
    /// Runs `command` for the user, and counts it. (Stopping the agent and voice input
    /// are the chat's, which counts them when they do something.)
    pub(super) fn run(&mut self, command: Command, how: How, window: &mut Window, cx: &mut Context<Self>) {
        // The same keys close the search.
        if !(command == Command::Search && self.quick_open.read(cx).is_shown()) {
            ran(command, how);
        }
        match command {
            Command::NewChat => self.new_chat(window, cx),
            Command::FocusMessage => {
                if self.sidebar.history_open {
                    self.focus_history(window, cx);
                } else if let Some(chat) = self.visible_chat().cloned() {
                    chat.update(cx, |chat, cx| chat.focus_input(window, cx));
                }
            }
            Command::NextChat => self.step_thread(1, window, cx),
            Command::PreviousChat => self.step_thread(-1, window, cx),
            Command::FindInChat => {
                self.find_on_page(window, cx);
            }
            Command::FindInChanges => {
                if let Some(review) = self.review_to_search(window, cx) {
                    review.update(cx, |review, cx| review.open_find(window, cx));
                }
            }
            Command::NextPullRequest => self.next_review(window, cx),
            Command::Search => self.toggle_quick_open(window, cx),
            Command::NewTicket => self.new_ticket_here(window, cx),
            Command::SearchTickets => self.search_tickets(window, cx),
            Command::FilterTickets => self.open_task_filters(window, cx),
            Command::ToggleSidebar => self.toggle_sidebar(cx),
            Command::ToggleTerminal => self.toggle_terminal(window, cx),
            Command::Shortcuts => show_shortcuts(window, cx),
            Command::Settings => self.open_app_settings(window, cx),
            // Run where they're counted, with what they act on.
            Command::NumberedChat
            | Command::InboxRead
            | Command::InboxDelete
            | Command::InboxReadAll
            | Command::InboxDeleteRead
            | Command::InboxReply
            | Command::StopAgent
            | Command::VoiceInput
            | Command::TicketStatus
            | Command::TicketPriority
            | Command::TicketAssignee
            | Command::TicketRun
            | Command::TicketProject
            | Command::TicketMilestone
            | Command::TicketLabels
            | Command::Fetch
            | Command::SearchCommits => {}
        }
    }

    /// The pull request Ctrl+F finds text in: the one on screen, if it shows its Files and nothing
    /// over it has the keys.
    pub(super) fn review_to_search(&self, window: &mut Window, cx: &mut App) -> Option<Entity<PullRequestScreen>> {
        let page = self.review_page()?.clone();
        let free = !window.has_focused_input(cx) || page.read(cx).has_focus(window, cx);
        (free && page.read(cx).tab == ScreenTab::Files).then_some(page)
    }

    /// Opens the bar that finds text in what's on screen: a chat, or a process's output. Whether
    /// that has one.
    pub(super) fn find_on_page(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(PageStep::Process { id, .. }) = self.page_on_top() {
            if let Some((log, _)) = self.pages.processes.get(id) {
                log.update(cx, |log, cx| log.open_find(window, cx));
            }
            return true;
        }
        let Some(chat) = self.visible_chat() else { return false };
        chat.update(cx, |chat, cx| chat.open_find(window, cx));
        true
    }

    /// Closes that bar; whether it was open.
    pub(super) fn close_find_on_page(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(PageStep::Process { id, .. }) = self.page_on_top() {
            let log = self.pages.processes.get(id);
            return log.is_some_and(|(log, _)| log.update(cx, |log, cx| log.close_find(window, cx)));
        }
        self.visible_chat().is_some_and(|chat| chat.update(cx, |chat, cx| chat.close_find(window, cx)))
    }

    /// Counts the screens, tabs and panels that came on screen since the window last drew.
    /// What the app starts on isn't counted: nobody opened it.
    pub(super) fn count_places(&mut self, cx: &App) {
        let now = self.shown_now(cx);
        if let Some(before) = &self.shown {
            for place in now.opened_since(before) {
                record(Count::Opened(place));
            }
        }
        self.shown = Some(now);
    }

    fn shown_now(&self, cx: &App) -> Shown {
        let screen = match self.page_on_top() {
            None => self.section_shown(cx),
            Some(PageStep::Ticket { .. }) if self.on_entry() => Some(Place::InboxTicket),
            Some(PageStep::PullRequest { .. }) if self.on_entry() => Some(Place::InboxPullRequest),
            Some(PageStep::Document { .. }) if self.on_entry() => Some(Place::InboxPlan),
            Some(PageStep::Thread(_)) if self.on_entry() => Some(Place::InboxChat),
            Some(PageStep::Post { .. }) => Some(Place::InboxPost),
            Some(PageStep::Ticket { .. }) => Some(Place::Ticket),
            Some(PageStep::PullRequest { .. }) => self.review_page().map(|screen| review_tab(screen.read(cx))),
            Some(PageStep::Document { .. }) => Some(Place::Documents),
            Some(PageStep::Thread(_)) => Some(Place::WorkerThread),
            Some(PageStep::Process { .. }) => Some(Place::Process),
            Some(PageStep::File { .. }) => Some(Place::ChatFile),
        };
        let chat = self.visible_chat();
        let mut beside = BTreeSet::new();
        let files = chat.and_then(|chat| chat.read(cx).files_place(cx));
        if let Some(files) = files.filter(|files| !files.panel_hidden) {
            beside.insert(if files.tab == "files" { Place::ChatFiles } else { Place::ChatChanges });
        }
        if self.terminals_open(cx) {
            beside.insert(Place::Terminal);
        }
        if self.branch_picker.is_some() {
            beside.insert(Place::RepoBranches);
        }
        if self.board.new_task.as_ref().is_some_and(|form| form.open) {
            beside.insert(Place::NewTicket);
        }
        Shown { screen, chat: chat.map(Entity::entity_id), beside }
    }

    /// The rail's section on screen: which of its pages, on which tab.
    fn section_shown(&self, cx: &App) -> Option<Place> {
        Some(match self.rail() {
            Rail::Inbox => Place::Inbox,
            Rail::Conversations if self.sidebar.history_open => Place::ChatHistory,
            Rail::Conversations if self.bot_form.is_some() => Place::NewBot,
            Rail::Conversations if self.bot_settings.is_some() => Place::BotSettings,
            Rail::Conversations if self.open_bot_id.is_some() => Place::Bot,
            Rail::Conversations if self.repo_settings.is_some() => Place::RepoSettings,
            Rail::Conversations => {
                self.active_chat()?;
                Place::Chat
            }
            Rail::Tasks if self.tickets_shown() => self.tickets_view_shown(),
            Rail::Tasks if self.tickets_page() == TicketsPage::Projects => Place::Projects,
            Rail::Tasks if self.project_tab() == ProjectTab::Updates => Place::ProjectUpdates,
            Rail::Tasks => Place::ProjectOverview,
            Rail::Reviews if self.review_history_showing() => Place::PullRequestHistory,
            Rail::Reviews => {
                let open = self.sidebar.review.and_then(|id| self.reviews_page.screen(PullRequestId(id)));
                open.map_or(Place::PullRequests, |screen| review_tab(screen.read(cx)))
            }
            Rail::Repos => match &self.sidebar.repo_page {
                None => Place::Repos,
                Some(page) => match self.active_tab(&page.repo) {
                    None => Place::RepoGraph,
                    Some(RepoTab::File { .. }) => Place::RepoFile,
                    Some(RepoTab::Commit { .. }) => Place::RepoCommit,
                    Some(RepoTab::Working { .. }) => Place::RepoUncommitted,
                    Some(RepoTab::Settings) => Place::RepoSettings,
                },
            },
            Rail::Documents => Place::Documents,
            Rail::Settings => settings_tab(self.app_settings.as_ref()?.read(cx).tab()),
        })
    }

    fn tickets_view_shown(&self) -> Place {
        let view = self.board.view();
        if self.board.showing == Showing::Deleted {
            Place::TicketsDeleted
        } else if view.scope != TicketScope::All {
            Place::ProjectTickets
        } else if view.layout() == ViewLayout::List {
            Place::TicketsList
        } else {
            Place::TicketsBoard
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(screen: Place, chat: Option<u64>, beside: &[Place]) -> Shown {
        Shown { screen: Some(screen), chat: chat.map(EntityId::from), beside: beside.iter().copied().collect() }
    }

    #[test]
    fn a_place_counts_as_it_comes_on_screen_and_not_while_it_stays() {
        let chat = shown(Place::Chat, Some(1), &[]);
        assert_eq!(chat.opened_since(&chat), []);
        let board = shown(Place::TicketsBoard, None, &[]);
        assert_eq!(board.opened_since(&chat), [Place::TicketsBoard]);
        // A panel opened beside the chat, then another in its place.
        let changes = shown(Place::Chat, Some(1), &[Place::ChatChanges]);
        assert_eq!(changes.opened_since(&chat), [Place::ChatChanges]);
        let files = shown(Place::Chat, Some(1), &[Place::ChatFiles]);
        assert_eq!(files.opened_since(&changes), [Place::ChatFiles]);
        assert_eq!(chat.opened_since(&files), []);
        // Back from the board, or from another chat, the panel is there again: only the screen counts.
        assert_eq!(files.opened_since(&board), [Place::Chat]);
        assert_eq!(files.opened_since(&shown(Place::Chat, Some(2), &[])), []);
    }
}
