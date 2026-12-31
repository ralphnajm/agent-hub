//! Where the user left the app, so it opens the same way: the conversation
//! open, the task and panels open, each list's filters and
//! quick filters, where views were scrolled to and where the window was.
//!
//! Kept in the hub by area. Frequent changes are coalesced before committing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::sections::{self, Snapshot};
use crate::settings::schema::Tab;
use crate::{Actor, Error, Hub, Reader};

const VERSION: u64 = 11;

/// Turns each version of the file into the next: the one at index `n` reads version `n`.
const MIGRATIONS: [fn(serde_json::Value) -> serde_json::Value; 11] = [
    |mut value| {
        value["version"] = 1.into();
        value
    },
    // Version 2 added the sidebar, with its defaults.
    |mut value| {
        value["version"] = 2.into();
        value
    },
    // Version 3 replaced the board's fixed filters with filter sets and quick filters.
    board_filters_to_sets,
    // Version 4 turned the title of a task being added to a column, kept with
    // its column, into the new task dialog's draft, with the column as its status.
    |mut value| {
        if let Some([column, title]) = value["board_drafts"]["new_task"].as_array().cloned().as_deref() {
            let draft = serde_json::json!({"title": title, "properties": {"status": column}});
            value["board_drafts"]["new_task"] = draft;
        }
        value["version"] = 4.into();
        value
    },
    // Version 5 added the file viewer's layout, chosen by its width until picked.
    |mut value| {
        value["version"] = 5.into();
        value
    },
    // Version 6 remembers each pane width separately for each window size.
    |mut value| {
        if let Some(width) = value
            .get_mut("sidebar")
            .and_then(serde_json::Value::as_object_mut)
            .and_then(|sidebar| sidebar.remove("width"))
            .filter(serde_json::Value::is_number)
        {
            value["pane_widths"] = serde_json::json!({
                "compact": { "section_sidebar": width },
                "regular": { "section_sidebar": width },
                "wide": { "section_sidebar": width },
            });
        }
        value["version"] = 6.into();
        value
    },
    // Version 7 uses the section sidebar for Settings and lists only views in Tasks.
    |mut value| {
        if let Some(classes) = value.get_mut("pane_widths").and_then(serde_json::Value::as_object_mut) {
            for panes in classes.values_mut().filter_map(serde_json::Value::as_object_mut) {
                panes.remove("settings_tabs");
                panes.remove("bot_panel");
            }
        }
        if let Some(hidden) = value.get_mut("hidden_panes").and_then(serde_json::Value::as_array_mut) {
            hidden.retain(|pane| !matches!(pane.as_str(), Some("settings_tabs" | "bot_panel")));
        }
        if let Some(groups) = value.pointer_mut("/sidebar/collapsed").and_then(serde_json::Value::as_array_mut) {
            groups.retain(|group| group.get("task_status").is_none() && group.get("quick_filters").is_none());
        }
        if let Some(filters) = value.get_mut("filters").and_then(serde_json::Value::as_object_mut) {
            filters.remove(LEGACY_TASKS_SIDEBAR);
        }
        if let Some(old_tab) = value.as_object_mut().and_then(|state| state.remove("bot_tab")) {
            value["bot_settings_open"] = (old_tab.as_str() == Some("settings")).into();
        }
        value["version"] = 7.into();
        value
    },
    |mut value| {
        value["version"] = 8.into();
        value
    },
    // Version 9 has one Conversations section for chats and bots.
    |mut value| {
        if let Some(fields) = value.as_object_mut() {
            one_conversations_section(fields);
        }
        value["version"] = 9.into();
        value
    },
    // Version 10 has no bots' task threads in the sidebar.
    |mut value| {
        if let Some(sidebar) = value.get_mut("sidebar") {
            drop_bot_threads(sidebar);
        }
        value["version"] = 10.into();
        value
    },
    // Version 11 has paths of the pages opened over others.
    |mut value| {
        if let Some(fields) = value.as_object_mut() {
            open_as_paths(fields);
        }
        value["version"] = 11.into();
        value
    },
];

/// Turns the ticket open over the tickets, and the file open in the chat open last, into the paths
/// of their sections, and drops what only things read beside a chat needed: their width, and the
/// files left open in other chats. Whether there was anything of it.
pub fn open_as_paths(fields: &mut serde_json::Map<String, serde_json::Value>) -> bool {
    use serde_json::{Value, json};
    let ticket = fields.remove("task");
    let mut changed = ticket.is_some();
    let mut trails = serde_json::Map::new();
    if let Some(id) = ticket.as_ref().and_then(Value::as_u64) {
        let state = |path: &str| {
            let (row, rest) = path.split_once('/').unwrap_or((path, ""));
            fields.get(row).and_then(|row| row.pointer(&format!("/{rest}")))
        };
        let project = state("sidebar/project").filter(|_| state("sidebar/tickets_page") == Some(&json!("project")));
        let page = match project.and_then(Value::as_str) {
            Some(key) => json!({"type": "project", "key": key}),
            None if state("board/deleted") == Some(&json!(true)) => json!({"type": "deleted_tickets"}),
            None => json!({"type": "tickets"}),
        };
        trails.insert("tasks".into(), json!([page, [{"type": "ticket", "id": id}]]));
    }
    // Under a bot, the chat isn't what's shown.
    let bot = fields.get("bot").is_some_and(|bot| !bot.is_null());
    let chat = fields.get("chat").and_then(|chat| Some((chat.get(0)?.as_str()?, chat.get(1)?.as_str()?)));
    let chat = chat.map(|(repo, id)| (repo.to_owned(), id.to_owned()));
    let name = if fields.contains_key("repos") { "repos" } else { "projects" };
    for (repo, state) in fields.get_mut(name).and_then(Value::as_object_mut).into_iter().flatten() {
        let Some(path) = state.pointer_mut("/files").and_then(Value::as_object_mut).and_then(|f| f.remove("path"))
        else {
            continue;
        };
        changed = true;
        let open = chat.as_ref().filter(|(of, _)| of == repo && !bot);
        if let (Some((_, id)), Some(path)) = (open, path.as_str()) {
            let step = json!({"type": "file", "chat": {"repo": repo, "id": id}, "path": path});
            trails.insert("conversations".into(), json!([{"type": "chat", "repo": repo, "id": id}, [step]]));
        }
    }
    let widths = fields.get_mut("pane_widths").and_then(Value::as_object_mut);
    for panes in widths.into_iter().flat_map(|widths| widths.values_mut()).filter_map(Value::as_object_mut) {
        changed |= panes.remove("review_side").is_some();
    }
    if let Some(hidden) = fields.get_mut("hidden_panes").and_then(Value::as_array_mut) {
        let before = hidden.len();
        hidden.retain(|pane| pane.as_str() != Some("review_side"));
        changed |= hidden.len() != before;
    }
    if !trails.is_empty() {
        fields.insert("trails".into(), Value::Object(trails));
    }
    changed
}

/// Drops what a saved `sidebar` says of bots' task threads, which it listed under each bot: the
/// bots unfolded, and the thread open. Whether it said anything.
pub fn drop_bot_threads(sidebar: &mut serde_json::Value) -> bool {
    let Some(fields) = sidebar.as_object_mut() else { return false };
    let mut changed = fields.remove("bot_worker").is_some();
    if let Some(expanded) = fields.get_mut("expanded").and_then(serde_json::Value::as_array_mut) {
        let before = expanded.len();
        expanded.retain(|group| group.get("bot").is_none());
        changed |= expanded.len() != before;
    }
    changed
}

/// Turns the Threads and Bots sections into Conversations, which has no
/// search (see [`no_conversations_search`]): the bot shown unless Threads was, and no collapsed groups (repos,
/// checkouts and bots' task threads aren't listed). A sidebar with `collapsed` is one from before.
fn one_conversations_section(fields: &mut serde_json::Map<String, serde_json::Value>) {
    use serde_json::Value;
    let Some(sidebar) = fields.get_mut("sidebar").and_then(Value::as_object_mut) else { return };
    if sidebar.remove("collapsed").is_none() {
        return;
    }
    let section = sidebar.get("section").and_then(Value::as_str).unwrap_or("threads").to_owned();
    if matches!(section.as_str(), "threads" | "bots") {
        sidebar.insert("section".into(), "conversations".into());
    }
    if let Some(searches) = sidebar.get_mut("searches").and_then(Value::as_object_mut) {
        searches.remove("threads");
        searches.remove("bots");
    }
    // The chat shows where Threads was the section; otherwise the bot of the Bots side, if any.
    let chat_shown = section == "threads";
    if let Some(scroll) = fields.get_mut("scroll").and_then(Value::as_object_mut) {
        scroll.remove("sidebar:threads");
        scroll.remove("sidebar:bots");
    }
    if chat_shown {
        fields.insert("bot".into(), Value::Null);
        fields.insert("bot_settings_open".into(), false.into());
    }
}

/// Drops the Conversations search, which the sidebar no longer has: only
/// Tasks keeps one. Leaves a sidebar without it as it is.
fn no_conversations_search(fields: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(searches) = fields
        .get_mut("sidebar")
        .and_then(|sidebar| sidebar.pointer_mut("/searches"))
        .and_then(serde_json::Value::as_object_mut)
    {
        searches.remove("conversations");
    }
}

/// The board's view, assignee, creator and priority of version 2, as the
/// task lists' filters and the Waiting on me quick filter.
fn board_filters_to_sets(mut value: serde_json::Value) -> serde_json::Value {
    let board = value.get("board").cloned().unwrap_or_default();
    let text = |key: &str| board.get(key).and_then(serde_json::Value::as_str).map(str::to_owned);
    let mut set = FilterSet::default();
    if let Some(repo) = board.get("scope").and_then(|scope| scope.get("project")).and_then(|path| path.as_str()) {
        set.toggle("repo", repo);
    }
    let assignee = match text("who").as_deref() {
        Some("me") => Some("me"),
        Some("agents") => Some("agents"),
        Some("bots") => Some("bots"),
        Some("nobody") => Some("none"),
        _ => None,
    };
    if let Some(assignee) = assignee {
        set.toggle("assignee", assignee);
    }
    if let Some(creator) = text("creator").filter(|creator| ["me", "agents", "bots"].contains(&creator.as_str())) {
        set.toggle("creator", &creator);
    }
    if let Some(priority) = text("priority") {
        set.toggle("priority", &priority);
    }
    if !set.is_empty() {
        let set = serde_json::to_value(&set).unwrap_or_default();
        value["filters"] = serde_json::json!({ LEGACY_TASKS_SIDEBAR: set, TASKS_BOARD: set });
    }
    if board.get("scope").and_then(serde_json::Value::as_str) == Some("waiting") {
        value["quick_filters"] = serde_json::json!({ TASKS: { "active": "waiting" } });
    }
    value["version"] = 3.into();
    value
}
/// How long changes settle before they're written.
pub const DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    pub version: u64,
    /// Each repo's state, by its folder.
    #[serde(alias = "projects")]
    pub repos: BTreeMap<PathBuf, RepoState>,
    /// The operator's chat open in Conversations, by its repo and id;
    /// none for a new one not sent yet.
    pub chat: Option<(PathBuf, String)>,
    /// Where the operator last picked for a chat to work, which a new chat
    /// starts with; none before the first pick.
    pub last_pick: Option<RepoPick>,
    /// The pages open over each section's own, and the page they were opened from.
    pub trails: BTreeMap<SidebarSection, Trail>,
    /// The bot shown in Conversations, in the chat's place.
    pub bot: Option<String>,
    /// Whether that bot's settings are open in the main area.
    pub bot_settings_open: bool,
    pub board: BoardState,
    /// Where the window was, on screens that let apps place windows.
    pub window: Option<Position>,
    /// Where views were scrolled to, by view: see [`chat_view`], [`file_view`] and [`BOARD_VIEW`].
    pub scroll: BTreeMap<String, Anchor>,
    /// The turns whose work the user opened, by thread: the place in its
    /// conversation of each one's first item.
    pub worked_open: BTreeMap<String, BTreeSet<usize>>,
    /// The batches of updates the user opened in bots' chats, by thread: each
    /// one's place in its conversation.
    pub updates_open: BTreeMap<String, BTreeSet<usize>>,
    /// The navigation rail's sidebar.
    pub sidebar: SidebarState,
    /// The category shown in Settings.
    pub settings_tab: Tab,
    pub pane_widths: BTreeMap<WindowSizeClass, BTreeMap<Pane, f32>>,
    pub hidden_panes: BTreeSet<Pane>,
    /// What was being written on the board and not sent yet.
    pub board_drafts: BoardDrafts,
    /// Each list's filters, by view: see [`TASKS_BOARD`] and [`task_view_filters`].
    pub filters: BTreeMap<String, FilterSet>,
    /// Each section's quick filters, by section: see [`TASKS`].
    pub quick_filters: BTreeMap<String, QuickFilters>,
    /// How reviews lay out a diff, as the user last picked.
    pub review_layout: ReviewLayout,
    /// How tall the terminals' panel is, once the user resized it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_height: Option<f32>,
    /// Whether to say once that Hub has full access, to someone whose agents
    /// asked first until their work moved to it.
    pub full_access_notice: bool,
}

/// How a review lays out the two versions of a diff.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewLayout {
    /// One above the other.
    Unified,
    /// Side by side, also for a layout this version doesn't know.
    #[default]
    #[serde(other)]
    Split,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            version: VERSION,
            repos: BTreeMap::new(),
            chat: None,
            last_pick: None,
            trails: BTreeMap::new(),
            bot: None,
            bot_settings_open: false,
            board: BoardState::default(),
            window: None,
            scroll: BTreeMap::new(),
            worked_open: BTreeMap::new(),
            updates_open: BTreeMap::new(),
            sidebar: SidebarState::default(),
            settings_tab: Tab::default(),
            pane_widths: BTreeMap::new(),
            hidden_panes: BTreeSet::new(),
            board_drafts: BoardDrafts::default(),
            filters: BTreeMap::new(),
            quick_filters: BTreeMap::new(),
            review_layout: ReviewLayout::default(),
            terminal_height: None,
            full_access_notice: false,
        }
    }
}

/// Where a chat of the operator's works, as picked in its message box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoPick {
    /// In a folder of its own, outside any repository.
    NoRepo,
    /// In the repo at `path`: its checkout, or a new worktree of it.
    Repo {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        worktree: bool,
    },
}

/// The old task list in the sidebar, used by migrations.
const LEGACY_TASKS_SIDEBAR: &str = "tasks.sidebar";
/// The Tasks board, or list, in the main area.
pub const TASKS_BOARD: &str = "tasks.board";
/// The Tasks section, for its views.
pub const TASKS: &str = "tasks";

/// Where the filters a view's user changed and didn't save are kept, in [`UiState::filters`].
pub fn task_view_filters(view: &str) -> String {
    format!("tasks.view.{view}")
}

/// Where the views of the tickets view of one project (such as `p3`) are kept, in
/// [`UiState::quick_filters`].
pub fn project_views(project: &str) -> String {
    format!("tasks.project.{project}")
}

/// [`task_view_filters`] for a project's tickets view.
pub fn project_view_filters(project: &str, view: &str) -> String {
    format!("{}.view.{view}", project_views(project))
}

/// The scroll key of a project's [`BOARD_VIEW`] or [`TASK_LIST_VIEW`].
pub fn project_scroll(view: &str, project: &str) -> String {
    format!("{view}:{project}")
}

/// A list's filters: an item is listed when it matches every clause.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterSet {
    pub clauses: Vec<Clause>,
}

/// One filter: a field and the values it matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Clause {
    /// The field, as the list names it, such as `status`.
    pub field: String,
    /// Any of these matches; dates and text have one.
    pub values: Vec<String>,
    /// Matches what has none of the values instead.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub negate: bool,
}

impl FilterSet {
    pub fn is_empty(&self) -> bool {
        self.clauses.is_empty()
    }

    pub fn clause(&self, field: &str) -> Option<&Clause> {
        self.clauses.iter().find(|clause| clause.field == field)
    }

    /// Whether `field` is filtered on `value`.
    pub fn has(&self, field: &str, value: &str) -> bool {
        self.clause(field).is_some_and(|clause| clause.values.iter().any(|known| known == value))
    }

    /// Adds `value` to `field`'s values, or takes it out; a field left with none is dropped.
    pub fn toggle(&mut self, field: &str, value: &str) {
        match self.clauses.iter_mut().position(|clause| clause.field == field) {
            Some(index) => {
                let values = &mut self.clauses[index].values;
                match values.iter().position(|known| known == value) {
                    Some(at) => {
                        values.remove(at);
                    }
                    None => values.push(value.to_owned()),
                }
                if values.is_empty() {
                    self.clauses.remove(index);
                }
            }
            None => {
                self.clauses.push(Clause { field: field.to_owned(), values: vec![value.to_owned()], negate: false });
            }
        }
    }

    /// Sets `field` to the one `value`, as for dates and text; none, or an empty one, drops it.
    pub fn set(&mut self, field: &str, value: Option<&str>) {
        let value = value.filter(|value| !value.trim().is_empty());
        match (self.clauses.iter_mut().find(|clause| clause.field == field), value) {
            (Some(clause), Some(value)) => clause.values = vec![value.to_owned()],
            (None, Some(value)) => {
                self.clauses.push(Clause { field: field.to_owned(), values: vec![value.to_owned()], negate: false });
            }
            (_, None) => self.remove(field),
        }
    }

    pub fn remove(&mut self, field: &str) {
        self.clauses.retain(|clause| clause.field != field);
    }

    /// Turns `field`'s "is" into "is not", or back.
    pub fn negate(&mut self, field: &str) {
        if let Some(clause) = self.clauses.iter_mut().find(|clause| clause.field == field) {
            clause.negate = !clause.negate;
        }
    }

    /// The clauses of both: what matches both sets.
    #[must_use]
    pub fn and(&self, other: &Self) -> Self {
        Self { clauses: self.clauses.iter().chain(&other.clauses).cloned().collect() }
    }
}

/// The Tasks section's views: the app's own and the ones saved, one shown at a time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuickFilters {
    /// In the order shown: the app's views, then the ones saved. Only the layout of the app's
    /// views is read.
    pub items: Vec<QuickFilter>,
    /// The one shown, by id.
    pub active: Option<String>,
}

/// How a view lays tickets out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewLayout {
    #[default]
    Board,
    List,
}

/// What a view's board columns and list groups stand for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewGrouping {
    Project,
    Assignee,
    Priority,
    /// Only a project's view has it.
    Milestone,
    /// Also for a grouping this version doesn't know.
    #[default]
    #[serde(other)]
    Status,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuickFilter {
    /// The app's name for its own views (such as `kanban`); `pin-` and a number for saved ones.
    pub id: String,
    pub name: String,
    pub filters: FilterSet,
    pub layout: ViewLayout,
    pub group: ViewGrouping,
}

/// A new task being written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewTaskDraft {
    /// Whether the dialog is open.
    pub open: bool,
    /// Whether it fills the main area rather than floating over it.
    pub expanded: bool,
    /// Whether it stays open for another task after one is made.
    pub create_more: bool,
    pub title: String,
    pub description: String,
    /// Its status, priority, assignee, repo, project and blockers, as the app names them.
    pub properties: serde_json::Value,
}

/// A section of the navigation rail, shown in the sidebar beside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarSection {
    /// What's new for the operator, each entry opening onto what it's about.
    Inbox,
    /// The operator's chats and the bots.
    #[default]
    Conversations,
    /// Tickets and the projects they're grouped in: see [`TicketsPage`]. Saved as `tasks`.
    Tasks,
    /// Every code review, those waiting on the operator first.
    Reviews,
    /// The repos added, each opening onto its files.
    Repos,
    /// The app-wide library of documents, in folders.
    Documents,
    Settings,
}

impl SidebarSection {
    pub fn scroll_key(self) -> &'static str {
        match self {
            Self::Inbox => "sidebar:inbox",
            Self::Conversations => "sidebar:conversations",
            Self::Tasks => "sidebar:tasks",
            Self::Reviews => "sidebar:reviews",
            Self::Repos => "sidebar:repos",
            Self::Documents => "sidebar:documents",
            Self::Settings => "sidebar:settings",
        }
    }
}

/// A group in the sidebar that opens and closes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarGroup {
    /// A repo's files, under its row in Repos.
    Repo(PathBuf),
    /// A folder of a repo's files in Repos: the repo, and the folder's path in it.
    RepoFolder(PathBuf, String),
    /// A folder of the document library: its id.
    DocFolder(u64),
    /// The archived documents, at the foot of Documents.
    DocsArchived,
}

/// What the Tickets section shows in the main area.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketsPage {
    /// The tickets view of all tickets.
    #[default]
    All,
    /// The list of every project.
    Projects,
    /// The page of [`SidebarState::project`].
    Project,
}

/// A tab of a project's page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectTab {
    /// Its board or list.
    #[default]
    Tickets,
    /// Its name, description and latest update.
    Overview,
    /// Every update, and the box to write one.
    Updates,
}

/// A tab of the list of every project.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectsTab {
    /// In progress and paused.
    Active,
    /// Not started yet.
    Planned,
    /// Every project that isn't archived.
    #[default]
    All,
    Archived,
}

/// What Repos shows in the main area: a repo's commit graph, or one of its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoPage {
    pub repo: PathBuf,
    /// The file open, relative to the repo; none for its graph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// Where a file that isn't committed stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkArea {
    Conflicted,
    Staged,
    /// Changed since it was staged or committed, or new.
    Unstaged,
}

/// Whose history shows beside a file or a diff in Repos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryOf {
    /// The file, by the path it starts from; it can have had others before.
    pub path: String,
    /// The commit it was opened from, where it starts if what's checked out hasn't that commit or
    /// the file; none for a file as it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// A tab of Repos' main area.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RepoTab {
    /// A file of the repo, relative to it.
    File { path: String },
    /// What one commit changed in a file: its diff against the commit's first parent.
    Commit {
        commit: String,
        /// The path the file had in it.
        path: String,
        /// The history the commit was picked in; none when the file was opened from the commit itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history: Option<HistoryOf>,
    },
    /// What isn't committed of a file, in one of its areas.
    Working { area: WorkArea, path: String },
    /// The repo's settings.
    Settings,
}

impl RepoTab {
    /// The file's path, relative to the repo; none for the settings.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::File { path } | Self::Commit { path, .. } | Self::Working { path, .. } => Some(path),
            Self::Settings => None,
        }
    }

    /// The history that shows beside it; none for the settings.
    pub fn history(&self) -> Option<HistoryOf> {
        match self {
            Self::File { path } | Self::Working { path, .. } => Some(HistoryOf { path: path.clone(), from: None }),
            Self::Commit { history: Some(history), .. } => Some(history.clone()),
            Self::Commit { commit, path, history: None } => {
                Some(HistoryOf { path: path.clone(), from: Some(commit.clone()) })
            }
            Self::Settings => None,
        }
    }
}

/// The tabs open in a repo in Repos, left to right, and the one showing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoTabs {
    pub tabs: Vec<RepoTab>,
    /// The tab showing; none with the repo's graph showing.
    pub active: Option<usize>,
}

/// What a repo's commits were searched for in Repos.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoSearch {
    pub text: String,
    /// Whether that's in the paths of the files they changed.
    pub by_path: bool,
}

/// How a repo was left in Repos.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoView {
    /// The commit picked in its graph.
    pub commit: Option<String>,
    /// Whether its uncommitted changes were picked there instead.
    pub uncommitted: bool,
    /// The commit at the top of its graph, when scrolled.
    pub top: Option<String>,
    /// What was searched for over its graph.
    pub search: Option<RepoSearch>,
}

/// The window-width ranges that have independent pane preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowSizeClass {
    Compact,
    Regular,
    Wide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pane {
    SectionSidebar,
    ChatPanel,
    TaskProperties,
    /// A review's properties, beside its Overview.
    ReviewProperties,
    /// A project's properties and milestones, beside its tabs.
    ProjectProperties,
    DiffColumns,
    /// A bot's Upcoming, beside its thread.
    BotUpcoming,
    /// The commit picked beside a repo's graph, or a file's history beside the file or diff open.
    RepoHistory,
}

/// The sidebar's state: the section it shows, how it's laid out, what's open in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarState {
    pub section: SidebarSection,
    /// Whether the section sidebar shows beside the rail.
    pub visible: bool,
    /// Each section's search, from when its list had one. Nothing reads it any more: Ctrl+P finds things.
    pub searches: BTreeMap<SidebarSection, String>,
    /// The groups opened; they start closed.
    pub expanded: BTreeSet<SidebarGroup>,
    pub history_open: bool,
    pub history_query: String,
    /// What Repos shows in the main area, once a repo or file was opened.
    pub repo_page: Option<RepoPage>,
    /// The tabs open in each repo in Repos. A repo with none but a file in
    /// `repo_page` (saved before tabs) opens that file as its one tab.
    pub repo_tabs: BTreeMap<PathBuf, RepoTabs>,
    /// How each repo's graph was left in Repos.
    pub repo_views: BTreeMap<PathBuf, RepoView>,
    /// The document open in Documents, by its key (such as `DOC-3`).
    pub document: Option<String>,
    /// What Tickets shows.
    pub tickets_page: TicketsPage,
    /// The project open in Tickets, by its key (such as `p3`).
    pub project: Option<String>,
    /// The tab each project's page was left on, by its key; none for its tickets.
    pub project_tabs: BTreeMap<String, ProjectTab>,
    /// The tab shown in the list of every project.
    pub projects_tab: ProjectsTab,
    /// The entry open in Inbox, by what it's about (such as `ticket:t42`). Each start shows it.
    pub inbox: Option<String>,
    /// The review open in Reviews, by its number.
    pub review: Option<u64>,
    /// Whether Reviews shows its history page, the done reviews, in place of a review.
    pub review_history_open: bool,
    pub review_history_query: String,
}

impl Default for SidebarState {
    fn default() -> Self {
        Self {
            section: SidebarSection::default(),
            visible: true,
            searches: BTreeMap::new(),
            expanded: BTreeSet::new(),
            history_open: false,
            history_query: String::new(),
            repo_page: None,
            repo_tabs: BTreeMap::new(),
            repo_views: BTreeMap::new(),
            document: None,
            tickets_page: TicketsPage::default(),
            project: None,
            project_tabs: BTreeMap::new(),
            projects_tab: ProjectsTab::default(),
            inbox: None,
            review: None,
            review_history_open: false,
            review_history_query: String::new(),
        }
    }
}

/// A chat, by its repo and id.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChatRef {
    pub repo: PathBuf,
    pub id: String,
}

/// A section's own page, which others open over.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SectionPage {
    /// A page with nothing picked in it, such as a list, or one nothing is found by.
    #[default]
    Plain,
    Chat(ChatRef),
    Bot {
        id: String,
    },
    /// The view of all tickets shown.
    Tickets,
    DeletedTickets,
    Project {
        key: String,
    },
    /// The one picked in Pull requests.
    PullRequest {
        id: u64,
    },
    Repo {
        repo: PathBuf,
    },
    /// The one picked in Documents.
    Document {
        key: String,
    },
}

/// A page opened over a section's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PageStep {
    Ticket {
        id: u64,
    },
    PullRequest {
        id: u64,
    },
    /// What a bot wrote to the user's inbox.
    Post {
        id: u64,
    },
    Document {
        key: String,
    },
    /// The thread of a bot's agent, to read; from the inbox, a chat of the operator's or a bot's own.
    Thread(ChatRef),
    /// The output of a process of `chat`.
    Process {
        chat: ChatRef,
        id: String,
    },
    /// A file `chat` works on, relative to its folder.
    File {
        chat: ChatRef,
        path: String,
    },
}

/// A section's path: its own page, and the pages opened over it, each from the one before. Kept as
/// a list, which two windows' changes replace whole instead of mixing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "(SectionPage, Vec<PageStep>)", into = "(SectionPage, Vec<PageStep>)")]
pub struct Trail {
    pub page: SectionPage,
    pub steps: Vec<PageStep>,
}

impl From<(SectionPage, Vec<PageStep>)> for Trail {
    fn from((page, steps): (SectionPage, Vec<PageStep>)) -> Self {
        Self { page, steps }
    }
}

impl From<Trail> for (SectionPage, Vec<PageStep>) {
    fn from(trail: Trail) -> Self {
        (trail.page, trail.steps)
    }
}

/// A repo's state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoState {
    /// The thread open in it, from before the open chat was kept for all
    /// repos ([`UiState::chat`]): read on the first start since, then dropped.
    pub thread: Option<String>,
    /// Whether its settings are open in place of the thread.
    pub settings_open: bool,
    /// The file viewer, while open.
    pub files: Option<FileViewer>,
}

/// The file viewer's state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileViewer {
    /// The viewer's tab, as it names them (such as `changes`).
    pub tab: String,
    /// How the file open is shown, as the viewer names its modes (such as `diff`).
    pub mode: String,
    /// The row at the top of that file, when scrolled.
    pub top: usize,
    /// How a diff lays out its two versions, if the user picked: `unified`
    /// or `split` (side by side); empty for the default, by the view's width.
    pub layout: String,
    /// Whether the panel is hidden beside the file open.
    pub panel_hidden: bool,
}

/// The Tasks board's choices; its filters are under [`TASKS_BOARD`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardState {
    /// Shown as a list rather than a board: how it was before each view had its own layout,
    /// still read by the migration that moves it there.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub list: bool,
    /// Showing the Recently deleted view.
    pub deleted: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub x: i32,
    pub y: i32,
}

/// Where a list was scrolled to: the item at its top, and how far into it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    pub item: usize,
    pub offset: f32,
}

/// What was being written on the Tasks side and not sent yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardDrafts {
    /// The new task dialog, while it has something in it or is open.
    pub new_task: Option<NewTaskDraft>,
    /// The comment being written on each task, by task number.
    pub comments: BTreeMap<u64, String>,
    /// The tasks whose comment being written stays in Agent Hub, rather than going to the ticket's host.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub private_comments: BTreeSet<u64>,
    /// The reply being written under what a bot wrote, by its post's number.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub post_replies: BTreeMap<u64, String>,
    /// The replies being written to comments on tasks, by task number and the comment's in its history.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub replies: BTreeMap<u64, BTreeMap<u64, ReplyDraft>>,
}

/// A reply being written to a comment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplyDraft {
    pub text: String,
    /// It stays in Agent Hub, rather than going to the ticket's host.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
}

/// The list view's scroll key.
pub const TASK_LIST_VIEW: &str = "task-list";

/// The board's scroll key.
pub const BOARD_VIEW: &str = "board";

/// The scroll key of a thread's chat.
pub fn chat_view(thread: &str) -> String {
    format!("chat:{thread}")
}

/// The scroll key of a file in a repo's file viewer.
pub fn file_view(repo: &Path, path: &str) -> String {
    format!("file:{}:{path}", repo.display())
}

impl Snapshot for UiState {
    const KIND: &str = "ui_state";

    fn upgrade(fields: &mut serde_json::Map<String, serde_json::Value>) {
        one_conversations_section(fields);
        no_conversations_search(fields);
    }
}

pub const KIND: &str = UiState::KIND;

pub fn read(reader: &Reader<'_>) -> Result<UiState, Error> {
    sections::read(reader)
}

/// Drops unsent comments for tasks being purged, and their pages from the paths.
pub fn forget_tasks(tx: &mut crate::Tx<'_>, tasks: &BTreeSet<u64>) -> Result<(), crate::Refused> {
    let mut state = read(&tx.read()).map_err(sections::refuse)?;
    let drafts = &mut state.board_drafts;
    let count = |drafts: &BoardDrafts| drafts.comments.len() + drafts.private_comments.len() + drafts.replies.len();
    let before = count(drafts);
    drafts.comments.retain(|task, _| !tasks.contains(task));
    drafts.private_comments.retain(|task| !tasks.contains(task));
    drafts.replies.retain(|task, _| !tasks.contains(task));
    if count(drafts) != before {
        let value = serde_json::to_value(drafts).map_err(|err| crate::Refused::Invalid(err.to_string()))?;
        sections::put::<UiState>(tx, "board_drafts".into(), value);
    }
    let gone = |step: &PageStep| matches!(step, PageStep::Ticket { id } if tasks.contains(id));
    if state.trails.values().any(|trail| trail.steps.iter().any(gone)) {
        state.trails.values_mut().for_each(|trail| trail.steps.retain(|step| !gone(step)));
        let value = serde_json::to_value(&state.trails).map_err(|err| crate::Refused::Invalid(err.to_string()))?;
        sections::put::<UiState>(tx, "trails".into(), value);
    }
    Ok(())
}

pub fn import(hub: &Hub, file: &Path, data_dir: &Path) -> std::io::Result<()> {
    crate::legacy::import::<UiState>(hub, "ui_state.import", file, data_dir, |mut value| {
        let version = crate::legacy::version(&value, VERSION)?;
        for migrate in MIGRATIONS.iter().skip(usize::try_from(version).unwrap_or(usize::MAX)) {
            value = migrate(value);
        }
        let mut state: UiState = serde_json::from_value(value)?;
        // These files predate Linear-style projects, even when a filter only says "none".
        let pinned = state.quick_filters.values_mut().flat_map(|group| &mut group.items);
        for filters in state.filters.values_mut().chain(pinned.map(|item| &mut item.filters)) {
            for clause in &mut filters.clauses {
                if clause.field == "project" {
                    clause.field = "repo".into();
                }
            }
        }
        Ok(state)
    })
}

/// The app's view of the committed state, overlaid with any changes still settling.
struct State {
    saved: UiState,
    current: UiState,
}

struct Pending {
    hub: Arc<Hub>,
    state: Mutex<State>,
}

impl Pending {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn commit(&self, state: &mut State) -> Result<(), Error> {
        if state.saved == state.current {
            return Ok(());
        }
        let mut saved = None;
        sections::edit(&self.hub, &Actor::App, "ui_state.update", |current: &mut UiState| {
            sections::merge(current, &state.saved, &state.current)?;
            saved = Some(current.clone());
            Ok(())
        })?;
        if let Some(saved) = saved {
            state.current.clone_from(&saved);
            state.saved = saved;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), Error> {
        self.commit(&mut self.lock())
    }
}

/// UI places, with a fast local view for rendering and coalesced writes while scrolling.
pub struct UiStore {
    pending: Arc<Pending>,
    changed: SyncSender<()>,
}

impl UiStore {
    pub fn new(hub: Arc<Hub>, debounce: Duration) -> Self {
        let saved = hub.read(read).unwrap_or_else(|err| {
            tracing::error!("Could not restore where the app was left: {err}");
            UiState::default()
        });
        let (changed, settled) = mpsc::sync_channel(1);
        let pending = Arc::new(Pending { hub, state: Mutex::new(State { current: saved.clone(), saved }) });
        let writer = pending.clone();
        let spawned = std::thread::Builder::new().name("ui-state".into()).spawn(move || {
            let flush = || {
                if let Err(err) = writer.flush() {
                    tracing::error!("Could not save where the app was left: {err}");
                }
            };
            while settled.recv().is_ok() {
                loop {
                    match settled.recv_timeout(debounce) {
                        Ok(()) => {}
                        Err(RecvTimeoutError::Timeout) => {
                            flush();
                            break;
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            flush();
                            return;
                        }
                    }
                }
            }
        });
        if let Err(err) = spawned {
            tracing::error!("Could not start saving where the app was left: {err}");
        }
        Self { pending, changed }
    }

    /// An isolated hub for tests.
    pub fn in_memory() -> Self {
        Self::new(Arc::new(Hub::in_memory().expect("an in-memory hub opens")), DEBOUNCE)
    }

    /// Follows a hub change while retaining the local changes still settling.
    pub fn refresh(&self) {
        let mut state = self.pending.lock();
        let refreshed = self.pending.hub.read(read).and_then(|saved| {
            let mut current = saved.clone();
            sections::merge(&mut current, &state.saved, &state.current).map_err(Error::Refused)?;
            *state = State { saved, current };
            Ok(())
        });
        if let Err(err) = refreshed {
            tracing::error!("Could not refresh where the app was left: {err}");
        }
    }

    pub fn get(&self) -> UiState {
        self.read(Clone::clone)
    }

    pub fn read<R>(&self, read: impl FnOnce(&UiState) -> R) -> R {
        read(&self.pending.lock().current)
    }

    /// Changes the state and commits it at once.
    pub fn update(&self, change: impl FnOnce(&mut UiState)) {
        let mut state = self.pending.lock();
        let before = state.current.clone();
        change(&mut state.current);
        if state.current != before
            && let Err(err) = self.pending.commit(&mut state)
        {
            tracing::error!("Could not save where the app was left: {err}");
            let _ = self.changed.try_send(());
        }
    }

    /// Changes the state immediately for this window. One action saves the final values.
    pub fn update_debounced(&self, change: impl FnOnce(&mut UiState)) {
        let mut state = self.pending.lock();
        let before = state.current.clone();
        change(&mut state.current);
        if state.current != before {
            let _ = self.changed.try_send(());
        }
    }

    /// Changes `repo`'s state.
    pub fn repo(&self, repo: &Path, change: impl FnOnce(&mut RepoState)) {
        self.update(|state| {
            let entry = state.repos.entry(repo.to_path_buf()).or_default();
            change(entry);
            if *entry == RepoState::default() {
                state.repos.remove(repo);
            }
        });
    }

    /// Notes where the view `key` is scrolled to, forgetting the top.
    pub fn scrolled(&self, key: String, anchor: Anchor) {
        let mut state = self.pending.lock();
        if state.current.scroll.get(&key).copied().unwrap_or_default() != anchor {
            if anchor == Anchor::default() {
                state.current.scroll.remove(&key);
            } else {
                state.current.scroll.insert(key, anchor);
            }
            let _ = self.changed.try_send(());
        }
    }

    pub fn anchor(&self, key: &str) -> Option<Anchor> {
        self.read(|state| state.scroll.get(key).copied())
    }

    /// Writes waiting changes now, such as when the app quits.
    pub fn flush(&self) -> std::io::Result<()> {
        self.pending.flush().map_err(std::io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(path: &Path) -> UiStore {
        let dir = path.parent().unwrap();
        let hub = Arc::new(Hub::open(&dir.join("hub.db")).unwrap());
        import(&hub, path, dir).unwrap();
        UiStore::new(hub, Duration::from_millis(10))
    }

    /// Ticket `id` open over all tickets.
    fn trail(id: u64) -> Trail {
        Trail { page: SectionPage::Tickets, steps: vec![PageStep::Ticket { id }] }
    }

    #[test]
    fn version_11_opens_what_was_open_as_paths() {
        let open_at = |old: serde_json::Value| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ui-state.json");
            std::fs::write(&path, old.to_string()).unwrap();
            open(&path).get()
        };
        let old = serde_json::json!({
            "version": 10, "task": 7, "chat": ["/work/app", "t1"],
            "sidebar": {"tickets_page": "project", "project": "p3"},
            "repos": {"/work/app": {"files": {"tab": "files", "path": "a.rs"}}, "/work/b": {"files": {"path": "b.rs"}}},
            "pane_widths": {"wide": {"review_side": 500.0, "chat_panel": 420.0}},
            "hidden_panes": ["review_side", "bot_upcoming"],
        });
        let state = open_at(old.clone());
        let project = SectionPage::Project { key: "p3".into() };
        assert_eq!(state.trails[&SidebarSection::Tasks], Trail { page: project, ..trail(7) });
        let chat = ChatRef { repo: "/work/app".into(), id: "t1".into() };
        let file = PageStep::File { chat: chat.clone(), path: "a.rs".into() };
        let conversations = Trail { page: SectionPage::Chat(chat), steps: vec![file] };
        assert_eq!(state.trails[&SidebarSection::Conversations], conversations);
        assert_eq!(state.repos[Path::new("/work/app")].files.as_ref().unwrap().tab, "files");
        assert_eq!(state.pane_widths[&WindowSizeClass::Wide], [(Pane::ChatPanel, 420.)].into());
        assert_eq!(state.hidden_panes, [Pane::BotUpcoming].into());
        // The chat's file isn't open while a bot shows in the chat's place.
        let mut bot = old;
        bot["bot"] = "scout".into();
        assert!(!open_at(bot).trails.contains_key(&SidebarSection::Conversations));
    }

    #[test]
    fn changes_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let store = open(&path);
        let repo = Path::new("/work/demo");
        store.repo(repo, |state| state.thread = Some("t1".into()));
        store.update(|state| {
            state.trails.insert(SidebarSection::Tasks, trail(42));
            state.board.list = true;
            state.filters.insert(
                TASKS_BOARD.into(),
                FilterSet {
                    clauses: vec![Clause { field: "status".into(), values: vec!["done".into()], negate: true }],
                },
            );
        });
        store.scrolled(chat_view("t1"), Anchor { item: 12, offset: 30. });
        store.update(|state| {
            state.worked_open.insert("t1".into(), BTreeSet::from([3, 40]));
            state.updates_open.insert("t1".into(), BTreeSet::from([7]));
        });
        store.flush().unwrap();
        let again = open(&path).get();
        assert_eq!(again.worked_open["t1"], BTreeSet::from([3, 40]));
        assert_eq!(again.updates_open["t1"], BTreeSet::from([7]));
        assert_eq!(again.repos[repo].thread.as_deref(), Some("t1"));
        assert_eq!((&again.trails[&SidebarSection::Tasks], again.board.list), (&trail(42), true));
        assert!(again.filters[TASKS_BOARD].clause("status").is_some_and(|clause| clause.negate));
        assert_eq!(again.scroll[&chat_view("t1")], Anchor { item: 12, offset: 30. });
    }

    #[test]
    fn the_last_pick_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let store = open(&path);
        assert_eq!(store.get().last_pick, None);
        let repo = RepoPick::Repo { path: "/work/demo".into(), worktree: true };
        store.update(|state| state.last_pick = Some(repo.clone()));
        store.flush().unwrap();
        assert_eq!(open(&path).get().last_pick, Some(repo));
        store.update(|state| state.last_pick = Some(RepoPick::NoRepo));
        store.flush().unwrap();
        assert_eq!(open(&path).get().last_pick, Some(RepoPick::NoRepo));
        let json = serde_json::to_value(RepoPick::Repo { path: "/a".into(), worktree: false }).unwrap();
        assert_eq!(json, serde_json::json!({"repo": {"path": "/a"}}));
    }

    #[test]
    fn empty_entries_are_dropped() {
        let store = UiStore::in_memory();
        let repo = Path::new("/work/demo");
        store.repo(repo, |state| state.settings_open = true);
        store.scrolled(BOARD_VIEW.into(), Anchor { item: 3, offset: 0. });
        store.repo(repo, |state| state.settings_open = false);
        store.scrolled(BOARD_VIEW.into(), Anchor::default());
        let state = store.get();
        assert!(state.repos.is_empty() && state.scroll.is_empty());
    }

    #[test]
    fn the_review_layout_picked_last_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let store = open(&path);
        // None picked yet: side by side, as before there was a choice.
        assert_eq!(store.read(|state| state.review_layout), ReviewLayout::Split);
        store.update(|state| state.review_layout = ReviewLayout::Unified);
        store.flush().unwrap();
        assert_eq!(open(&path).get().review_layout, ReviewLayout::Unified);
        // A layout this version doesn't know reads as the default.
        let state: UiState = serde_json::from_str(r#"{"review_layout": "stacked"}"#).unwrap();
        assert_eq!(state.review_layout, ReviewLayout::Split);
    }

    #[test]
    fn the_sidebar_is_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let repo = PathBuf::from("/work/demo");
        let sidebar = SidebarState {
            section: SidebarSection::Repos,
            visible: false,
            searches: [(SidebarSection::Tasks, "export".into())].into(),
            expanded: [
                SidebarGroup::Repo(repo.clone()),
                SidebarGroup::RepoFolder(repo.clone(), "src".into()),
                SidebarGroup::DocFolder(2),
                SidebarGroup::DocsArchived,
            ]
            .into(),
            history_open: true,
            history_query: "export".into(),
            repo_page: Some(RepoPage { repo: repo.clone(), file: Some("src/main.rs".into()) }),
            repo_views: [(
                repo.clone(),
                RepoView {
                    commit: Some("1a2b3c4d".into()),
                    uncommitted: true,
                    top: Some("5e6f7a8b".into()),
                    search: Some(RepoSearch { text: "login".into(), by_path: true }),
                },
            )]
            .into(),
            repo_tabs: [(
                repo,
                RepoTabs {
                    tabs: vec![
                        RepoTab::File { path: "src/main.rs".into() },
                        RepoTab::Commit { commit: "1a2b3c4d".into(), path: "src/main.rs".into(), history: None },
                        RepoTab::Commit {
                            commit: "1a2b3c4d".into(),
                            path: "src/old.rs".into(),
                            history: Some(HistoryOf { path: "src/main.rs".into(), from: Some("5e6f7a8b".into()) }),
                        },
                        RepoTab::Working { area: WorkArea::Staged, path: "src/main.rs".into() },
                        RepoTab::Settings,
                    ],
                    active: Some(1),
                },
            )]
            .into(),
            document: Some("DOC-3".into()),
            project: Some("p3".into()),
            tickets_page: TicketsPage::Project,
            project_tabs: BTreeMap::from([("p3".into(), ProjectTab::Updates)]),
            projects_tab: ProjectsTab::Archived,
            inbox: Some("ticket:t42".into()),
            review: Some(3),
            review_history_open: true,
            review_history_query: "fix".into(),
        };
        let store = open(&path);
        store.update(|state| state.sidebar = sidebar.clone());
        store.flush().unwrap();
        assert_eq!(open(&path).get().sidebar, sidebar);
    }

    #[test]
    fn pane_widths_are_independent_across_window_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        std::fs::write(&path, r#"{"version":5,"sidebar":{"visible":false,"width":325}}"#).unwrap();
        let store = open(&path);
        let state = store.get();
        assert!(!state.sidebar.visible);
        for class in [WindowSizeClass::Compact, WindowSizeClass::Regular, WindowSizeClass::Wide] {
            assert_eq!(state.pane_widths[&class][&Pane::SectionSidebar], 325.);
        }

        store.update(|state| {
            let wide = state.pane_widths.get_mut(&WindowSizeClass::Wide).unwrap();
            wide.insert(Pane::SectionSidebar, 450.);
            wide.insert(Pane::ChatPanel, 475.);
        });
        store.flush().unwrap();
        let saved = open(&path).get().pane_widths;
        assert_eq!(saved[&WindowSizeClass::Regular][&Pane::SectionSidebar], 325.);
        assert_eq!(saved[&WindowSizeClass::Wide][&Pane::SectionSidebar], 450.);
        assert_eq!(saved[&WindowSizeClass::Wide][&Pane::ChatPanel], 475.);
    }

    #[test]
    fn a_version_1_file_gets_the_default_sidebar() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        std::fs::write(&path, r#"{"version": 1, "task": 7}"#).unwrap();
        let state = open(&path).get();
        assert_eq!((state.version, &state.trails[&SidebarSection::Tasks]), (VERSION, &trail(7)));
        assert_eq!(state.sidebar, SidebarState::default());
        assert_eq!(state.board_drafts, BoardDrafts::default());
    }

    #[test]
    fn task_drafts_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let drafts = BoardDrafts {
            new_task: Some(NewTaskDraft {
                open: true,
                create_more: true,
                title: "Ship the page".into(),
                properties: serde_json::json!({"priority": "high"}),
                ..NewTaskDraft::default()
            }),
            comments: [(4, "Looks right".into())].into(),
            post_replies: BTreeMap::from([(3, "By Friday".into())]),
            private_comments: [4].into(),
            replies: [(4, [(7, ReplyDraft { text: "Left".into(), private: true })].into())].into(),
        };
        let store = open(&path);
        store.update(|state| state.board_drafts = drafts.clone());
        store.flush().unwrap();
        assert_eq!(open(&path).get().board_drafts, drafts);
    }

    #[test]
    fn a_task_being_added_to_a_column_becomes_a_new_task_draft() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let old = r#"{"version": 3, "board_drafts": {"new_task": ["in_progress", "Fix it"], "comments": {"3": "Hm"}}}"#;
        std::fs::write(&path, old).unwrap();
        let drafts = open(&path).get().board_drafts;
        let draft = drafts.new_task.unwrap();
        assert_eq!((draft.title.as_str(), draft.open), ("Fix it", false));
        assert_eq!(draft.properties, serde_json::json!({"status": "in_progress"}));
        assert_eq!(drafts.comments.get(&3).map(String::as_str), Some("Hm"));
    }

    #[test]
    fn filter_sets_toggle_set_and_negate() {
        let mut set = FilterSet::default();
        set.toggle("status", "done");
        set.toggle("status", "blocked");
        set.toggle("assignee", "me");
        assert!(set.has("status", "done") && set.has("status", "blocked") && set.has("assignee", "me"));
        set.toggle("status", "done");
        assert_eq!(set.clause("status").unwrap().values, ["blocked"]);
        set.toggle("status", "blocked");
        assert!(set.clause("status").is_none());
        set.set("content", Some("export"));
        set.set("content", Some("import"));
        assert_eq!(set.clause("content").unwrap().values, ["import"]);
        set.set("content", Some("  "));
        assert!(set.clause("content").is_none());
        set.negate("assignee");
        assert!(set.clause("assignee").unwrap().negate);
        let both = set.and(&FilterSet { clauses: vec![Clause { field: "x".into(), ..Clause::default() }] });
        assert_eq!(both.clauses.len(), 2);
        set.remove("assignee");
        assert!(set.is_empty());
    }

    #[test]
    fn filters_and_quick_filters_are_saved_per_view() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let store = open(&path);
        let mut board = FilterSet::default();
        board.toggle("priority", "urgent");
        board.negate("priority");
        let pinned = QuickFilter {
            id: "pin-1".into(),
            name: "Urgent".into(),
            filters: board.clone(),
            layout: ViewLayout::List,
            group: ViewGrouping::Priority,
        };
        let hidden = QuickFilter { id: "kanban".into(), name: "Kanban".into(), ..QuickFilter::default() };
        store.update(|state| {
            state.filters.insert(TASKS_BOARD.into(), board.clone());
            state.quick_filters.insert(
                TASKS.into(),
                QuickFilters { items: vec![pinned.clone(), hidden.clone()], active: Some("pin-1".into()) },
            );
            state.sidebar.expanded.insert(SidebarGroup::DocsArchived);
        });
        store.flush().unwrap();
        let again = open(&path).get();
        assert_eq!(again.filters[TASKS_BOARD], board);
        let quick = &again.quick_filters[TASKS];
        assert_eq!((quick.items.clone(), quick.active.as_deref()), (vec![pinned, hidden], Some("pin-1")));
        assert!(again.sidebar.expanded.contains(&SidebarGroup::DocsArchived));
    }

    #[test]
    fn a_version_2_board_becomes_filters() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        std::fs::write(
            &path,
            r#"{"version": 2, "board": {"scope": {"project": "/work/demo"}, "list": true, "who": "nobody",
                "creator": "bots", "priority": "high", "show_cancelled": true}}"#,
        )
        .unwrap();
        let state = open(&path).get();
        assert_eq!(state.version, VERSION);
        assert!(state.board.list);
        let set = &state.filters[TASKS_BOARD];
        assert!(set.has("repo", "/work/demo") && set.has("assignee", "none"));
        assert!(set.has("creator", "bots") && set.has("priority", "high"));
        assert!(!state.filters.contains_key(LEGACY_TASKS_SIDEBAR));
        assert!(state.quick_filters.is_empty());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        std::fs::write(&path, r#"{"version": 2, "board": {"scope": "waiting", "who": "anyone"}}"#).unwrap();
        let state = open(&path).get();
        assert!(state.filters.is_empty());
        assert_eq!(state.quick_filters[TASKS].active.as_deref(), Some("waiting"));
    }

    #[test]
    fn version_6_drops_the_retired_panes_and_task_groups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        std::fs::write(
            &path,
            r#"{"version": 6, "bot": "scout", "bot_tab": "settings",
                "pane_widths": {"regular": {"settings_tabs": 240.0, "bot_panel": 360.0, "chat_panel": 420.0}},
                "hidden_panes": ["settings_tabs", "bot_panel", "task_properties"],
                "sidebar": {"section": "bots",
                    "collapsed": [{"task_status": "Done"}, {"quick_filters": "tasks"}, {"bot": "scout"}]},
                "filters": {"tasks.sidebar": {"clauses": []}}}"#,
        )
        .unwrap();
        let state = open(&path).get();
        assert_eq!(state.version, VERSION);
        assert!(state.bot_settings_open);
        assert_eq!(state.settings_tab, Tab::General);
        let regular = &state.pane_widths[&WindowSizeClass::Regular];
        assert_eq!(regular.keys().copied().collect::<Vec<_>>(), [Pane::ChatPanel]);
        assert_eq!(state.hidden_panes.iter().copied().collect::<Vec<_>>(), [Pane::TaskProperties]);
        // Nothing that was collapsed is kept.
        assert!(state.sidebar.expanded.is_empty());
        assert_eq!(state.sidebar.section, SidebarSection::Conversations);
        assert!(state.filters.is_empty());
    }

    #[test]
    fn version_10_drops_bots_task_threads_from_the_sidebar() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        std::fs::write(
            &path,
            r#"{"version": 9, "bot": "scout", "sidebar": {"section": "reviews", "bot_worker": ["/work/app", "t9"],
                "expanded": [{"bot": "scout"}, {"doc_folder": 2}]}}"#,
        )
        .unwrap();
        let state = open(&path).get();
        assert_eq!((state.version, state.bot.as_deref()), (VERSION, Some("scout")));
        assert_eq!(state.sidebar.section, SidebarSection::Reviews);
        assert_eq!(state.sidebar.expanded, [SidebarGroup::DocFolder(2)].into());
    }

    #[test]
    fn the_removed_settings_tab_opens_general_without_losing_other_state() {
        let state: UiState =
            serde_json::from_str(r#"{"settings_tab": "automations", "bot": "scout", "bot_settings_open": true}"#)
                .unwrap();
        assert_eq!(state.settings_tab, Tab::General);
        assert_eq!(state.bot.as_deref(), Some("scout"));
        assert!(state.bot_settings_open);
    }

    #[test]
    fn the_profile_tab_opens_general_where_the_profile_is() {
        let state: UiState = serde_json::from_str(r#"{"settings_tab": "profile"}"#).unwrap();
        assert_eq!(state.settings_tab, Tab::General);
    }

    /// The UI state's rows as the app kept them before one Conversations section.
    fn rows_before_conversations(section: &str) -> serde_json::Map<String, serde_json::Value> {
        let rows = serde_json::json!({
            "projects": {"/work/app": {"thread": "t1", "settings_open": false, "files": null}},
            "bot": "scout",
            "bot_settings_open": true,
            "scroll": {"sidebar:threads": {"item": 0, "offset": 80.0}, "chat:t1": {"item": 2, "offset": 0.0}},
            "sidebar": {
                "section": section,
                "visible": true,
                "searches": {"threads": "export", "bots": "", "tasks": "board"},
                "collapsed": [
                    {"project": "/work/app"},
                    {"workspace": {"project": "/work/app", "folder": null, "branch": "main"}},
                    {"bot": "scout"}
                ],
                "done_open": true,
                "bot_worker": ["/work/app", "t9"]
            }
        });
        match rows {
            serde_json::Value::Object(rows) => rows,
            _ => unreachable!(),
        }
    }

    #[test]
    fn threads_and_bots_become_one_conversations_section() {
        // Last on Threads: its chat shows. Only Tasks keeps its search.
        let hub = Arc::new(Hub::in_memory().unwrap());
        sections::put_rows::<UiState>(&hub, rows_before_conversations("threads"));
        let state = hub.read(read).unwrap();
        assert_eq!(state.sidebar.section, SidebarSection::Conversations);
        assert_eq!(state.sidebar.searches.get(&SidebarSection::Conversations), None);
        assert_eq!(state.sidebar.searches.get(&SidebarSection::Tasks).map(String::as_str), Some("board"));
        assert!(state.sidebar.expanded.is_empty() && !state.sidebar.history_open);
        assert_eq!((state.bot.as_deref(), state.bot_settings_open), (None, false));
        // Each repo's open thread is still there, for the chat open last.
        assert_eq!(state.repos[Path::new("/work/app")].thread.as_deref(), Some("t1"));
        assert_eq!(state.chat, None);
        assert!(!state.scroll.contains_key("sidebar:threads") && state.scroll.contains_key("chat:t1"));

        // Last on Bots: the bot shows.
        let hub = Arc::new(Hub::in_memory().unwrap());
        sections::put_rows::<UiState>(&hub, rows_before_conversations("bots"));
        let state = hub.read(read).unwrap();
        assert_eq!(state.sidebar.section, SidebarSection::Conversations);
        assert_eq!(state.sidebar.searches.get(&SidebarSection::Conversations), None);
        assert_eq!((state.bot.as_deref(), state.bot_settings_open), (Some("scout"), true));

        // Elsewhere, such as on Tasks: the section stays, and so does the bot.
        let hub = Arc::new(Hub::in_memory().unwrap());
        sections::put_rows::<UiState>(&hub, rows_before_conversations("tasks"));
        let state = hub.read(read).unwrap();
        assert_eq!((state.sidebar.section, state.bot.as_deref()), (SidebarSection::Tasks, Some("scout")));
    }

    #[test]
    fn the_conversations_search_is_dropped_and_the_tasks_one_kept() {
        let hub = Arc::new(Hub::in_memory().unwrap());
        let rows = serde_json::json!({
            "sidebar": {"section": "conversations", "searches": {"conversations": "export", "tasks": "board"}}
        });
        let serde_json::Value::Object(rows) = rows else { unreachable!() };
        sections::put_rows::<UiState>(&hub, rows);
        let state = hub.read(read).unwrap();
        assert_eq!(state.sidebar.searches, [(SidebarSection::Tasks, "board".to_owned())].into());
    }

    #[test]
    fn the_upgrade_is_written_with_the_next_change() {
        let hub = Arc::new(Hub::in_memory().unwrap());
        sections::put_rows::<UiState>(&hub, rows_before_conversations("threads"));
        let store = UiStore::new(hub.clone(), Duration::from_millis(10));
        // A change elsewhere writes the upgraded sidebar and bot too.
        store.update(|state| state.chat = Some((PathBuf::from("/work/app"), "t1".into())));
        // So the bot opened after stays open, the sidebar no longer being one from before.
        store.update(|state| state.bot = Some("scout".into()));
        let again = UiStore::new(hub, Duration::from_millis(10)).get();
        assert_eq!(again.bot.as_deref(), Some("scout"));
        assert_eq!(again.chat, Some((PathBuf::from("/work/app"), "t1".into())));
        assert_eq!(again.sidebar.section, SidebarSection::Conversations);
    }

    #[test]
    fn a_version_8_file_has_one_conversations_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let mut old = serde_json::Value::Object(rows_before_conversations("bots"));
        old["version"] = 8.into();
        std::fs::write(&path, old.to_string()).unwrap();
        let state = open(&path).get();
        assert_eq!(state.sidebar.section, SidebarSection::Conversations);
        assert_eq!(state.bot.as_deref(), Some("scout"));
        assert!(state.sidebar.expanded.is_empty());
    }

    const V7: &str = include_str!("../tests/fixtures/ui-state-v7.json");
    const V8: &str = include_str!("../tests/fixtures/ui-state-v8.json");

    #[test]
    fn old_file_filters_keep_their_repo_meaning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let filters = serde_json::json!({"clauses": [{"field": "project", "values": ["none"]}]});
        let state = serde_json::json!({
            "version": 9,
            "filters": {"tasks.board": filters.clone()},
            "quick_filters": {"tasks": {"items": [{"filters": filters}]}},
        });
        std::fs::write(&path, state.to_string()).unwrap();
        let state = open(&path).get();
        assert!(state.filters[TASKS_BOARD].has("repo", "none"));
        assert!(state.quick_filters[TASKS].items[0].filters.has("repo", "none"));
    }

    #[test]
    fn real_files_of_each_current_version_are_imported() {
        let repo = Path::new("/home/user/work/app");
        for json in [V7, V8] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("ui-state.json");
            std::fs::write(&path, json).unwrap();
            let state = open(&path).get();
            assert_eq!(state.version, VERSION);
            assert_eq!(state.repos[repo].thread.as_deref(), Some("t1"));
            assert_eq!(state.trails[&SidebarSection::Tasks].steps, trail(12).steps);
            assert_eq!(state.bot.as_deref(), Some("scout"));
            assert_eq!(state.sidebar.section, SidebarSection::Tasks);
            assert_eq!(state.scroll[&chat_view("t1")], Anchor { item: 4, offset: 12. });
            assert_eq!(state.pane_widths[&WindowSizeClass::Wide][&Pane::TaskProperties], 385.5625);
            assert!(state.filters[TASKS_BOARD].has("priority", "high"));
            assert_eq!(state.quick_filters[TASKS].active.as_deref(), Some("mine"));
            // The file stays as it was; the hub keeps the state from now on.
            assert_eq!(std::fs::read_to_string(&path).unwrap(), json);
            let hub = Hub::open(&dir.path().join("hub.db")).unwrap();
            assert!(hub.read(|read| read.get::<crate::usage::Imported>(KIND)).unwrap().is_some());
        }
    }

    #[test]
    fn frequent_changes_are_coalesced_into_one_action() {
        let hub = Arc::new(Hub::in_memory().unwrap());
        let store = UiStore::new(hub.clone(), Duration::from_millis(50));
        let commits = hub.subscribe();
        for step in 1..=60u16 {
            store.update_debounced(|state| {
                let widths = state.pane_widths.entry(WindowSizeClass::Regular).or_default();
                widths.insert(Pane::ChatPanel, f32::from(200 + step));
            });
            store.scrolled(BOARD_VIEW.into(), Anchor { item: usize::from(step), offset: 0. });
        }
        // The window sees each change at once.
        assert_eq!(store.anchor(BOARD_VIEW), Some(Anchor { item: 60, offset: 0. }));
        assert!(commits.try_recv().is_err(), "nothing is written while changes come");
        let committed = commits.recv_blocking().unwrap();
        assert!(committed.touches(KIND));
        assert!(commits.try_recv().is_err(), "one commit for all of them");
        let saved = hub.read(read).unwrap();
        assert_eq!(saved.pane_widths[&WindowSizeClass::Regular][&Pane::ChatPanel], 260.);
        assert_eq!(saved.scroll[BOARD_VIEW].item, 60);
    }

    #[test]
    fn a_second_instance_sees_and_keeps_the_others_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let one = UiStore::new(Arc::new(Hub::open(&path).unwrap()), Duration::from_millis(10));
        let two = UiStore::new(Arc::new(Hub::open(&path).unwrap()), Duration::from_millis(10));
        one.update(|state| _ = state.trails.insert(SidebarSection::Tasks, trail(3)));
        two.update(|state| state.bot = Some("scout".into()));
        two.refresh();
        assert_eq!((two.get().trails.len(), two.get().bot.as_deref()), (1, Some("scout")));
        // A change settling in one isn't lost when it follows the other's.
        one.update_debounced(|state| state.board.list = true);
        one.refresh();
        assert!(one.get().board.list);
        assert_eq!(one.get().bot.as_deref(), Some("scout"));
        one.flush().unwrap();
        two.refresh();
        assert!(two.get().board.list && two.get().trails[&SidebarSection::Tasks] == trail(3));
    }
}
