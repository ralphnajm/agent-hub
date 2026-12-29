//! The Tasks side of the app: the rail's switch between threads and tasks,
//! and the tickets view shown (`tickets_view.rs`): the board (or list) of the view picked in the
//! sidebar (`tickets_sidebar.rs`), with the selected task's detail beside it (`task_detail.rs`).

use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::scroll::{ScrollableElement as _, Scrollbar};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use super::filter::chips::{OnEdit, chips};
use super::filter::menu::{FilterMenu, MenuData, Source, filter_button};
use super::filter::quick::{self, QuickEdit};
use super::filter::{Clock, Edit, FilterSet, ViewGrouping as Grouping};
use super::grouping::{self, Group};
use super::projects_page::project_properties;
use super::resize_handle::{pane_visible, workspace_width};
use super::sidebar::{matches_query, path_name};
use super::task_filters::{self, Facts, Known, ThreadFacts, shows_cancelled};
use super::task_picker::{Field, Target, priority_label, priority_mark};
use super::tickets_sidebar::TicketsPage;
use super::tickets_view::{TicketScope, TicketsView};
use super::work_state::{Standing, WorkState};
use super::workspace::WorkspaceView;
use crate::app_usage::ran;
use crate::clock::now;
use crate::ui::host_mark::ticket_key;
use crate::ui::icons::{IconName, icon};
use crate::ui::places;
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::app_usage::{Command, How};
use ar_store::threads::ThreadState;
use ar_store::ui_state::Pane;
use ar_tasks::{
    Assignee, NewTask, Op, Priority, Project, ProjectId, PullRequest, PullRequestRef, Role, Status, Task, TaskId,
    ThreadRef,
};

/// The list's groups, in order; Cancelled shows only when asked for. To do comes before Backlog, as
/// in Linear's lists: what's ready matters more. The board's columns follow the flow ([`Status::ALL`]).
const LIST_GROUPS: [Status; 8] = [
    Status::ToDo,
    Status::Backlog,
    Status::Planning,
    Status::InDevelopment,
    Status::Blocked,
    Status::InReview,
    Status::Done,
    Status::Cancelled,
];
const COLUMN_WIDTH: f32 = 272.;
/// Cards are raised surfaces (DESIGN.md).
const CARD_RADIUS: f32 = 10.;

pub use ar_store::ui_state::SidebarSection as Rail;

/// Whether the main area shows the tickets or those deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Showing {
    /// The tickets view shown.
    #[default]
    Tickets,
    /// Deleted tasks, to restore.
    Deleted,
}

/// How a view lays out tickets.
pub use ar_store::ui_state::ViewLayout as Layout;

/// The Tasks side's state.
pub struct Board {
    pub showing: Showing,
    /// The view of all tickets.
    all: TicketsView,
    /// Each project's view, once it's been needed.
    projects: BTreeMap<ProjectId, TicketsView>,
    /// Whose view is shown.
    shown: TicketScope,
    /// Focus follows the selection so card and page shortcuts work after a click.
    focus: Option<FocusHandle>,
    /// The property picker open, on the task page or in the new task dialog.
    pub picker: Option<super::task_picker::Picker>,
    /// The new task dialog.
    pub new_task: Option<super::new_task::NewTaskForm>,
}

impl Board {
    /// A board as it first opens: all tickets, on My tickets.
    pub fn new() -> Self {
        Self {
            showing: Showing::default(),
            all: TicketsView::new(TicketScope::All),
            projects: BTreeMap::new(),
            shown: TicketScope::All,
            focus: None,
            picker: None,
            new_task: None,
        }
    }

    /// The view shown.
    pub fn view(&self) -> &TicketsView {
        self.view_in(self.shown).unwrap_or(&self.all)
    }

    pub fn view_mut(&mut self) -> &mut TicketsView {
        self.view_in_mut(self.shown)
    }

    /// The view of `scope`, if it's been needed.
    pub fn view_in(&self, scope: TicketScope) -> Option<&TicketsView> {
        match scope {
            TicketScope::All => Some(&self.all),
            TicketScope::Project(id) => self.projects.get(&id),
        }
    }

    /// The view of `scope`, made the first time.
    pub fn view_in_mut(&mut self, scope: TicketScope) -> &mut TicketsView {
        match scope {
            TicketScope::All => &mut self.all,
            TicketScope::Project(id) => self.projects.entry(id).or_insert_with(|| TicketsView::new(scope)),
        }
    }

    pub fn views(&self) -> impl Iterator<Item = &TicketsView> {
        std::iter::once(&self.all).chain(self.projects.values())
    }

    pub fn views_mut(&mut self) -> impl Iterator<Item = &mut TicketsView> {
        std::iter::once(&mut self.all).chain(self.projects.values_mut())
    }

    /// Saves the filters of the view shown in `from` as a new view of All tickets, shown there.
    /// A project's goes with the project as one of its filters, and its own stay as they were.
    pub fn save_view(&mut self, from: TicketScope, name: String) {
        let Some(view) = self.view_in(from) else { return };
        let (active, mut filters) = (view.active(), view.filters());
        match from {
            TicketScope::All => {
                self.all.edits.remove(&active.id);
            }
            TicketScope::Project(id) => filters.toggle("project", &id.key()),
        }
        let group = Some(active.group).filter(|group| TicketScope::All.groups_by(*group)).unwrap_or_default();
        quick::pin(&mut self.all.quick, &TicketScope::All.default_views(), name, filters, (active.layout, group));
    }

    /// The handle the Tasks side's shortcuts listen on.
    pub fn focus_handle(&mut self, cx: &mut App) -> &FocusHandle {
        self.focus.get_or_insert_with(|| cx.focus_handle())
    }
}

/// One ticket page's state: the one in the main area, or one beside a chat.
#[derive(Default)]
pub struct TaskPage {
    /// The task whose detail is open: change it with [`TaskPage::select`].
    pub selected: Option<TaskId>,
    /// Keeps the selected ticket followed on its host while it's open.
    pub on_screen: Option<crate::connectors::OnScreenTask>,
    /// The task page's comment box, for the selected task.
    pub comment: Option<Entity<gpui_component::input::TextareaState>>,
    pub comment_edit: Option<(u64, Entity<gpui_component::input::TextareaState>)>,
    /// The selected task's title or description, while being edited.
    pub editing: Option<Editing>,
    /// Where the task page is scrolled to.
    pub page_scroll: gpui::ScrollHandle,
    /// The box for a new subtask's title, on the task page.
    pub subtask: Option<Entity<InputState>>,
    /// The ticket whose earlier reviews are unfolded, on its page.
    pub earlier_reviews: Option<TaskId>,
    /// The picker of the comment box or the description, while a name (`@`)
    /// or a ticket or review (`#`) is typed.
    pub mention_picker: Option<super::mentions::MentionPicker>,
    /// The ticket whose comment box blocks it on whoever it mentions.
    pub blocking: Option<TaskId>,
}

/// Where a ticket page is: the main area's, or the side view of the chat with this id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageHost {
    Board,
    Side(gpui::EntityId),
}

/// A ticket page beside a chat.
pub struct SidePage {
    pub chat: WeakEntity<super::chat::ChatView>,
    pub page: TaskPage,
}

impl TaskPage {
    /// Opens ticket `id`, or none: a hosted ticket on a page is read again from its host every
    /// 15 seconds.
    pub fn select(&mut self, id: Option<TaskId>) {
        if self.selected != id {
            self.comment_edit = None;
        }
        self.selected = id;
        self.on_screen = id.map(crate::connectors::OnScreenTask::new);
    }
}

impl WorkspaceView {
    /// Asks for hosted ticket `id` to be read again from its host now; a local one has no host.
    pub(super) fn refresh_hosted(&self, id: TaskId, cx: &mut App) {
        let hosted = self.tasks.tasks().get_including_deleted(id).is_some_and(|task| task.remote.is_some());
        if hosted {
            crate::data::apply(ar_data::Actor::App, ar_tasks::HostedAction::Refresh { task: id }, cx);
        }
    }

    /// The state of the ticket page at `host`.
    pub(super) fn page(&self, host: PageHost) -> &TaskPage {
        match host {
            PageHost::Board => &self.board.view().page,
            PageHost::Side(chat) => self.side_pages.get(&chat).map_or(&self.no_page, |side| &side.page),
        }
    }

    /// The state of the ticket page at `host`, to change.
    pub(super) fn page_mut(&mut self, host: PageHost) -> &mut TaskPage {
        match host {
            PageHost::Side(chat) if self.side_pages.contains_key(&chat) => {
                self.side_pages.get_mut(&chat).map(|side| &mut side.page).unwrap_or(&mut self.no_page)
            }
            PageHost::Board => &mut self.board.view_mut().page,
            PageHost::Side(_) => &mut self.no_page,
        }
    }

    /// Every ticket page there is: the main area's and those beside chats.
    pub(super) fn pages(&self) -> impl Iterator<Item = &TaskPage> {
        std::iter::once(&self.board.view().page).chain(self.side_pages.values().map(|side| &side.page))
    }
}

/// A task's title or description being edited in place.
pub struct Editing {
    pub id: TaskId,
    pub title: Option<Entity<InputState>>,
    pub purpose: Option<Entity<gpui_component::input::TextareaState>>,
}

/// A card being dragged to another column.
#[derive(Clone)]
pub struct DraggedTask {
    pub id: TaskId,
    title: SharedString,
}

impl Render for DraggedTask {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .w(px(COLUMN_WIDTH - 24.))
            .px_3()
            .py_2p5()
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(theme.ring)
            .bg(theme.popover)
            .shadow_lg()
            .text(Text::Sm, cx)
            .child(self.title.clone())
    }
}

/// A status's icon and color.
pub fn status_icon(status: Status, cx: &App) -> (IconName, gpui::Hsla) {
    let theme = cx.theme();
    match status {
        Status::Backlog => (IconName::CircleDashed, theme.muted_foreground),
        Status::ToDo => (IconName::Circle, theme.muted_foreground),
        Status::Planning => (IconName::ListChecks, theme.primary),
        Status::InDevelopment => (IconName::CircleDot, theme.primary),
        Status::Blocked => (IconName::CircleSlash, theme.danger),
        Status::InReview => (IconName::Eye, theme.warning),
        Status::Done => (IconName::CircleCheck, theme.success),
        Status::Cancelled => (IconName::CircleX, theme.muted_foreground),
    }
}

/// A priority's icon, when it isn't normal.
fn priority_icon(priority: Priority, cx: &App) -> Option<(IconName, gpui::Hsla)> {
    let theme = cx.theme();
    match priority {
        Priority::Urgent => Some((IconName::TriangleAlert, theme.danger)),
        Priority::High => Some((IconName::SignalHigh, theme.warning)),
        Priority::Normal => None,
        Priority::Low => Some((IconName::SignalLow, theme.muted_foreground)),
    }
}

/// Who a task is for, as their face.
pub fn assignee_mark(assignee: &Assignee, repo: Option<&Path>, cx: &App) -> Option<AnyElement> {
    assignee.party().map(|party| crate::ui::avatar::party_avatar(&party, repo, IconSize::Md, cx))
}

impl WorkspaceView {
    /// Whether the thread asks the user or has stopped and needs attention.
    fn thread_needs_user(&self, thread: &ThreadRef, cx: &App) -> bool {
        let state = match self.runners.get(&thread.id) {
            Some(runner) => Some(runner.read(cx).state()),
            None => self.workspace.thread(&thread.repo, &thread.id).map(|meta| self.thread_state(meta, cx)),
        };
        matches!(state, Some(ThreadState::Failed | ThreadState::Interrupted))
            || self.runners.get(&thread.id).is_some_and(|runner| runner.read(cx).asks_operator())
    }

    /// The tasks waiting on the user, for the rail's badge and its view.
    pub(super) fn waiting_on_me(&self, cx: &App) -> Vec<TaskId> {
        self.tasks
            .tasks()
            .waiting_on_operator(|thread| self.thread_needs_user(thread, cx))
            .iter()
            .map(|t| t.id)
            .collect()
    }

    /// What filters need beyond the tasks: what waits on the user, and the
    /// threads tasks are linked to.
    pub(super) fn task_facts(&self, cx: &App) -> Facts<'_> {
        let tasks = self.tasks.tasks();
        let waiting = self.waiting_on_me(cx).into_iter().collect();
        let mut threads = std::collections::HashMap::new();
        for task in tasks.all() {
            for thread in task.threads.executing.iter().chain(&task.threads.planner).chain(&task.threads.attached) {
                if threads.contains_key(thread) {
                    continue;
                }
                let meta = self.workspace.thread(&thread.repo, &thread.id);
                let place =
                    meta.and_then(|meta| meta.branch.clone().or_else(|| meta.workspace.as_deref().map(path_name)));
                let title = meta.map_or_default(|meta| meta.title.clone());
                let bots = self.threads_bot(thread, cx).is_some();
                threads.insert(thread.clone(), ThreadFacts { title, place, bots });
            }
        }
        Facts::new(tasks, waiting, threads)
    }

    fn assignment_label(&self, task: &Task, cx: &App) -> String {
        let party = self.assignee_name(&task.handler());
        task.agent
            .as_ref()
            .map_or_else(|| party.clone(), |spec| format!("{party} · {}", self.agent_spec_name(spec, cx)))
    }

    fn task_matches_search(task: &Task, query: &str) -> bool {
        matches_query(
            query,
            &[
                &task.title,
                &task.purpose,
                &task.key(),
                &task.aliases.join(" "),
                // As it was written before keys.
                &task.id.key(),
                task.status.label(),
                match &task.assignee {
                    Assignee::Person { .. } if task.assignee.is_operator() => "You",
                    Assignee::Person { id } | Assignee::Bot { id } => id,
                    Assignee::Unassigned => "No assignee",
                },
                task.agent.as_ref().and_then(ar_tasks::AgentSpec::provider).map_or("", ar_agents::Provider::name),
                task.agent.as_ref().and_then(|spec| spec.model.as_deref()).unwrap_or_default(),
                &task.repo.as_deref().map_or_else(String::new, path_name),
            ],
        )
    }

    /// The tasks matching the current filters and search.
    fn shown_tasks(&self, cx: &App) -> Vec<Task> {
        let facts = self.task_facts(cx);
        let query = self.section_query(Rail::Tasks);
        self.board
            .view()
            .tickets(self.tasks.tasks(), &facts, &Clock::system())
            .into_iter()
            .filter(|task| query.is_empty() || Self::task_matches_search(task, &query))
            .cloned()
            .collect()
    }

    fn filter_menu_data(&self, scope: TicketScope, cx: &App) -> Option<MenuData> {
        let view = self.board.view_in(scope)?;
        let facts = self.task_facts(cx);
        let candidates = view.candidates(self.tasks.tasks(), false, now());
        let items: Vec<_> = candidates.iter().map(|task| facts.item(task)).collect();
        let known = Known {
            bots: self.bots.iter().map(|bot| (bot.id.as_str(), bot.name.as_str())).collect(),
            model_name: &|kind, model| self.catalog.read(cx).model_name(kind, model),
            repos: self.workspace.repos(),
            named_projects: self.tasks.projects(),
        };
        Some(MenuData {
            fields: scope.fields(),
            choices: task_filters::choices(&known, &facts, &items),
            set: view.view_edits(),
            pin: true,
        })
    }

    /// Changes the filters of `scope`'s view; saving them as a view makes a new row of the sidebar
    /// with the view's filters and what was changed in them.
    fn edit_filters(&mut self, scope: TicketScope, edit: &Edit, cx: &mut Context<Self>) {
        if *edit == Edit::Pin {
            let Some(data) = self.filter_menu_data(scope, cx) else { return };
            if data.set.is_empty() {
                return;
            }
            let name = task_filters::pin_name(&data.set, &data.choices);
            let name = if name.is_empty() { "New view".to_owned() } else { name };
            self.board.save_view(scope, name.clone());
            self.set_showing(Showing::Tickets);
            super::notifications::toast(
                gpui_component::notification::Notification::success(format!("Saved the view {name}")),
                cx,
            );
        } else {
            edit.apply(self.board.view_in_mut(scope).view_edits_mut());
        }
        cx.notify();
    }

    /// Changes the views of `scope`; choosing one shows it.
    pub(super) fn edit_quick(&mut self, scope: TicketScope, edit: &QuickEdit, cx: &mut Context<Self>) {
        if matches!(edit, QuickEdit::Apply(_)) {
            self.set_showing(Showing::Tickets);
        }
        if self.board.view_in_mut(scope).edit(edit) {
            super::notifications::toast(gpui_component::notification::Notification::success("Deleted the view"), cx);
        }
        self.save_settings();
        cx.notify();
    }

    pub(super) fn task_filter_menu(
        scope: TicketScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FilterMenu> {
        let source = cx.weak_entity();
        let editor = cx.weak_entity();
        let source: Source =
            Rc::new(move |cx: &App| source.upgrade().and_then(|this| this.read(cx).filter_menu_data(scope, cx)));
        let on_edit: OnEdit = Rc::new(move |edit, _, cx| {
            let _ = editor.update(cx, |this, cx| this.edit_filters(scope, &edit, cx));
        });
        cx.new(|cx| FilterMenu::new(scope.filter_id(), source, on_edit, window, cx))
    }

    /// Shows the tickets view of `scope`.
    pub(super) fn show_tickets(&mut self, scope: TicketScope, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tickets_scope(scope, cx);
        if self.board.view_in_mut(scope).filter_menu.is_none() {
            let menu = Self::task_filter_menu(scope, window, cx);
            self.board.view_in_mut(scope).filter_menu = Some(menu);
        }
    }

    /// Makes `scope`'s view the one shown.
    pub(super) fn set_tickets_scope(&mut self, scope: TicketScope, cx: &mut Context<Self>) {
        // Only All tickets has Recently deleted.
        if scope != TicketScope::All {
            self.board.showing = Showing::Tickets;
        }
        if self.board.shown != scope {
            // Only a page that's shown is followed on its host.
            self.board.view_mut().page.on_screen = None;
            self.board.picker = None;
            self.board.shown = scope;
            let page = &mut self.board.view_mut().page;
            page.on_screen = page.selected.map(crate::connectors::OnScreenTask::new);
            cx.notify();
        }
    }

    /// Opens the board's filter menu, for the F key.
    pub(super) fn open_task_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.board.showing != Showing::Deleted
            && let Some(menu) = &self.board.view().filter_menu
        {
            menu.update(cx, |menu, cx| menu.show(window, cx));
        }
    }

    pub(super) fn focus_task_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.task_page_open().is_some() {
            self.close_task_page(window, cx);
        }
        let search = &self.sidebar_search[&Rail::Tasks];
        search.update(cx, |search, cx| search.focus(window, cx));
    }

    fn render_filter_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let scope = self.board.view().scope;
        let edits = self.board.view().view_edits();
        if edits.is_empty() {
            return None;
        }
        let data = self.filter_menu_data(scope, cx)?;
        let editor = cx.weak_entity();
        let on_edit: OnEdit = Rc::new(move |edit, _, cx| {
            let _ = editor.update(cx, |this, cx| this.edit_filters(scope, &edit, cx));
        });
        chips(&scope.filter_id(), &data.fields, &edits, &data.choices, &on_edit, cx)
    }

    /// Applies `op` for the user, keeping what went wrong to show.
    pub(super) fn task_op(&mut self, op: Op, cx: &mut Context<Self>) -> Option<ar_tasks::Applied> {
        match self.apply_task(&Role::Operator, op, cx) {
            Ok(applied) => Some(applied),
            Err(err) => {
                super::notifications::toast(gpui_component::notification::Notification::error(err.to_string()), cx);
                None
            }
        }
    }

    /// Opens task `id`'s page; a review opens on its own screen, over its ticket's page.
    pub(super) fn select_task(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        // A review that was a task is named by the id it had.
        let tasks = self.tasks.tasks();
        if tasks.get_including_deleted(id).is_none()
            && let Some(review) = tasks.review_named(PullRequestRef::Task(id)).map(|review| review.id)
        {
            self.show_review(review, window, cx);
            return;
        }
        self.show_ticket_board(cx);
        self.show_tickets(TicketScope::All, window, cx);
        self.open_task_detail(id, window, cx);
    }

    /// Opens ticket `id` from what the Tickets section shows, such as a link on a ticket's or a
    /// project's page: on a project's page it stays the project's, so back returns there.
    pub(super) fn follow_task(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.rail() == Rail::Tasks
            && self.tickets_page() == TicketsPage::Project
            && self.tasks.tasks().get(id).is_some();
        if here {
            self.close_overlays(window, cx);
            self.open_task_detail(id, window, cx);
        } else {
            self.select_task(id, window, cx);
        }
    }

    /// Opens review `name` on its own screen, over its ticket's page (or, for
    /// a review on no ticket, over what's shown).
    pub(super) fn show_review(&mut self, name: impl Into<PullRequestRef>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        let Some(review) = self.tasks.tasks().review_named(name.into()) else { return };
        let (id, ticket) = (review.id, review.ticket());
        // A ticket already open stays where it was opened from.
        if let Some(ticket) = ticket.filter(|ticket| !(self.tickets_shown() && self.task_page_open() == Some(*ticket)))
        {
            self.show_ticket_board(cx);
            self.show_tickets(TicketScope::All, window, cx);
            self.open_task_detail(ticket, window, cx);
        }
        self.open_review(id, window, cx);
    }

    /// Opens task `id`'s page in the main area.
    pub(super) fn open_task_detail(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.tasks().get_including_deleted(id) else { return };
        let deleted = task.deleted;
        let showing = if deleted { Showing::Deleted } else { Showing::Tickets };
        if self.board.showing != showing {
            self.set_showing(showing);
        }
        let page = &self.board.view().page;
        if page.selected != Some(id) || (!deleted && page.comment.is_none()) {
            let comment = (!deleted).then(|| Self::comment_box(PageHost::Board, id, window, cx));
            self.board.picker = None;
            let page = &mut self.board.view_mut().page;
            page.editing = None;
            page.subtask = None;
            page.comment = comment;
        }
        self.board.view_mut().page.select(Some(id));
        self.refresh_hosted(id, cx);
        self.focus_board(window, cx);
        self.save_settings();
        cx.notify();
    }

    /// A ticket's menu, on its card or row and in its page's header (`threads`), where it also
    /// opens the threads of a bot's ticket.
    pub(super) fn task_menu(
        id: TaskId,
        deleted: bool,
        threads: bool,
        view: WeakEntity<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
        move |menu: PopupMenu, _: &mut Window, cx: &mut Context<PopupMenu>| {
            let view = view.clone();
            let label = if deleted { "Delete forever" } else { "Delete" };
            let mut menu = menu;
            let opened = view.read_with(cx, |this, _| this.bot_threads(id).filter(|_| threads)).ok().flatten();
            for (label, thread) in opened.into_iter().flatten() {
                let view = view.clone();
                menu =
                    menu.item(PopupMenuItem::new(label).icon(icon(IconName::MessagesSquare, IconSize::Sm)).on_click(
                        move |_, window, cx| {
                            // After the menu dismisses and restores focus.
                            let (view, thread) = (view.clone(), thread.clone());
                            window.defer(cx, move |window, cx| {
                                let _ = view.update(cx, |this, cx| this.open_task_thread(&thread, window, cx));
                            });
                        },
                    ));
            }
            menu.item(PopupMenuItem::new(label).icon(icon(IconName::Trash, IconSize::Sm)).danger().on_click(
                move |_, window, cx| {
                    // Let the menu dismiss and restore focus before opening the dialog.
                    let view = view.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = view.update(cx, |this, cx| this.confirm_task_delete(id, deleted, window, cx));
                    });
                },
            ))
        }
    }

    /// The threads of ticket `id` by the label that opens each, when it's a bot's.
    fn bot_threads(&self, id: TaskId) -> Option<Vec<(&'static str, ThreadRef)>> {
        let task = self.tasks.tasks().get(id).filter(|task| matches!(task.works_for(), Assignee::Bot { .. }))?;
        let worker = task.threads.executing.clone().map(|thread| ("View worker thread", thread));
        let planner = task.threads.planner.clone().map(|thread| ("View planner thread", thread));
        Some(worker.into_iter().chain(planner).collect())
    }

    /// The button in the header of ticket `id`'s page that opens its menu.
    pub(super) fn task_menu_button(id: TaskId, view: WeakEntity<Self>) -> impl IntoElement + use<> {
        Button::new("ticket-menu")
            .icon(icon(IconName::Ellipsis, IconSize::Md))
            .ghost()
            .small()
            .accessibility_label("Ticket options")
            .tooltip("Ticket options")
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, Self::task_menu(id, false, true, view))
    }

    /// Fixtures for the headless screenshot script, using the real keyboard paths.
    #[cfg(debug_assertions)]
    pub(super) fn test_task_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(scene) = std::env::var("AR_TEST_TASK_DELETE") else { return };
        let keys = match scene.as_str() {
            "menu" | "list-menu" => "shift-f10",
            "dialog" => "delete",
            "deleted" => {
                self.test_deleted_tasks(cx);
                return;
            }
            _ => return,
        };
        let repo = self.workspace.active().map(Path::to_path_buf);
        let new = |title: &str, parent| NewTask {
            title: title.into(),
            repo: repo.clone(),
            assignee: Assignee::operator(),
            parent,
            ready: true,
            ..NewTask::default()
        };
        let Some(id) =
            self.task_op(Op::Create(new("Review the release checklist", None)), cx).and_then(|op| op.created)
        else {
            return;
        };
        self.task_op(Op::Create(new("Check the migration notes", Some(id))), cx);
        if let Some(repo) = repo {
            let thread = ThreadRef { repo, id: "screenshot-task-thread".into() };
            self.task_op(Op::Attach { id, thread, executing: false }, cx);
        }
        self.board.showing = Showing::Tickets;
        self.board.view_mut().edit(&QuickEdit::Apply("all".into()));
        if scene == "list-menu" {
            self.board.view_mut().set_layout(Layout::List);
        }
        self.select_task(id, window, cx);
        let timer = cx.background_executor().timer(std::time::Duration::from_millis(500));
        cx.spawn_in(window, async move |this, cx| {
            timer.await;
            let _ = this.update_in(cx, |_, window, cx| {
                window.defer(cx, move |window, cx| {
                    window.dispatch_keystroke(gpui::Keystroke::parse(keys).expect("screenshot shortcut"), cx);
                });
            });
        })
        .detach();
    }

    /// Fixtures for the filter screenshots (`AR_TEST_TASK_FILTERS`): `menu`
    /// opens the board's filter menu, `submenu` its Assignee submenu searched
    /// for "n", `chips` sets filters on both lists with a quick filter applied.
    #[cfg(debug_assertions)]
    pub(super) fn test_task_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(scene) = std::env::var("AR_TEST_TASK_FILTERS") else { return };
        let repo = self.workspace.active().map(Path::to_path_buf);
        let claude =
            ar_tasks::AgentSpec { kind: ar_agents::AgentKind::Claude, model: Some("opus".into()), effort: None };
        let codex = ar_tasks::AgentSpec { kind: ar_agents::AgentKind::Codex, model: None, effort: None };
        let bot = Assignee::Bot { id: "nightly".into() };
        let fixtures = [
            ("Write the export guide", Assignee::operator(), None, Priority::High, Status::ToDo),
            ("Review the sync rewrite", Assignee::operator(), None, Priority::Urgent, Status::ToDo),
            ("Fix the flaky watcher test", bot.clone(), Some(claude.clone()), Priority::Urgent, Status::InDevelopment),
            ("Port the theme loader", bot.clone(), Some(claude), Priority::Normal, Status::InReview),
            ("Speed up the diff view", bot.clone(), Some(codex), Priority::High, Status::ToDo),
            ("Nightly dependency report", bot.clone(), None, Priority::Low, Status::Done),
            ("Triage new issues", bot, None, Priority::Normal, Status::Backlog),
            ("Plan the 2.0 release", Assignee::Unassigned, None, Priority::Normal, Status::Backlog),
        ];
        for (title, assignee, agent, priority, status) in fixtures {
            let new = NewTask {
                title: title.into(),
                repo: repo.clone(),
                assignee,
                agent,
                priority,
                ready: true,
                ..NewTask::default()
            };
            if let Some(id) = self.task_op(Op::Create(new), cx).and_then(|applied| applied.created) {
                self.task_op(Op::SetStatus { id, status, comment: None }, cx);
            }
        }
        self.show_ticket_board(cx);
        self.board.view_mut().edit(&QuickEdit::Apply("all".into()));
        self.board.view_mut().set_layout(Layout::List);
        self.board.view_mut().page.select(None);
        let mut board = FilterSet::default();
        board.toggle("assignee", "me");
        board.toggle("assignee", "agents");
        board.set("created", Some("7d"));
        board.toggle("status", "done");
        board.negate("status");
        *self.board.view_mut().view_edits_mut() = board;
        if scene == "chips" {
            let mut urgent = FilterSet::default();
            urgent.toggle("priority", "urgent");
            // Pinned once: the fixture runs again on each start.
            let pinned = self.board.view().items().iter().any(|item| item.name == "Urgent" && item.filters == urgent);
            if !pinned {
                let view = self.board.view_mut();
                quick::pin(
                    &mut view.quick,
                    &view.scope.default_views(),
                    "Urgent".into(),
                    urgent,
                    (Layout::List, Grouping::Status),
                );
            }
            self.board.view_mut().edit(&QuickEdit::Apply("waiting".into()));
            return;
        }
        let Some(menu) = self.board.view().filter_menu.clone() else { return };
        let submenu = scene == "submenu";
        window.defer(cx, move |window, cx| {
            menu.update(cx, |menu, cx| menu.show(window, cx));
            if submenu {
                window.defer(cx, move |window, cx| {
                    menu.update(cx, |menu, cx| menu.open_field("assignee", "n", window, cx));
                });
            }
        });
    }

    /// The Recently deleted view, with a task deleted with its subtasks and
    /// two deleted alone.
    #[cfg(debug_assertions)]
    fn test_deleted_tasks(&mut self, cx: &mut Context<Self>) {
        let repo = self.workspace.active().map(Path::to_path_buf);
        let mut make = |this: &mut Self, title: &str, parent| {
            let new = NewTask { title: title.into(), repo: repo.clone(), parent, ready: true, ..NewTask::default() };
            this.task_op(Op::Create(new), cx).and_then(|applied| applied.created)
        };
        let Some(release) = make(self, "Prepare the 2.0 release", None) else { return };
        let notes = make(self, "Write the release notes", Some(release));
        make(self, "Check the migration guide", notes);
        make(self, "Tag the release", Some(release));
        let duplicate = make(self, "Fix the flaky sync test", None);
        let spike = make(self, "Try a second theme", None);
        for (id, with_subtasks) in [(spike, false), (duplicate, false), (Some(release), true)] {
            if let Some(id) = id {
                self.task_op(Op::Delete { id, with_subtasks }, cx);
            }
        }
        self.show_ticket_board(cx);
        self.show_deleted(cx);
    }

    /// Moves a card to another column. Blocking it asks someone first: its
    /// comment box opens with `@` ready.
    pub(super) fn move_task(&mut self, id: TaskId, status: Status, window: &mut Window, cx: &mut Context<Self>) {
        if self.tasks.tasks().get(id).is_some_and(|task| task.status == status) {
            return;
        }
        if status == Status::Blocked {
            self.start_blocking(id, window, cx);
            return;
        }
        self.task_op(Op::SetStatus { id, status, comment: None }, cx);
    }

    /// The row above a project's tickets: its page's tabs, and the view's buttons on the right.
    fn render_project_tabs(&self, id: ProjectId, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .flex_none()
            .h_11()
            .px_4()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .id("view-tabs")
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .overflow_x_scroll()
                    .children(self.project_tabs(id, cx)),
            )
            .children(self.view_buttons(cx))
            .into_any_element()
    }

    /// The buttons of the view shown: the filter (marked while the view's filters were changed),
    /// how the view is laid out, and for all tickets more options.
    fn view_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut buttons = Vec::new();
        if self.board.showing != Showing::Deleted {
            let edited = !self.board.view().view_edits().is_empty();
            let mark = cx.theme().primary;
            buttons.extend(self.board.view().filter_menu.as_ref().map(|menu| {
                // Linear's mark for a view whose filters were changed.
                div()
                    .flex_none()
                    .relative()
                    .child(filter_button("filter-tasks", menu, edited, gpui::Anchor::TopRight, cx))
                    .when(edited, |button| {
                        button.child(
                            div()
                                .id("filter-modified")
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(6.))
                                .rounded_full()
                                .bg(mark),
                        )
                    })
                    .into_any_element()
            }));
            buttons.push(self.render_display_menu(cx).into_any_element());
        }
        // A project has no deleted list.
        if self.board.view().scope == TicketScope::All {
            let view = cx.weak_entity();
            let more = Button::new("tasks-more")
                .icon(icon(IconName::Ellipsis, IconSize::Md))
                .ghost()
                .small()
                .tooltip("More options")
                .accessibility_label("More options")
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                    let view = view.clone();
                    menu.item(
                        PopupMenuItem::new("Recently deleted").icon(icon(IconName::Trash, IconSize::Sm)).on_click(
                            move |_, _, cx| {
                                let _ = view.update(cx, WorkspaceView::show_deleted);
                            },
                        ),
                    )
                });
            buttons.push(more.into_any_element());
        }
        buttons
    }

    /// How the view shown lays tickets out: as a board or a list, and what they're grouped by.
    fn render_display_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shown = self.board.view();
        let (scope, view, layout, grouping) = (shown.scope, shown.active().id, shown.layout(), shown.grouping());
        let editor = cx.weak_entity();
        Button::new("display-options")
            .icon(icon(IconName::SlidersHorizontal, IconSize::Md))
            .ghost()
            .small()
            .tooltip("Display options")
            .accessibility_label("Display options")
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |mut menu, _, _| {
                let item = |label: &'static str, checked, edit: QuickEdit| {
                    let editor = editor.clone();
                    PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                        let _ = editor.update(cx, |this, cx| this.edit_quick(scope, &edit, cx));
                    })
                };
                for (label, pick) in [("Board", Layout::Board), ("List", Layout::List)] {
                    menu = menu.item(item(label, layout == pick, QuickEdit::SetLayout(view.clone(), pick)));
                }
                menu = menu.separator().label("Group by");
                for (label, pick) in [
                    ("Status", Grouping::Status),
                    ("Project", Grouping::Project),
                    ("Assignee", Grouping::Assignee),
                    ("Priority", Grouping::Priority),
                    ("Milestone", Grouping::Milestone),
                ] {
                    if scope.groups_by(pick) {
                        menu = menu.item(item(label, grouping == pick, QuickEdit::SetGrouping(view.clone(), pick)));
                    }
                }
                menu
            })
    }

    /// The groups of the view shown, as the board's columns and the list's headings.
    fn groups(&self, tasks: &[Task]) -> Vec<Group> {
        let view = self.board.view();
        let cancelled = shows_cancelled(&view.filters());
        let order = match view.layout() {
            Layout::Board => Status::ALL,
            Layout::List => LIST_GROUPS,
        };
        let statuses: Vec<Status> =
            order.into_iter().filter(|status| *status != Status::Cancelled || cancelled).collect();
        let milestones: Vec<_> = match view.scope {
            TicketScope::All => Vec::new(),
            TicketScope::Project(id) => self.tasks.milestones(id).map(|milestone| milestone.id).collect(),
        };
        let known =
            grouping::Known { statuses: &statuses, milestones: &milestones, name: &|group| self.group_name(group) };
        grouping::groups(view.grouping(), tasks, &known)
    }

    fn group_name(&self, group: &Group) -> String {
        match group {
            Group::Status(status) => status.label().to_owned(),
            Group::Priority(priority) => priority_label(*priority).to_owned(),
            Group::Assignee(assignee) => self.assignee_name(assignee),
            Group::Project(None) => "No project".to_owned(),
            Group::Project(Some(id)) => {
                self.tasks.project(*id).map_or_else(|| id.key(), |project| project.name.clone())
            }
            Group::Milestone(None) => "No milestone".to_owned(),
            Group::Milestone(Some(id)) => {
                self.tasks.milestone(*id).map_or_else(|| id.key(), |milestone| milestone.name.clone())
            }
        }
    }

    /// The mark beside a group's name.
    fn group_mark(&self, group: &Group, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let plain = |glyph| icon(glyph, IconSize::Sm).text_color(muted).into_any_element();
        match group {
            Group::Status(status) => {
                let (glyph, color) = status_icon(*status, cx);
                icon(glyph, IconSize::Sm).text_color(color).into_any_element()
            }
            Group::Priority(priority) => {
                let (glyph, color) = priority_mark(*priority, cx);
                icon(glyph, IconSize::Sm).text_color(color).into_any_element()
            }
            Group::Assignee(assignee) => self.assignee_avatar(assignee, IconSize::Sm, cx),
            Group::Project(id) => id
                .and_then(|id| self.tasks.project(id))
                .map_or_else(|| plain(IconName::Boxes), |project: &Project| Self::project_mark(project, cx)),
            Group::Milestone(_) => plain(IconName::Milestone),
        }
    }

    /// Moves a ticket dropped on a column into its group.
    fn move_to_group(&mut self, id: TaskId, group: &Group, window: &mut Window, cx: &mut Context<Self>) {
        if let Group::Status(status) = group {
            self.move_task(id, *status, window, cx);
        } else if let Some(op) = self.tasks.tasks().get(id).and_then(|task| group.take(task)) {
            self.task_op(op, cx);
        }
    }

    /// A card's last line: its project's chip and its labels, wrapping where they don't fit.
    fn card_chips(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let project = self.project_chip(task, cx);
        let labels = ar_tasks::labels::of(self.tasks.tasks().labels(), &task.labels);
        if project.is_none() && labels.is_empty() {
            return None;
        }
        let labels = crate::ui::labels::chips(&format!("card-labels-{}", task.id), &labels, 3, cx);
        Some(h_flex().flex_wrap().min_w_0().gap_1().children(project).children(labels).into_any_element())
    }

    /// The project of a ticket, which opens it; not shown inside that project, or under its heading.
    fn project_chip(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.board.view();
        if view.scope != TicketScope::All || view.grouping() == Grouping::Project {
            return None;
        }
        let project = self.tasks.project(task.project?)?;
        let theme = cx.theme().clone();
        let id = project.id;
        Some(
            h_flex()
                .id(SharedString::from(format!("project-chip-{}", task.id)))
                .role(gpui::Role::Link)
                .aria_label(SharedString::from(format!("Open project {}", project.name)))
                .min_w_0()
                .gap_1()
                .px_1p5()
                .h_5()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .text(Text::Xs, cx)
                .text_color(theme.muted_foreground)
                .cursor_pointer()
                .hover(|style| style.text_color(theme.foreground))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.select_project(id, window, cx);
                }))
                .child(icon(IconName::Boxes, IconSize::Sm))
                .child(div().min_w_0().truncate().child(SharedString::from(project.name.clone())))
                .into_any_element(),
        )
    }

    /// The title bar over all tickets: the view's name, its buttons, search and new ticket.
    pub(super) fn render_tasks_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (glyph, name) = match self.board.showing {
            Showing::Deleted => (IconName::Trash, "Recently deleted".into()),
            Showing::Tickets => {
                let view = self.board.view().active();
                (task_filters::view_icon(&view.id), SharedString::from(view.name))
            }
        };
        // The new ticket's page takes the tickets' place.
        let writing = self.board.new_task.as_ref().is_some_and(|form| form.open && form.expanded);
        let buttons = if writing { Vec::new() } else { self.view_buttons(cx) };
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl_4()
            .pr_2()
            .gap_2()
            .text(Text::Sm, cx)
            .child(icon(glyph, IconSize::Md).text_color(theme.muted_foreground))
            .child(
                div()
                    .id("view-title")
                    .role(gpui::Role::Heading)
                    .aria_label(SharedString::from(format!("View {name}")))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
            .children(buttons)
            .child(
                div().w(px(240.)).flex_none().child(
                    Input::new(&self.sidebar_search[&Rail::Tasks])
                        .small()
                        .cleanable(true)
                        .prefix(icon(IconName::Search, IconSize::Sm).text_color(theme.muted_foreground)),
                ),
            )
            .child(
                Button::new("new-task")
                    .icon(icon(IconName::Plus, IconSize::Md))
                    .ghost()
                    .small()
                    .tooltip("New ticket (N)")
                    .accessibility_label("New ticket")
                    .on_click(cx.listener(|this, _, window, cx| this.run(Command::NewTicket, How::Button, window, cx))),
            )
            .into_any_element()
    }

    /// Shows Recently deleted.
    pub(super) fn show_deleted(&mut self, cx: &mut Context<Self>) {
        self.set_showing(Showing::Deleted);
        if let Some(menu) = &self.board.view().filter_menu {
            menu.update(cx, FilterMenu::close);
        }
        cx.notify();
    }

    fn set_showing(&mut self, showing: Showing) {
        self.clear_task_page();
        self.board.showing = showing;
    }

    /// Restores a deleted task, with the subtasks deleted together with it when asked.
    pub(super) fn restore_task(&mut self, id: TaskId, with_subtasks: bool, cx: &mut Context<Self>) {
        self.task_op(Op::Restore { id, with_subtasks }, cx);
        cx.notify();
    }

    /// The deleted tasks, most recent first, each with the subtasks deleted
    /// together with it below it.
    fn render_deleted(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let tasks = self.tasks.tasks();
        let deleted = tasks.deleted();
        let query = self.section_query(Rail::Tasks);
        let together: std::collections::BTreeSet<TaskId> =
            deleted.iter().flat_map(|task| tasks.deleted_subtasks(task.id)).collect();
        let mut rows = Vec::new();
        for task in deleted.iter().filter(|task| !together.contains(&task.id)) {
            // Each subtask under its parent, in order.
            let mut stack = vec![(*task, 0)];
            while let Some((task, depth)) = stack.pop() {
                let subtasks = tasks.deleted_subtasks(task.id);
                if query.is_empty() || Self::task_matches_search(task, &query) {
                    let depth = if query.is_empty() { depth } else { 0 };
                    rows.push(Self::render_deleted_row(task, depth, subtasks.len(), cx));
                }
                let mut children: Vec<_> = subtasks
                    .iter()
                    .filter_map(|id| tasks.get_including_deleted(*id))
                    .filter(|child| child.parent == Some(task.id))
                    .collect();
                children.sort_by_key(|child| std::cmp::Reverse(child.id));
                stack.extend(children.into_iter().map(|child| (child, depth + 1)));
            }
        }
        let empty = rows.is_empty();
        div()
            .id("deleted-tasks")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_4()
                    .gap_0p5()
                    .text(Text::Sm, cx)
                    .when(empty, |this| {
                        this.child(div().p_3().text_color(theme.muted_foreground).child(if query.is_empty() {
                            "No deleted tickets"
                        } else {
                            "No matching tickets"
                        }))
                    })
                    .children(rows),
            )
            .into_any_element()
    }

    /// A deleted task's row: `depth` under the task it was deleted with, and
    /// how many subtasks were deleted with it.
    fn render_deleted_row(task: &Task, depth: usize, subtasks: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = task.id;
        let (glyph, color) = status_icon(task.status, cx);
        #[allow(clippy::cast_precision_loss, reason = "a handful of levels")]
        let indent = px(20. * depth as f32);
        h_flex()
            .id(SharedString::from(format!("deleted-{id}")))
            .px_3()
            .h_9()
            .gap_3()
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(theme.secondary.opacity(0.6)))
            .on_click(cx.listener(move |this, _, window, cx| this.open_task_detail(id, window, cx)))
            .child(
                div()
                    .w(px(KEY_WIDTH))
                    .flex_none()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(ticket_key(task, cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .pl(indent)
                    .child(icon(glyph, IconSize::Sm).text_color(color).flex_none())
                    .child(div().min_w_0().truncate().child(SharedString::from(task.title.clone())))
                    .when(task.idle_for_operator(), |this| this.child(idle_mark(cx))),
            )
            .child(
                div()
                    .w(px(120.))
                    .flex_none()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(task.repo.as_deref().map_or_default(path_name))),
            )
            .child(
                div()
                    .w(px(56.))
                    .flex_none()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(ar_store::threads::relative_time(now(), task.updated))),
            )
            .child(
                h_flex()
                    .w(px(260.))
                    .flex_none()
                    .justify_end()
                    .gap_1()
                    .when(subtasks > 0, |this| {
                        let label = if subtasks == 1 {
                            "Restore with subtask".to_owned()
                        } else {
                            format!("Restore with {subtasks} subtasks")
                        };
                        this.child(
                            Button::new(SharedString::from(format!("restore-all-{id}")))
                                .label(SharedString::from(label))
                                .ghost()
                                .small()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.restore_task(id, true, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("restore-{id}")))
                            .label("Restore")
                            .icon(icon(IconName::ArchiveRestore, IconSize::Sm))
                            .ghost()
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.restore_task(id, false, cx);
                            })),
                    ),
            )
            .context_menu(Self::task_menu(id, true, false, cx.weak_entity()))
            .into_any_element()
    }

    /// The board or the list, with the selected task's detail beside it.
    pub(super) fn render_tasks_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let deleted = self.board.showing == Showing::Deleted;
        let tasks = if deleted { Vec::new() } else { self.shown_tasks(cx) };
        // A task's page, or the new task dialog expanded, takes the board's place.
        let page = self
            .render_new_task_page(cx)
            .or_else(|| self.task_page_open().and_then(|id| self.render_task_page(PageHost::Board, id, window, cx)));
        let chips = if deleted || page.is_some() { None } else { self.render_filter_chips(cx) };
        let tabs = match self.board.view().scope {
            TicketScope::Project(id) if page.is_none() => Some(self.render_project_tabs(id, cx)),
            _ => None,
        };
        let selected_is_shown =
            page.is_none() && tasks.iter().any(|task| self.board.view().page.selected == Some(task.id));
        let body = match (page, self.board.view().layout()) {
            // The tasks from before aren't in: say why rather than show none.
            _ if self.tasks.import_problem().is_some() => self.render_tasks_unimported(cx),
            (Some(page), _) => page,
            _ if deleted => self.render_deleted(cx),
            (None, Layout::Board) => self.render_board(&tasks, cx),
            (None, Layout::List) => self.render_list(&tasks, self.list_width(window, cx), cx),
        };
        // Each scope's own element state, such as the columns' scroll and open menus.
        let body_id = match self.board.view().scope {
            TicketScope::All => SharedString::from("tickets-all"),
            TicketScope::Project(id) => SharedString::from(format!("tickets-{}", id.key())),
        };
        h_flex()
            .when_some(self.board.focus.as_ref().filter(|_| !selected_is_shown), gpui::InteractiveElement::track_focus)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let shift = event.keystroke.modifiers == gpui::Modifiers::shift();
                if !(shift || event.keystroke.modifiers == gpui::Modifiers::default())
                    || event.is_held
                    || window.has_focused_input(cx)
                    || window.has_active_dialog(cx)
                    || this.board.new_task.as_ref().is_some_and(|form| form.open)
                {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let handled = match key {
                    "p" if shift => this.task_page_key("shift-p", window, cx),
                    "m" if shift => this.task_page_key("shift-m", window, cx),
                    _ if shift => false,
                    "delete" if this.board.showing != Showing::Deleted => {
                        this.board.view().page.selected.is_some_and(|id| {
                            this.confirm_task_delete(id, false, window, cx);
                            true
                        })
                    }
                    "n" if this.board.showing != Showing::Deleted => {
                        this.run(Command::NewTicket, How::Shortcut, window, cx);
                        true
                    }
                    _ => this.task_page_key(key, window, cx),
                };
                if handled {
                    cx.stop_propagation();
                }
            }))
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme.background)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .children(tabs)
                    .children(chips.map(|chips| div().px_4().pt_3().child(chips)))
                    .child(v_flex().id(body_id).flex_1().min_w_0().min_h_0().child(body)),
            )
            .into_any_element()
    }

    /// Why the tasks from before the data layer aren't shown, and what to do.
    fn render_tasks_unimported(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let reason = self.tasks.import_problem().unwrap_or_default().to_owned();
        let newer = reason.contains("newer");
        let message = if newer {
            format!(
                "Your tickets were written by a newer Agent Hub build ({reason}). Open the newer build, or roll \
                 back with ~/Applications/AgentHub.previous.AppImage only if you know it's older. Tickets can't \
                 change here until then, so nothing collides with them."
            )
        } else {
            format!(
                "Agent Hub couldn't bring in your tickets ({reason}). They're left as they were; tickets can't \
                 change until they're in. Agent Hub tries again when it starts."
            )
        };
        let path = ar_store::settings::tasks_dir().display().to_string();
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                v_flex()
                    .max_w(px(560.))
                    .gap_3()
                    .p_6()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(icon(IconName::TriangleAlert, IconSize::Lg).text_color(theme.warning))
                            .child(div().text(Text::Lg, cx).text_color(theme.foreground).child(if newer {
                                "Your tickets are from a newer Agent Hub"
                            } else {
                                "Your tickets aren't in"
                            })),
                    )
                    .child(div().text(Text::Sm, cx).text_color(theme.foreground).child(SharedString::from(message)))
                    .child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).child(SharedString::from(path))),
            )
            .into_any_element()
    }

    fn render_board(&self, tasks: &[Task], cx: &mut Context<Self>) -> AnyElement {
        let columns: Vec<AnyElement> = self
            .groups(tasks)
            .into_iter()
            .map(|group| {
                let cards: Vec<&Task> = tasks.iter().filter(|task| group.holds(task)).collect();
                self.render_column(group, &cards, cx)
            })
            .collect();
        // A row, so the columns' row takes their width rather than the board's
        // (the board scrolls as far as its children reach, not theirs).
        let board = h_flex()
            .id("board")
            .size_full()
            .items_stretch()
            .overflow_x_scroll()
            .track_scroll(&self.board.view().board_scroll)
            // No bottom padding: the columns run down to the status bar, and
            // their cards keep the space at the end of their scroll instead.
            .child(h_flex().flex_none().items_start().px_4().pt_4().gap_3().children(columns));
        // The scrollbar beside the board rather than in it, where it would scroll away.
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(board)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(Scrollbar::horizontal(&self.board.view().board_scroll).id("board-scrollbar")),
            )
            .into_any_element()
    }

    fn render_column(&self, group: Group, cards: &[&Task], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let key = group.id();
        let scroll = self.board.view().column_scroll(&key);
        let (mark, name) = (self.group_mark(&group, cx), SharedString::from(self.group_name(&group)));
        let (dropped, added) = (group.clone(), group);
        v_flex()
            .id(SharedString::from(format!("column-{key}")))
            .w(px(COLUMN_WIDTH))
            .flex_none()
            .h_full()
            .gap_2()
            .px_1p5()
            .pt_1p5()
            .rounded(px(CARD_RADIUS + 2.))
            .drag_over::<DraggedTask>(|style, _, _, cx| style.bg(cx.theme().secondary.opacity(0.6)))
            .on_drop(cx.listener(move |this, dragged: &DraggedTask, window, cx| {
                this.move_to_group(dragged.id, &dropped, window, cx);
            }))
            .child(
                h_flex()
                    .id("heading")
                    .role(gpui::Role::Heading)
                    .aria_label(group_heading(&name, cards.len()))
                    .px_1p5()
                    .h_8()
                    .gap_2()
                    .text(Text::Sm, cx)
                    .child(mark)
                    .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(name))
                    .child(
                        div()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(cards.len().to_string())),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(SharedString::from(format!("add-{key}")))
                            .icon(icon(IconName::Plus, IconSize::Sm))
                            .ghost()
                            .small()
                            .tooltip("New ticket")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                ran(Command::NewTicket, How::Button);
                                this.open_new_task_in(&added, window, cx);
                            })),
                    ),
            )
            .child(
                // The scrollbar beside the cards rather than in them, where it would scroll away.
                div()
                    .id(SharedString::from(format!("cards-area-{key}")))
                    // A wheel the cards scrolled by stops here: or the board would take it sideways.
                    .on_scroll({
                        let scroll = scroll.clone();
                        move |event, window, cx| {
                            let delta = event.delta.pixel_delta(window.line_height());
                            if scroll.max_offset().y > px(0.) && delta.y.abs() >= delta.x.abs() {
                                cx.stop_propagation();
                            }
                        }
                    })
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id(SharedString::from(format!("cards-{key}")))
                            .size_full()
                            .gap_2()
                            // Scrolls with the cards, so the last one comes fully into view.
                            .pb_4()
                            .overflow_y_scroll()
                            // A sideways swipe is the board's: not turned into these cards' scroll.
                            .restrict_scroll_to_axis()
                            .track_scroll(&scroll)
                            .children(cards.iter().map(|task| self.render_card(task, cx))),
                    )
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&scroll).id(SharedString::from(format!("cards-scrollbar-{key}"))),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// Marks an open task whose work is paused, quietly: "Paused" (until
    /// when, if it says), who paused it and why in its tooltip. A usage
    /// limit's pause shows the same way.
    pub(super) fn paused_mark(&self, task: &Task, cx: &App) -> Option<AnyElement> {
        let state = self.work_state(task, cx)?;
        let word = state.word(now());
        let WorkState::Paused(Some(pause)) = state else { return None };
        let tip = SharedString::from(pause.label());
        Some(
            h_flex()
                .id(SharedString::from(format!("paused-{}", task.id)))
                .flex_none()
                .gap_1()
                .text(Text::Xs, cx)
                .text_color(cx.theme().muted_foreground)
                .child(icon(IconName::CirclePause, IconSize::Sm))
                .child(word)
                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .into_any_element(),
        )
    }

    fn blockers_mark(&self, id: TaskId, cx: &App) -> Option<AnyElement> {
        let tasks = self.tasks.tasks();
        let blockers = tasks.open_blockers(id);
        if blockers.is_empty() {
            return None;
        }
        let names: Vec<_> = blockers
            .into_iter()
            .filter_map(|by| tasks.get(by))
            .map(|task| format!("{} · {}", task.key(), task.title))
            .collect();
        let tip = SharedString::from(format!("Waits for: {}", names.join(", ")));
        Some(
            div()
                .id("open-blockers")
                .flex_none()
                .child(icon(IconName::OctagonPause, IconSize::Sm).text_color(cx.theme().danger))
                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .into_any_element(),
        )
    }

    fn render_card(&self, task: &Task, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = task.id;
        let selected = self.board.view().page.selected == Some(id);
        let (done, total) = self.tasks.tasks().progress(id);
        let working = self.work_state(task, cx).filter(|state| state.standing() == Standing::Running);
        let review = self.tasks.tasks().open_review_of(id).cloned();
        let dragged = DraggedTask { id, title: SharedString::from(task.title.clone()) };
        v_flex()
            .id(SharedString::from(format!("card-{id}")))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(format!("{} {}", task.key(), task.title)))
            .when_some(self.board.focus.as_ref().filter(|_| selected), gpui::InteractiveElement::track_focus)
            .gap_1p5()
            .px_3()
            .py_2p5()
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(if selected { theme.ring } else { theme.border })
            .bg(theme.secondary.opacity(0.55))
            .cursor_pointer()
            .hover(|style| style.bg(theme.secondary))
            .when(self.hosted_edit_reason(task, cx).is_none(), |card| {
                card.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open_task_detail(id, window, cx)))
            .text(Text::Sm, cx)
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    // Level with the title's first line.
                    .children(self.status_beside(task, cx).map(|mark| div().mt_1().flex_none().child(mark)))
                    .child(div().flex_1().min_w_0().child(SharedString::from(task.title.clone())))
                    .children(working.map(|state| {
                        // The orb of what it's at; a retry's own mark.
                        self.work_mark(format!("card-orb-{id}"), &state, IconSize::Sm, cx).0
                    }))
                    .when_some(task.agent.as_ref(), |this, spec| {
                        let (mark, _) = self.catalog.read(cx).face(spec.kind, spec.model.as_deref());
                        this.child(mark.size(IconSize::Sm.px()))
                    })
                    .children(
                        assignee_mark(&task.handler(), task.repo.as_deref(), cx)
                            .map(|mark| div().flex_none().text_color(theme.muted_foreground).child(mark)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(ticket_key(task, cx))
                    .when_some(review, |this, review| this.child(review_mark(&review, cx)))
                    .when(task.idle_for_operator(), |this| this.child(idle_mark(cx)))
                    .children(self.paused_mark(task, cx))
                    .children(
                        priority_icon(task.priority, cx)
                            .map(|(glyph, color)| icon(glyph, IconSize::Sm).text_color(color)),
                    )
                    .children(self.blockers_mark(id, cx))
                    .children(self.waiting_mark(task, cx))
                    .when(total > 0, |this| {
                        this.child(
                            h_flex()
                                .gap_1()
                                .child(icon(IconName::ListChecks, IconSize::Sm))
                                .child(SharedString::from(format!("{done}/{total}"))),
                        )
                    })
                    .when(task.handler() != Assignee::Unassigned, |this| {
                        this.child(div().min_w_0().truncate().child(self.assignment_label(task, cx)))
                    })
                    .child(div().flex_1())
                    .children(
                        task.repo.as_deref().map(|repo| div().truncate().child(SharedString::from(path_name(repo)))),
                    ),
            )
            .children(self.card_chips(task, cx))
            .context_menu(Self::task_menu(id, false, false, cx.weak_entity()))
            .into_any_element()
    }

    /// A ticket's status, where the columns or headings don't say it.
    fn status_beside(&self, task: &Task, cx: &App) -> Option<AnyElement> {
        (self.board.view().grouping() != Grouping::Status).then(|| {
            let (glyph, color) = status_icon(task.status, cx);
            icon(glyph, IconSize::Sm).text_color(color).flex_none().into_any_element()
        })
    }

    /// How wide the list is: the main area, less a project's properties beside it.
    fn list_width(&self, window: &Window, cx: &App) -> Pixels {
        let available = workspace_width(window, cx);
        let beside = self.board.view().scope != TicketScope::All && pane_visible(Pane::ProjectProperties);
        if beside { available - project_properties(window, cx).width } else { available }
    }

    fn render_list(&self, tasks: &[Task], width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let view = self.board.view();
        let projects =
            view.scope == TicketScope::All && view.grouping() != Grouping::Project && !self.tasks.projects().is_empty();
        let columns = if view.active().id == task_filters::TRIAGE {
            ListColumns::to_decide(width, projects)
        } else {
            ListColumns::for_width(width, projects)
        };
        let theme = cx.theme().clone();
        let groups: Vec<AnyElement> = self
            .groups(tasks)
            .into_iter()
            .filter_map(|group| {
                let rows: Vec<&Task> = tasks.iter().filter(|task| group.holds(task)).collect();
                if rows.is_empty() {
                    return None;
                }
                let name = SharedString::from(self.group_name(&group));
                Some(
                    v_flex()
                        .child(
                            h_flex()
                                .id(SharedString::from(format!("heading-{}", group.id())))
                                .role(gpui::Role::Heading)
                                .aria_label(group_heading(&name, rows.len()))
                                .px_3()
                                .h_8()
                                .gap_2()
                                .child(self.group_mark(&group, cx))
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                                .child(
                                    div()
                                        .text(Text::Xs, cx)
                                        .text_color(theme.muted_foreground)
                                        .child(SharedString::from(rows.len().to_string())),
                                ),
                        )
                        .children(rows.into_iter().map(|task| self.render_list_row(task, columns, cx)))
                        .into_any_element(),
                )
            })
            .collect();
        let empty = groups.is_empty();
        // Nothing hides a ticket there: say what comes in.
        let all_decided = view.active().id == task_filters::TRIAGE
            && view.view_edits().is_empty()
            && self.section_query(Rail::Tasks).is_empty();
        let none = if all_decided {
            "Nothing to decide on. Tickets in Linear's Triage come in here, and those agents and bots file for nobody."
        } else {
            "No tickets"
        };
        div()
            .id("task-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.board.view().list_scroll)
            .vertical_scrollbar(&self.board.view().list_scroll)
            .child(
                v_flex()
                    .p_4()
                    .gap_4()
                    .text(Text::Sm, cx)
                    .when(empty, |this| this.child(div().p_3().text_color(theme.muted_foreground).child(none)))
                    .children(groups),
            )
            .into_any_element()
    }

    /// A list row's assignee: their face and name, or the face alone in a narrow list, with the
    /// name in its tooltip.
    fn list_assignee(&self, task: &Task, named: bool, cx: &mut Context<Self>) -> AnyElement {
        let label = SharedString::from(self.assignment_label(task, cx));
        h_flex()
            .id("assignee")
            .w(px(if named { ASSIGNEE_WIDTH } else { PRIORITY_WIDTH }))
            .flex_none()
            .gap_1p5()
            .text_color(cx.theme().muted_foreground)
            .children(assignee_mark(&task.handler(), task.repo.as_deref(), cx))
            .map(|cell| {
                if named {
                    cell.child(div().min_w_0().truncate().child(label))
                } else {
                    cell.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                    })
                }
            })
            .into_any_element()
    }

    /// A Triage row's assignee, picked in place.
    fn triage_assignee(&self, task: &Task, named: bool, cx: &mut Context<Self>) -> AnyElement {
        let handler = task.handler();
        let mark = self.assignee_avatar(&handler, IconSize::Md, cx);
        let content = if named {
            let label = if handler == Assignee::Unassigned { "Assign".into() } else { self.assignee_name(&handler) };
            Self::chip_content(mark, label, handler == Assignee::Unassigned, cx)
        } else {
            mark
        };
        h_flex()
            .id(SharedString::from(format!("assign-{}", task.id)))
            .w(px(if named { ASSIGN_WIDTH } else { ASSIGN_FACE_WIDTH }))
            .flex_none()
            .overflow_hidden()
            // The row under it opens the ticket.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(self.property_chip(Field::Assignee, Target::Task(task.id), content, false, cx))
            .into_any_element()
    }

    /// What decides on a ticket in Triage, on its row: accept it to Backlog or To do, or cancel it.
    fn triage_buttons(&self, task: &Task, cx: &mut Context<Self>) -> AnyElement {
        let (id, key) = (task.id, task.key());
        let refused = self.hosted_edit_reason(task, cx);
        let button = |element: &str, glyph, tooltip: &'static str, name: String, status, cx: &mut Context<Self>| {
            Button::new(SharedString::from(format!("{element}-{id}")))
                .icon(icon(glyph, IconSize::Sm))
                .ghost()
                .small()
                .size(px(DECIDE_SIZE))
                .p_0()
                .disabled(refused.is_some())
                .tooltip(refused.clone().unwrap_or_else(|| tooltip.into()))
                .accessibility_label(SharedString::from(name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.decide(id, status, cx);
                }))
        };
        h_flex()
            .id(SharedString::from(format!("decide-{id}")))
            .flex_none()
            .gap_1()
            // A click beside them, or on one that's off, doesn't open the ticket.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(button(
                "accept",
                IconName::Check,
                "Accept to Backlog",
                format!("Accept {key} to Backlog"),
                Status::Backlog,
                cx,
            ))
            .child(button(
                "accept-to-do",
                IconName::Circle,
                "Accept to To do",
                format!("Accept {key} to To do"),
                Status::ToDo,
                cx,
            ))
            .child(button("cancel", IconName::X, "Cancel", format!("Cancel {key}"), Status::Cancelled, cx))
            .into_any_element()
    }

    /// Decides on ticket `id` in Triage, and says so: its row goes.
    fn decide(&mut self, id: TaskId, status: Status, cx: &mut Context<Self>) {
        struct Decided;
        let Some(key) = self.tasks.tasks().get(id).map(Task::key) else { return };
        if self.task_op(Op::SetStatus { id, status, comment: None }, cx).is_none() {
            return;
        }
        let said = match status {
            Status::Cancelled => format!("Cancelled {key}"),
            Status::ToDo => format!("Accepted {key} to To do"),
            _ => format!("Accepted {key}"),
        };
        // One at a time and out of the way: at the top right it would cover the next row's buttons.
        let note = gpui_component::notification::Notification::success(said)
            .id::<Decided>()
            .placement(gpui::Anchor::BottomRight);
        super::notifications::toast(note, cx);
    }

    fn render_list_row(&self, task: &Task, columns: ListColumns, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = task.id;
        let selected = self.board.view().page.selected == Some(id);
        let review = self.tasks.tasks().open_review_of(id).cloned();
        // Named where the title keeps its room beside them, else their dots.
        let labels = ar_tasks::labels::of(self.tasks.tasks().labels(), &task.labels);
        let labels = (!labels.is_empty()).then(|| {
            let id = format!("row-labels-{id}");
            if columns.label_names {
                h_flex().flex_none().gap_1().children(crate::ui::labels::chips(&id, &labels, 2, cx)).into_any_element()
            } else {
                crate::ui::labels::dots(id, &labels, cx)
            }
        });
        h_flex()
            .id(SharedString::from(format!("row-{id}")))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(format!("{} {}", task.key(), task.title)))
            .when_some(self.board.focus.as_ref().filter(|_| selected), gpui::InteractiveElement::track_focus)
            .px_3()
            .h_9()
            .gap_3()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |this| this.bg(theme.secondary))
            .hover(|style| style.bg(theme.secondary.opacity(0.6)))
            .on_click(cx.listener(move |this, _, window, cx| this.open_task_detail(id, window, cx)))
            .child(
                div()
                    .w(px(KEY_WIDTH))
                    .flex_none()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(ticket_key(task, cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .children(self.status_beside(task, cx))
                    .child(div().min_w_0().truncate().child(SharedString::from(task.title.clone())))
                    .when_some(review, |this, review| this.child(review_mark(&review, cx)))
                    .when(task.idle_for_operator(), |this| this.child(idle_mark(cx)))
                    .children(self.paused_mark(task, cx))
                    .children(self.blockers_mark(id, cx))
                    .children(self.waiting_mark(task, cx))
                    // Level with each other down the list, at the title's far end.
                    .children(labels.map(|labels| h_flex().flex_1().justify_end().child(labels))),
            )
            .when(columns.project, |row| {
                row.child(h_flex().w(px(PROJECT_WIDTH)).flex_none().children(self.project_chip(task, cx)))
            })
            .child(if columns.decide {
                self.triage_assignee(task, columns.assignee_name, cx)
            } else {
                self.list_assignee(task, columns.assignee_name, cx)
            })
            .when(columns.repo, |row| {
                row.child(
                    div()
                        .w(px(REPO_WIDTH))
                        .flex_none()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(task.repo.as_deref().map_or_default(path_name))),
                )
            })
            .child(div().w(px(PRIORITY_WIDTH)).flex_none().children(
                priority_icon(task.priority, cx).map(|(glyph, color)| icon(glyph, IconSize::Sm).text_color(color)),
            ))
            .when(columns.updated, |row| {
                row.child(
                    div()
                        .w(px(UPDATED_WIDTH))
                        .flex_none()
                        .text(Text::Xs, cx)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(ar_store::threads::relative_time(now(), task.updated))),
                )
            })
            .when(columns.decide, |row| row.child(self.triage_buttons(task, cx)))
            .context_menu(Self::task_menu(id, false, false, cx.weak_entity()))
            .into_any_element()
    }
}

impl WorkspaceView {
    /// The task `thread` works on: the one it executes, else the first it's attached to;
    /// and how many more it's attached to.
    pub(super) fn thread_task(&self, thread: &ThreadRef) -> Option<(Task, usize)> {
        let tasks = self.tasks.tasks();
        let attached: Vec<Task> = tasks.attached_to(thread).cloned().collect();
        match tasks.executed_by(thread).or_else(|| tasks.planned_by(thread)) {
            Some(task) => Some((task.clone(), attached.iter().filter(|other| other.id != task.id).count())),
            None => attached.first().map(|task| (task.clone(), attached.len() - 1)),
        }
    }

    /// The chip of the task the thread of `runner` works on, for its header:
    /// the task's status and "t42 Title"; a click opens the task.
    pub(super) fn render_task_chip(
        &self,
        runner: &Entity<crate::runner::ThreadRunner>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let thread = {
            let runner = runner.read(cx);
            ThreadRef { repo: runner.cwd().to_path_buf(), id: runner.id().to_owned() }
        };
        let theme = cx.theme().clone();
        let (task, more) = self.thread_task(&thread)?;
        let (glyph, color) = status_icon(task.status, cx);
        let id = task.id;
        Some(
            h_flex()
                .id("task-chip")
                .flex_none()
                .max_w(px(240.))
                .gap_1p5()
                .px_2()
                .h_7()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .hover(|style| style.bg(theme.secondary))
                .on_click(cx.listener(move |this, _, window, cx| this.select_task(id, window, cx)))
                .child(icon(glyph, IconSize::Sm).text_color(color))
                .child(div().text(Text::Xs, cx).child(ticket_key(&task, cx)))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.foreground)
                        .child(SharedString::from(task.title.clone())),
                )
                .when(more > 0, |this| {
                    this.child(div().text(Text::Xs, cx).child(SharedString::from(format!("+{more}"))))
                })
                .into_any_element(),
        )
    }
}

/// What a column's or list group's heading says to screen readers.
fn group_heading(name: &str, count: usize) -> SharedString {
    format!("Group {name}, {count}").into()
}

/// The width of the key column of a list row: a hosted ticket's mark and key (`WW-9514`) fit.
const KEY_WIDTH: f32 = 76.;
const ASSIGNEE_WIDTH: f32 = 180.;
const REPO_WIDTH: f32 = 120.;
const PROJECT_WIDTH: f32 = 140.;
const PRIORITY_WIDTH: f32 = 20.;
const UPDATED_WIDTH: f32 = 56.;
/// What a list row's title and its marks keep before another column gives way.
const TITLE_WIDTH: f32 = 320.;
/// The assignee as a chip to pick one, and their face alone.
const ASSIGN_WIDTH: f32 = 140.;
const ASSIGN_FACE_WIDTH: f32 = 44.;
const DECIDE_SIZE: f32 = 28.;
/// Two label chips and the count of the rest.
const LABELS_WIDTH: f32 = 320.;

/// Which of a list row's columns there's room for beside the title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ListColumns {
    repo: bool,
    /// The project's chip.
    project: bool,
    /// The assignee's name beside their face.
    assignee_name: bool,
    updated: bool,
    /// Labels by name rather than as dots.
    label_names: bool,
    /// Triage's: the assignee picked in place, and the buttons that decide on a ticket.
    decide: bool,
}

impl ListColumns {
    /// The columns of a list `width` wide, with one for projects where `project` has them: the
    /// repo goes first, then the assignee's name, then the project, then when the ticket changed.
    fn for_width(width: Pixels, project: bool) -> Self {
        let full = Self::full(project);
        let no_repo = Self { repo: false, ..full };
        let no_name = Self { assignee_name: false, ..no_repo };
        let no_project = Self { project: false, ..no_name };
        let least = Self { updated: false, ..no_project };
        Self::widest([full, no_repo, no_name, no_project, least], width)
    }

    /// The columns of Triage's list: when a ticket changed and its repo go first, since the
    /// assignee is picked there.
    fn to_decide(width: Pixels, project: bool) -> Self {
        let full = Self { decide: true, ..Self::full(project) };
        let no_updated = Self { updated: false, ..full };
        let no_repo = Self { repo: false, ..no_updated };
        let no_name = Self { assignee_name: false, ..no_repo };
        let least = Self { project: false, ..no_name };
        Self::widest([full, no_updated, no_repo, no_name, least], width)
    }

    fn full(project: bool) -> Self {
        Self { repo: true, project, assignee_name: true, updated: true, label_names: false, decide: false }
    }

    /// The first of `choices` that leaves the title its room, or the last.
    fn widest(choices: [Self; 5], width: Pixels) -> Self {
        let fits = |columns: &Self| px(columns.taken() + TITLE_WIDTH) <= width;
        let chosen = choices.into_iter().find(fits).unwrap_or(choices[4]);
        Self { label_names: px(chosen.taken() + TITLE_WIDTH + LABELS_WIDTH) <= width, ..chosen }
    }

    /// The width of a row but for its title: the key, these columns, the gaps and the padding.
    fn taken(self) -> f32 {
        let assignee = match (self.assignee_name, self.decide) {
            (true, false) => ASSIGNEE_WIDTH,
            (true, true) => ASSIGN_WIDTH,
            (false, true) => ASSIGN_FACE_WIDTH,
            (false, false) => PRIORITY_WIDTH,
        };
        let columns = [
            Some(KEY_WIDTH),
            self.project.then_some(PROJECT_WIDTH),
            Some(assignee),
            self.repo.then_some(REPO_WIDTH),
            Some(PRIORITY_WIDTH),
            self.updated.then_some(UPDATED_WIDTH),
            // Three buttons, 4px apart.
            self.decide.then_some(3. * DECIDE_SIZE + 8.),
        ];
        // The list's and the row's padding, and a gap after each column.
        columns.into_iter().flatten().map(|width| width + 12.).sum::<f32>() + 56.
    }
}

/// Marks a ticket with its open review `review`: the review's state as its
/// icon and its id, which open the review. Only one that waits on the
/// operator stands out; one whose author is at work on requested changes is
/// quiet. The state's words are in the tooltip.
fn review_mark(review: &PullRequest, cx: &mut Context<WorkspaceView>) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let color = if review.awaits_operator() { theme.primary } else { theme.muted_foreground };
    let (glyph, glyph_color) = crate::ui::pull_request::state_icon(review, cx);
    let words = crate::ui::pull_request::state_words(review);
    let key = review.key();
    let review = review.id;
    let label = SharedString::from(format!("Pull request {key} · {words} · Open the pull request"));
    h_flex()
        .id(SharedString::from(format!("review-mark-{review}")))
        .role(gpui::Role::Link)
        .aria_label(label.clone())
        .flex_none()
        .gap_1()
        .px_1()
        .rounded_sm()
        .text(Text::Xs, cx)
        .text_color(color)
        .hover(|style| style.bg(color.opacity(0.14)))
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx))
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.open_review(review, window, cx);
        }))
        .child(icon(glyph, IconSize::Sm).text_color(glyph_color))
        .child(SharedString::from(key))
}

/// Marks a task whose agent stopped without completing it.
pub(super) fn idle_mark(cx: &App) -> impl IntoElement + use<> {
    h_flex()
        .flex_none()
        .gap_1()
        .text(Text::Xs, cx)
        .text_color(cx.theme().warning)
        .child(icon(IconName::CirclePause, IconSize::Sm))
        .child("Agent idle")
}

/// Keeps the comment being written on task `id`, until it's sent or emptied.
pub(super) fn keep_comment(id: TaskId, text: &str) {
    places::store().update(|state| {
        if text.trim().is_empty() {
            state.board_drafts.comments.remove(&id.0);
        } else {
            state.board_drafts.comments.insert(id.0, text.to_owned());
        }
    });
}

impl WorkspaceView {
    /// The host of the page showing ticket `id`: the main area's, else the first beside a chat.
    pub(super) fn host_showing(&self, id: TaskId) -> PageHost {
        if self.board.view().page.selected == Some(id) {
            return PageHost::Board;
        }
        self.side_pages
            .iter()
            .find(|(_, side)| side.page.selected == Some(id))
            .map_or(PageHost::Board, |(chat, _)| PageHost::Side(*chat))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrow_list_gives_up_columns_before_the_title() {
        let columns = |width| {
            let found = ListColumns::for_width(px(width), false);
            (found.repo, found.assignee_name, found.updated)
        };
        assert_eq!(columns(1200.), (true, true, true));
        assert_eq!(columns(800.), (false, true, true));
        assert_eq!(columns(640.), (false, false, true));
        assert_eq!(columns(520.), (false, false, false));
        // The project's chip outlasts the repo and the assignee's name.
        let with = |width| {
            let found = ListColumns::for_width(px(width), true);
            (found.repo, found.assignee_name, found.project, found.updated)
        };
        assert_eq!(with(1200.), (true, true, true, true));
        assert_eq!(with(800.), (false, false, true, true));
        assert_eq!(with(640.), (false, false, false, true));
        // Triage's keeps the assignee's name to pick longest, and its buttons always.
        let decide = |width| {
            let found = ListColumns::to_decide(px(width), true);
            assert!(found.decide);
            (found.updated, found.repo, found.assignee_name, found.project)
        };
        assert_eq!(decide(1200.), (true, true, true, true));
        assert_eq!(decide(1100.), (false, true, true, true));
        assert_eq!(decide(926.), (false, false, true, true));
        assert_eq!(decide(850.), (false, false, false, true));
        assert_eq!(decide(640.), (false, false, false, false));
        for width in [640., 800., 1200.] {
            for project in [false, true] {
                assert!(width - ListColumns::for_width(px(width), project).taken() >= TITLE_WIDTH);
            }
        }
    }
}
