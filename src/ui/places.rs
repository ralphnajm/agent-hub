//! Where the user left the app: kept in the database as it changes, and
//! put back on start. The workspace notes its places each time it draws
//! (the store writes only when something changed), and restores them when
//! it opens and when a repo is shown again.

use std::path::Path;
use std::sync::OnceLock;

use gpui::{App, Context, Entity, Global, Subscription};

use super::board::{Board, COLUMNS, Rail, Showing};
use super::tickets_sidebar::TicketsPage;
use super::tickets_view::{TicketScope, column_view};
use super::workspace::WorkspaceView;
use ar_store::ui_state::{self, BoardState, UiState, UiStore};
use ar_tasks::{ProjectId, TaskId};

/// The scroll key of the list of every project.
const PROJECTS_LIST_VIEW: &str = "projects-list";

/// The app's UI state.
pub fn store() -> &'static UiStore {
    static STORE: OnceLock<UiStore> = OnceLock::new();
    STORE.get_or_init(|| UiStore::new(crate::data::database().clone(), ui_state::DEBOUNCE))
}

struct PlacesQuery {
    _query: Entity<crate::data::Live<UiState>>,
    _watch: Subscription,
}

impl Global for PlacesQuery {}

pub fn init(cx: &mut App) {
    let query = crate::data::Live::new(&[ui_state::KIND], ui_state::read, cx);
    let watch = cx.observe(&query, |_, _| store().refresh());
    cx.set_global(PlacesQuery { _query: query, _watch: watch });
}

impl WorkspaceView {
    /// Notes where the user is now.
    pub(super) fn note_places(&self, cx: &App) {
        let settings_open = self.repo_settings.as_ref().map(|settings| settings.read(cx).repo().to_path_buf());
        let opened: Vec<_> = self
            .open
            .iter()
            .map(|(repo, id)| (repo.clone(), self.chats.get(id).and_then(|chat| chat.read(cx).files_place(cx))))
            .collect();
        // The chat open, in whichever repo; a new one not sent yet isn't kept, its draft is.
        let chat = self.workspace.active().and_then(|repo| {
            let id = self.open.get(repo)?;
            let started = self.runners.get(id).is_some_and(|runner| runner.read(cx).meta(cx).is_some());
            started.then(|| (repo.to_path_buf(), id.clone()))
        });
        let new_task = self.board.new_task.as_ref().and_then(|form| form.draft(cx));
        let mut sidebar = self.sidebar.clone();
        sidebar.bot_worker = self.open_worker.as_ref().map(|thread| (thread.repo.clone(), thread.id.clone()));
        self.note_repos(&mut sidebar, cx);
        self.documents.read(cx).note(&mut sidebar, cx);
        store().update_debounced(|state| {
            state.chat = chat;
            for (repo, files) in opened {
                let entry = state.repos.entry(repo.clone()).or_default();
                entry.thread = None;
                entry.files = files;
                entry.settings_open = settings_open.as_deref() == Some(repo.as_path());
            }
            state
                .repos
                .retain(|repo, entry| self.workspace.has_chats(repo) && *entry != ui_state::RepoState::default());
            state.task = self.board.view().page.selected.map(|id| id.0);
            state.bot.clone_from(&self.open_bot_id);
            state.bot_settings_open = self.bot_settings.is_some();
            note_board(&self.board, state);
            state.sidebar = sidebar;
            state.board_drafts.new_task = new_task;
        });
        // Where the board and the list are scrolled to; at the start, nothing is kept.
        for view in self.board.views() {
            let offsets = [view.board_scroll.offset().x, view.list_scroll.offset().y];
            for (key, offset) in view.scope.scroll_keys().into_iter().zip(offsets) {
                store().scrolled(key, ui_state::Anchor { item: 0, offset: -f32::from(offset) });
            }
            for (key, scroll) in view.scope.column_scroll_keys().into_iter().zip(&view.column_scrolls) {
                store().scrolled(key, ui_state::Anchor { item: 0, offset: -f32::from(scroll.offset().y) });
            }
        }
        let list = self.projects_page.list_scroll.offset().y;
        store().scrolled(PROJECTS_LIST_VIEW.to_owned(), ui_state::Anchor { item: 0, offset: -f32::from(list) });
        for (key, scroll) in &self.projects_page.scrolls {
            store().scrolled(key.clone(), ui_state::Anchor { item: 0, offset: -f32::from(scroll.offset().y) });
        }
        if self.sidebar_visible() {
            let section = self.rail();
            let offset = self.sidebar_scroll[&section].offset().y;
            store().scrolled(section.scroll_key().to_owned(), ui_state::Anchor { item: 0, offset: -f32::from(offset) });
        }
    }

    /// The thread to open in `repo`: the chat open when the app last
    /// closed, if it's of `repo` and still there. Before the open chat
    /// was kept for all repos, each kept its own.
    pub(super) fn saved_thread(&self, repo: &Path) -> Option<String> {
        let id = store().read(|state| match &state.chat {
            Some((chat_repo, id)) => (chat_repo == repo).then(|| id.clone()),
            None => state.repos.get(repo)?.thread.clone(),
        })?;
        self.workspace.thread(repo, &id).map(|thread| thread.id.clone())
    }

    /// Test hooks for screenshots of a restart, which can't type or click
    /// (debug builds): `AR_TEST_DRAFT=text` writes text in the open thread's
    /// message box, `AR_TEST_FILE=path` opens a file in its viewer.
    #[cfg(debug_assertions)]
    pub(super) fn test_places(&mut self, repo: &Path, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(chat) = self.open_chat(repo).cloned() else { return };
        if let Ok(path) = std::env::var("AR_TEST_FILE") {
            chat.update(cx, |chat, cx| chat.reveal(path, None, cx));
        }
        if let Ok(text) = std::env::var("AR_TEST_DRAFT") {
            chat.update(cx, |chat, cx| chat.test_draft(&text, window, cx));
        }
    }

    /// Opens `repo`'s file viewer where it was when the app last closed.
    pub(super) fn restore_files(&mut self, repo: &Path, cx: &mut Context<Self>) {
        let Some(place) = store().read(|state| state.repos.get(repo)?.files.clone()) else { return };
        if let Some(chat) = self.open_chat(repo).cloned() {
            chat.update(cx, |chat, cx| chat.show_files_at(&place, cx));
        }
    }

    /// Puts back what was open when the app last closed: the repo's
    /// settings, the task, the bot and its settings, and the board's choices.
    pub(super) fn restore_places(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let state = store().get();
        if let Some(active) = self.workspace.active().map(Path::to_path_buf)
            && state.repos.get(&active).is_some_and(|repo| repo.settings_open)
        {
            self.toggle_settings(&active, window, cx);
        }
        apply_board(&mut self.board, &state);
        // A project's page shows its own view, with the ticket left open in it.
        let project = self.open_project().filter(|_| self.tickets_page() == TicketsPage::Project);
        let scope = project.map_or(TicketScope::All, |project| TicketScope::Project(project.id));
        if scope != TicketScope::All {
            self.show_tickets(scope, window, cx);
        }
        if let Some(id) = state.task.map(TaskId)
            && self.tasks.tasks().get_including_deleted(id).is_some()
        {
            self.show_tickets(scope, window, cx);
            self.open_task_detail(id, window, cx);
        }
        if let Some(bot) = state.bot.filter(|bot| self.bots.iter().any(|known| known.id == *bot)) {
            if state.bot_settings_open {
                let section = self.rail();
                self.open_bot_settings(&bot, window, cx);
                self.show_rail(section, cx);
            } else {
                self.open_bot_id = Some(bot);
            }
        }
        // Where the boards and the lists were scrolled to.
        for view in self.board.views() {
            let [board, list] = view.scope.scroll_keys();
            if let Some(anchor) = state.scroll.get(&board) {
                view.board_scroll.set_offset(gpui::point(gpui::px(-anchor.offset), gpui::px(0.)));
            }
            if let Some(anchor) = state.scroll.get(&list) {
                view.list_scroll.set_offset(gpui::point(gpui::px(0.), gpui::px(-anchor.offset)));
            }
            for (key, scroll) in view.scope.column_scroll_keys().iter().zip(&view.column_scrolls) {
                if let Some(anchor) = state.scroll.get(key) {
                    scroll.set_offset(gpui::point(gpui::px(0.), gpui::px(-anchor.offset)));
                }
            }
        }
        if let Some(anchor) = state.scroll.get(PROJECTS_LIST_VIEW) {
            self.projects_page.list_scroll.set_offset(gpui::point(gpui::px(0.), gpui::px(-anchor.offset)));
        }
        // The keys work on the section's other pages too, which the board's focus isn't on.
        if self.rail() == Rail::Tasks && !self.tickets_shown() {
            self.root_focus.focus(window, cx);
        } else if self.tickets_shown() && scope != TicketScope::All {
            self.focus_board(window, cx);
        }
        cx.notify();
    }
}

/// Whether a key of the saved filters or views is one of a tickets view.
fn is_tickets_key(key: &str) -> bool {
    key == TicketScope::All.views_key()
        || key.starts_with(&TicketScope::All.edits_key(""))
        || key.starts_with(&ui_state::project_views(""))
}

/// The projects with something saved of their view.
fn saved_projects(state: &UiState) -> std::collections::BTreeSet<ProjectId> {
    let prefix = ui_state::project_views("");
    let views = state.quick_filters.keys().chain(state.filters.keys()).filter_map(|key| key.strip_prefix(&prefix));
    let views_scrolled = [ui_state::BOARD_VIEW, ui_state::TASK_LIST_VIEW].map(str::to_owned);
    let scrolls: Vec<String> = views_scrolled
        .into_iter()
        .chain(COLUMNS.map(column_view))
        .map(|view| ui_state::project_scroll(&view, ""))
        .collect();
    let scrolled = state.scroll.keys().filter_map(|key| scrolls.iter().find_map(|prefix| key.strip_prefix(prefix)));
    views.filter_map(|rest| rest.split('.').next()).chain(scrolled).filter_map(ProjectId::named).collect()
}

/// Notes whether Recently deleted is shown, and each tickets view's views (with their layouts) and
/// unsaved filters in `state`.
fn note_board(board: &Board, state: &mut UiState) {
    state.board = BoardState { list: false, deleted: board.showing == Showing::Deleted };
    state.filters.retain(|key, _| !is_tickets_key(key));
    state.quick_filters.retain(|key, _| !is_tickets_key(key));
    for view in board.views() {
        for (id, edits) in view.edits.iter().filter(|(_, edits)| !edits.is_empty()) {
            state.filters.insert(view.scope.edits_key(id), edits.clone());
        }
        // Untouched, it's not saved: a view opens as it first does until the operator picks
        // another tab or changes the views.
        if view.quick != view.scope.first_quick_filters() {
            state.quick_filters.insert(view.scope.views_key(), view.quick.clone());
        }
    }
}

/// Puts the board back as `state` noted it.
fn apply_board(board: &mut Board, state: &UiState) {
    board.showing = if state.board.deleted { Showing::Deleted } else { Showing::Tickets };
    // Views not opened in this run are made too, so the next save keeps them.
    for project in saved_projects(state) {
        board.view_in_mut(TicketScope::Project(project));
    }
    for view in board.views_mut() {
        let prefix = view.scope.edits_key("");
        view.edits = state
            .filters
            .iter()
            .filter_map(|(key, set)| Some((key.strip_prefix(&prefix)?.to_owned(), set.clone())))
            .collect();
        view.quick = state
            .quick_filters
            .get(&view.scope.views_key())
            .cloned()
            .unwrap_or_else(|| view.scope.first_quick_filters());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::board::Layout;

    #[test]
    fn the_board_comes_back_as_it_was() {
        use crate::ui::filter::quick::{self, QuickEdit};
        use crate::ui::task_filters::{KANBAN, default_views};
        let mut board = Board::new();
        board.showing = Showing::Deleted;
        let mut main = ui_state::FilterSet::default();
        main.set("created", Some("7d"));
        main.toggle("status", "cancelled");
        main.negate("status");
        let defaults = default_views();
        let all = board.view_mut();
        quick::pin(&mut all.quick, &defaults, "Fresh".into(), main.clone(), Layout::List);
        quick::edit(&mut all.quick, &defaults, KANBAN, &QuickEdit::SetLayout("backlog".into(), Layout::Board));
        all.edits.insert("pin-1".into(), main.clone());
        all.edits.insert("review".into(), ui_state::FilterSet::default());

        let store = UiStore::in_memory();
        store.update(|state| note_board(&board, state));
        let mut again = Board::new();
        apply_board(&mut again, &store.get());
        assert_eq!(again.showing, Showing::Deleted);
        // Views changed in no way leave nothing of their own.
        assert_eq!(again.view().edits, std::collections::BTreeMap::from([("pin-1".to_owned(), main)]));
        assert_eq!(again.view().quick, board.view().quick);
        assert_eq!(again.view().quick.active.as_deref(), Some("pin-1"));
        let saved = quick::merged(&again.view().quick, &defaults);
        assert_eq!(saved.iter().find(|view| view.id == "backlog").map(|view| view.layout), Some(Layout::Board));

        // Untouched views and no changes to filters leave nothing behind.
        store.update(|state| note_board(&Board::new(), state));
        let state = store.get();
        assert!(state.filters.is_empty() && state.quick_filters.is_empty());
    }

    #[test]
    fn the_board_opens_on_kanban_until_another_view_is_picked() {
        let store = UiStore::in_memory();
        let mut board = Board::new();
        apply_board(&mut board, &store.get());
        assert_eq!(board.view().quick.active.as_deref(), Some("kanban"));
        board.view_mut().quick.active = Some("all".into());
        store.update(|state| note_board(&board, state));
        let mut again = Board::new();
        apply_board(&mut again, &store.get());
        assert_eq!(again.view().quick.active.as_deref(), Some("all"));
    }

    #[test]
    fn each_projects_view_comes_back_with_its_own_filters_and_layout() {
        let [one, two, three] = [1, 2, 3].map(|id| TicketScope::Project(ProjectId(id)));
        let set = |field: &str, value: &str| {
            let mut set = ui_state::FilterSet::default();
            set.toggle(field, value);
            set
        };
        let mut board = Board::new();
        board.view_mut().edits.insert("kanban".into(), set("priority", "low"));
        board.view_in_mut(one).edits.insert("all".into(), set("priority", "urgent"));
        board.view_in_mut(one).set_layout(Layout::List);
        board.view_in_mut(two).edits.insert("all".into(), set("priority", "high"));
        // Opened and left as it was.
        board.view_in_mut(three);

        let store = UiStore::in_memory();
        store.update(|state| note_board(&board, state));
        let state = store.get();
        assert_eq!(
            state.filters.keys().collect::<Vec<_>>(),
            ["tasks.project.p1.view.all", "tasks.project.p2.view.all", "tasks.view.kanban"]
        );
        assert_eq!(state.quick_filters.keys().collect::<Vec<_>>(), ["tasks.project.p1"]);

        let mut again = Board::new();
        apply_board(&mut again, &state);
        assert_eq!(again.view().view_edits(), set("priority", "low"));
        for (scope, priority, layout) in [(one, "urgent", Layout::List), (two, "high", Layout::Board)] {
            let view = again.view_in(scope).unwrap();
            assert_eq!((view.view_edits(), view.layout()), (set("priority", priority), layout));
        }
        assert!(again.view_in(three).is_none());

        // Saved again without either having been opened.
        store.update(|state| note_board(&again, state));
        let kept = store.get();
        assert_eq!((kept.filters, kept.quick_filters), (state.filters, state.quick_filters));
    }
}
