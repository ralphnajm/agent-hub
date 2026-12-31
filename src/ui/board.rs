//! The Tasks side of the app: the rail's switch between threads and tasks,
//! and the tickets view shown (`tickets_view.rs`): the board (or list) of the view picked in the
//! sidebar (`tickets_sidebar.rs`). A ticket opens over it (`task_detail.rs`).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::InputState;
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::scroll::{ScrollableElement as _, Scrollbar};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use super::empty::empty_state;
use super::filter::chips::{OnEdit, chips};
use super::filter::menu::{FilterMenu, MenuData, Source, filter_button};
use super::filter::quick::{self, QuickEdit};
use super::filter::{Clock, Edit, FilterSet, ViewGrouping as Grouping};
use super::grouping::{self, Group};
use super::parts::{Selectable as _, drop_ring, heading_button};
use super::projects_page::project_properties;
use super::resize_handle::{pane_visible, workspace_width};
use super::sidebar::path_name;
use super::task_filters::{self, Facts, Known, ThreadFacts, shows_cancelled};
use super::task_picker::{Field, Target, priority_label, priority_mark};
use super::tickets_view::{TicketScope, TicketsView};
use super::trail;
use super::work_state::{Standing, WorkState};
use super::workspace::WorkspaceView;
use crate::app_usage::ran;
use crate::clock::now;
use crate::ui::host_mark::{host_mark, ticket_key};
use crate::ui::icons::{IconName, icon};
use crate::ui::outcomes::{Outcome, say};
use crate::ui::places;
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Text, Type, space};
use ar_data::app_usage::{Command, How};
use ar_store::threads::ThreadState;
use ar_store::ui_state::Pane;
use ar_tasks::{
    Assignee, NewTask, Op, Priority, Project, ProjectId, PullRequest, Role, Status, Task, TaskId, ThreadRef,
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
/// How wide a card is, and the heading over it.
const CARD_WIDTH: Pixels = px(260.);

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

/// A ticket page's state, kept while it's in a path (`pages.rs`).
#[derive(Default)]
pub struct TaskPage {
    /// Where its work stands, over its properties, its changes and its checks; none on a deleted ticket.
    pub panel: Option<Entity<super::work_panel::WorkPanel>>,
    /// The folder of that work, as it was last looked for.
    pub work_folder: Option<std::path::PathBuf>,
    /// Its comment box; none on a deleted ticket.
    pub comment: Option<Entity<gpui_component::input::TextareaState>>,
    /// The replies being written, by the comment they answer (its number in the ticket's history).
    pub replies: BTreeMap<u64, Entity<gpui_component::input::TextareaState>>,
    /// Whether a mouse button is down on the page, and the empty reply it left, whose box closes with the
    /// button's release: closed before, what's below would move from under the click.
    pub pressed: bool,
    pub left_reply: Option<u64>,
    pub comment_edit: Option<(u64, Entity<gpui_component::input::TextareaState>)>,
    /// The ticket's title and description, while being edited in place.
    pub title: Option<Entity<InputState>>,
    pub purpose: Option<Entity<gpui_component::input::TextareaState>>,
    /// Where the task page is scrolled to, and what holds the reader's place or goes to a comment.
    pub page_scroll: gpui::ScrollHandle,
    pub keep: super::keep_place::KeepPlace,
    /// The box for a new subtask's title, on the task page.
    pub subtask: Option<Entity<InputState>>,
    /// Whether its earlier reviews are unfolded.
    pub earlier_reviews: bool,
    /// The starts of its work, by their entry, whose lines are unfolded.
    pub shown_starts: std::collections::BTreeSet<u64>,
    /// The picker of the comment box or the description, while a name (`@`)
    /// or a ticket or review (`#`) is typed.
    pub mention_picker: Option<super::mentions::MentionPicker>,
    /// Whether its comment box blocks it on whoever it mentions.
    pub blocking: bool,
}

impl WorkspaceView {
    /// Asks for hosted ticket `id` to be read again from its host now; a local one has no host.
    pub(super) fn refresh_hosted(&self, id: TaskId, cx: &mut App) {
        let hosted = self.tasks.tasks().get_including_deleted(id).is_some_and(|task| task.remote.is_some());
        if hosted {
            crate::data::apply(ar_data::Actor::App, ar_tasks::HostedAction::Refresh { task: id }, cx);
        }
    }

    /// The state of ticket `id`'s page, while it's in a path.
    pub(super) fn page(&self, id: TaskId) -> Option<&TaskPage> {
        self.pages.tickets.get(&id)
    }

    /// [`Self::page`], to change.
    pub(super) fn page_mut(&mut self, id: TaskId) -> Option<&mut TaskPage> {
        self.pages.tickets.get_mut(&id)
    }

    /// Whether the new ticket form fills the main area of Tickets.
    pub(super) fn writing_ticket(&self) -> bool {
        self.board.new_task.as_ref().is_some_and(|form| form.open && form.expanded)
    }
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
            .w(CARD_WIDTH)
            .p(space::M)
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.drag_border)
            .bg(theme.popover)
            .shadow_lg()
            .typeset(Type::Label, cx)
            .child(div().line_clamp(2).text_ellipsis().child(self.title.clone()))
    }
}

/// A status's icon and color.
pub fn status_icon(status: Status, cx: &App) -> (IconName, gpui::Hsla) {
    let theme = cx.theme();
    match status {
        Status::Backlog => (IconName::CircleDashed, theme.muted_foreground),
        Status::ToDo => (IconName::Circle, theme.muted_foreground),
        Status::Planning => (IconName::CircleEllipsis, theme.primary),
        Status::InDevelopment => (IconName::CircleHalf, theme.primary),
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

/// What the search of tickets looks at.
pub(super) fn search_fields(task: &Task) -> [Cow<'_, str>; 10] {
    [
        task.title.as_str().into(),
        task.purpose.as_str().into(),
        task.key().into(),
        task.aliases.join(" ").into(),
        // As it was written before keys.
        task.id.key().into(),
        task.status.label().into(),
        match &task.assignee {
            Assignee::Person { .. } if task.assignee.is_operator() => crate::ui::avatar::YOU.into(),
            Assignee::Person { id } | Assignee::Bot { id } => id.as_str().into(),
            Assignee::Unassigned => "No assignee".into(),
        },
        task.agent.as_ref().and_then(ar_tasks::AgentSpec::provider).map_or("", ar_agents::Provider::name).into(),
        task.agent.as_ref().and_then(|spec| spec.model.as_deref()).unwrap_or_default().into(),
        task.repo.as_deref().map_or_else(String::new, path_name).into(),
    ]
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

    /// The tasks waiting on the user, for the view of them.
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

    /// The tasks matching the current filters.
    fn shown_tasks(&self, cx: &App) -> Vec<Task> {
        let facts = self.task_facts(cx);
        self.board.view().tickets(self.tasks.tasks(), &facts, &Clock::system()).into_iter().cloned().collect()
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
            say(Outcome::success(format!("Saved the view {name}")), cx);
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
            say(Outcome::success("Deleted the view"), cx);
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
            self.board.picker = None;
            self.board.shown = scope;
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
                say(Outcome::error(err.to_string()), cx);
                None
            }
        }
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
                menu = menu.item(PopupMenuItem::new(label).icon(icon(IconName::Chats, IconSize::Sm)).on_click(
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
        let worker = task.threads.executing.clone().map(|thread| ("View worker chat", thread));
        let planner = task.threads.planner.clone().map(|thread| ("View planner chat", thread));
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
        self.open_fresh(trail::ticket(id), window, cx);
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
        self.leave_pages(Rail::Tasks, cx);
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

    /// The row above a project's tickets: its page's tabs, and the view's buttons on the right, with a new
    /// ticket in the project at the end.
    fn render_project_tabs(&self, id: ProjectId, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .flex_none()
            .h_11()
            .px_4()
            .gap(space::XS)
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().min_w_0().child(self.project_tabs(id, cx)))
            .children(self.view_buttons(cx))
            .child(
                heading_button("project-new-ticket", IconName::Plus, "New ticket in the project")
                    .tooltip("New ticket (N)")
                    .on_click(cx.listener(|this, _, window, cx| this.run(Command::NewTicket, How::Button, window, cx))),
            )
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
            Group::Assignee(assignee) => Self::assignee_avatar(assignee, IconSize::Sm, cx),
            Group::Project(id) => id
                .and_then(|id| self.tasks.project(id))
                .map_or_else(|| plain(IconName::Cube), |project: &Project| Self::project_mark(project, cx)),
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
                .child(icon(IconName::Cube, IconSize::Sm))
                .child(div().min_w_0().truncate().child(SharedString::from(project.name.clone())))
                .into_any_element(),
        )
    }

    /// The title bar over all tickets: the view's name, its buttons, and new ticket
    /// while the sidebar is hidden.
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
        let writing = self.writing_ticket();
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
            // The sidebar has it, while it shows.
            .when(!self.sidebar_visible(), |bar| {
                bar.child(
                    Button::new("new-task")
                        .icon(icon(IconName::Plus, IconSize::Md))
                        .ghost()
                        .small()
                        .tooltip("New ticket (N)")
                        .accessibility_label("New ticket")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.run(Command::NewTicket, How::Button, window, cx);
                        })),
                )
            })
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
        self.board.picker = None;
        self.board.showing = showing;
    }

    /// Restores a deleted task, with the subtasks deleted together with it when asked.
    pub(super) fn restore_task(&mut self, id: TaskId, with_subtasks: bool, cx: &mut Context<Self>) {
        self.task_op(Op::Restore { id, with_subtasks }, cx);
        cx.notify();
    }

    /// The deleted tasks, most recent first, each with the subtasks deleted
    /// together with it below it.
    fn render_deleted(&self, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let tasks = self.tasks.tasks();
        let deleted = tasks.deleted();
        if deleted.is_empty() {
            return empty_page(IconName::Trash, "No deleted tickets", cx);
        }
        let together: std::collections::BTreeSet<TaskId> =
            deleted.iter().flat_map(|task| tasks.deleted_subtasks(task.id)).collect();
        let mut rows = Vec::new();
        for task in deleted.iter().filter(|task| !together.contains(&task.id)) {
            // Each subtask under its parent, in order.
            let mut stack = vec![(*task, 0)];
            while let Some((task, depth)) = stack.pop() {
                let subtasks = tasks.deleted_subtasks(task.id);
                rows.push(Self::render_deleted_row(task, depth, subtasks.len(), width, cx));
                let mut children: Vec<_> = subtasks
                    .iter()
                    .filter_map(|id| tasks.get_including_deleted(*id))
                    .filter(|child| child.parent == Some(task.id))
                    .collect();
                children.sort_by_key(|child| std::cmp::Reverse(child.id));
                stack.extend(children.into_iter().map(|child| (child, depth + 1)));
            }
        }
        div()
            .id("deleted-tasks")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(v_flex().px(space::M).py(space::L).typeset(Type::Body, cx).children(rows))
            .into_any_element()
    }

    /// A deleted task's row: `depth` under the task it was deleted with, and
    /// how many subtasks were deleted with it. A list `width` wide drops the time, then the repo.
    fn render_deleted_row(
        task: &Task,
        depth: usize,
        subtasks: usize,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let id = task.id;
        let (glyph, color) = status_icon(task.status, cx);
        #[allow(clippy::cast_precision_loss, reason = "a handful of levels")]
        let indent = space::L * depth as f32;
        h_flex()
            .id(SharedString::from(format!("deleted-{id}")))
            .px(space::M)
            .h(RowHeight::List.px(cx))
            .gap(space::S)
            .rounded(theme.radius)
            .cursor_pointer()
            .selectable(false, cx)
            .on_click(cx.listener(move |this, _, window, cx| this.open_page(trail::ticket(id), window, cx)))
            .child(
                div()
                    .w(px(KEY_WIDTH * scale(cx)))
                    .flex_none()
                    .typeset(Type::Meta, cx)
                    .text_color(theme.muted_foreground)
                    .child(ticket_key(task, cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(space::S)
                    .pl(indent)
                    .child(icon(glyph, IconSize::Sm).text_color(color).flex_none())
                    .child(div().min_w_0().truncate().child(SharedString::from(task.title.clone())))
                    .when(task.idle_for_operator(), |this| this.child(idle_mark(cx))),
            )
            .when(width >= px(760.), |row| {
                row.child(
                    div()
                        .w(px(REPO_WIDTH * scale(cx)))
                        .flex_none()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(task.repo.as_deref().map_or_default(path_name))),
                )
            })
            .when(width >= px(820.), |row| row.child(updated_cell(task, cx)))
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

    /// The board or the list.
    pub(super) fn render_tasks_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let deleted = self.board.showing == Showing::Deleted;
        let tasks = if deleted { Vec::new() } else { self.shown_tasks(cx) };
        // The new task dialog expanded takes the board's place.
        let page = self.render_new_task_page(cx);
        let chips = if deleted || page.is_some() { None } else { self.render_filter_chips(cx) };
        let tabs = match self.board.view().scope {
            TicketScope::Project(id) if page.is_none() => Some(self.render_project_tabs(id, cx)),
            _ => None,
        };
        let body = match (page, self.board.view().layout()) {
            // The tasks from before aren't in: say why rather than show none.
            _ if self.tasks.import_problem().is_some() => self.render_tasks_unimported(cx),
            (Some(page), _) => page,
            _ if deleted => self.render_deleted(workspace_width(window, cx), cx),
            (None, Layout::Board) => self.render_board(&tasks, cx),
            (None, Layout::List) => self.render_list(&tasks, self.list_width(window, cx), cx),
        };
        // Each scope's own element state, such as the columns' scroll and open menus.
        let body_id = match self.board.view().scope {
            TicketScope::All => SharedString::from("tickets-all"),
            TicketScope::Project(id) => SharedString::from(format!("tickets-{}", id.key())),
        };
        h_flex()
            .when_some(self.board.focus.as_ref(), gpui::InteractiveElement::track_focus)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.modifiers != gpui::Modifiers::default()
                    || event.is_held
                    || window.has_focused_input(cx)
                    || window.has_active_dialog(cx)
                    || this.board.new_task.as_ref().is_some_and(|form| form.open)
                {
                    return;
                }
                if event.keystroke.key == "n" && this.board.showing != Showing::Deleted {
                    this.run(Command::NewTicket, How::Shortcut, window, cx);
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
                    .children(chips.map(|chips| div().px(space::XL).pt(space::M).child(chips)))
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
            .child(
                h_flex()
                    .flex_none()
                    .items_start()
                    // With the lanes' own inset, cards are 24px from the edge and from each other.
                    .px(space::XL - space::XS)
                    .pt(space::L)
                    .gap(space::L)
                    .children(columns),
            );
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
        let add = SharedString::from(format!("New ticket in {name}"));
        let (dropped, added) = (group.clone(), group);
        v_flex()
            .id(SharedString::from(format!("column-{key}")))
            .w(CARD_WIDTH + space::XS * 2.)
            .flex_none()
            .h_full()
            .gap(space::S)
            .px(space::XS)
            .pt(space::XS)
            .rounded(theme.radius_lg)
            .drag_over::<DraggedTask>(|style, _, _, cx| style.bg(cx.theme().drop_target).shadow(drop_ring(cx)))
            .on_drop(cx.listener(move |this, dragged: &DraggedTask, window, cx| {
                this.move_to_group(dragged.id, &dropped, window, cx);
            }))
            .child(
                h_flex()
                    .id("heading")
                    .role(gpui::Role::Heading)
                    .aria_label(group_heading(&name, cards.len()))
                    // Its mark is level with the cards' titles.
                    .pl(space::M)
                    .h(RowHeight::Heading.px(cx))
                    .gap(space::S)
                    .typeset(Type::Section, cx)
                    .child(mark)
                    .child(div().min_w_0().truncate().child(name))
                    .children(group_count(cards.len(), cx))
                    .child(div().flex_1())
                    .child(
                        heading_button(SharedString::from(format!("add-{key}")), IconName::Plus, "New ticket")
                            .accessibility_label(add)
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
                            .gap(space::S)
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
                .child(icon(IconName::Hand, IconSize::Sm).text_color(cx.theme().danger))
                .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .into_any_element(),
        )
    }

    fn render_card(&self, task: &Task, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = task.id;
        let (done, total) = self.tasks.tasks().progress(id);
        let working = self.work_state(task, cx).filter(|state| state.standing() == Standing::Running);
        let review = self.tasks.tasks().open_review_of(id).cloned();
        let dragged = DraggedTask { id, title: SharedString::from(task.title.clone()) };
        let line = Text::Sm.line(cx);
        let mut marks: Vec<AnyElement> = Vec::new();
        // The moving circle; a retry's own mark.
        marks.extend(
            working
                .map(|state| self.work_mark(format!("card-mark-{id}"), &state, IconSize::Sm, cx).0.into_any_element()),
        );
        marks.extend(task.agent.as_ref().map(|spec| {
            let (mark, _) = self.catalog.read(cx).face(spec.kind, spec.model.as_deref());
            let name = SharedString::from(self.agent_spec_name(spec, cx));
            named_mark(format!("card-model-{id}"), format!("Runs on {name}"), name)
                .child(mark.size(IconSize::Sm.px()))
                .into_any_element()
        }));
        if self.board.view().grouping() != Grouping::Assignee {
            marks.extend(self.assignee_face(task, format!("card-assignee-{id}"), cx));
        }
        v_flex()
            .id(SharedString::from(format!("card-{id}")))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(format!("{} {}", task.key(), task.title)))
            .flex_none()
            .gap(space::S)
            .p(space::M)
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .tab_index(0)
            .cursor_pointer()
            .selectable_card(cx)
            .when(self.hosted_edit_reason(task, cx).is_none(), |card| {
                card.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open_page(trail::ticket(id), window, cx)))
            .typeset(Type::Label, cx)
            .child(
                h_flex()
                    .items_start()
                    .gap(space::S)
                    // The marks are level with the title's first line.
                    .children(self.status_beside(task, cx).map(|mark| h_flex().h(line).flex_none().child(mark)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(2)
                            .text_ellipsis()
                            .child(SharedString::from(task.title.clone())),
                    )
                    .child(h_flex().h(line).flex_none().gap(space::S).children(marks)),
            )
            .child(
                h_flex()
                    .gap(space::S)
                    .typeset(Type::Meta, cx)
                    .text_color(theme.muted_foreground)
                    .child(ticket_key(task, cx))
                    .when_some(review, |this, review| this.child(review_mark(&review, cx)))
                    .when(task.idle_for_operator(), |this| this.child(idle_mark(cx)))
                    .children(self.paused_mark(task, cx))
                    .children(self.priority_beside(task, cx))
                    .children(self.blockers_mark(id, cx))
                    .when(total > 0, |this| {
                        this.child(
                            h_flex()
                                .gap(space::XS)
                                .child(icon(IconName::ListChecks, IconSize::Sm))
                                .child(SharedString::from(format!("{done}/{total}"))),
                        )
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
        let view = self.board.view();
        // Those in Triage have none yet.
        (view.grouping() != Grouping::Status && view.active().id != task_filters::TRIAGE).then(|| {
            let (glyph, color) = status_icon(task.status, cx);
            icon(glyph, IconSize::Sm).text_color(color).flex_none().into_any_element()
        })
    }

    /// A ticket's priority where it says something: not the usual one, nor what the columns or headings say.
    fn priority_beside(&self, task: &Task, cx: &App) -> Option<AnyElement> {
        let (glyph, color) = priority_icon(task.priority, cx)?;
        (self.board.view().grouping() != Grouping::Priority).then(|| {
            let name = priority_label(task.priority);
            named_mark(format!("priority-{}", task.id), format!("Priority: {name}"), name.into())
                .child(icon(glyph, IconSize::Sm).text_color(color))
                .into_any_element()
        })
    }

    /// Who a ticket is for, as their face alone, named by its tooltip and for screen readers.
    fn assignee_face(&self, task: &Task, id: String, cx: &App) -> Option<AnyElement> {
        let party = task.handler().party()?;
        let name = SharedString::from(self.assignee_name(&task.handler()));
        let face = crate::ui::avatar::face(&party, IconSize::Md, cx);
        Some(named_mark(id, format!("Assigned to {name}"), name).child(face).into_any_element())
    }

    /// How wide the list is: the main area, less a project's properties beside it.
    fn list_width(&self, window: &Window, cx: &App) -> Pixels {
        let available = workspace_width(window, cx);
        let beside = self.board.view().scope != TicketScope::All && pane_visible(Pane::ProjectProperties);
        if beside { available - project_properties(window, cx).width } else { available }
    }

    fn render_list(&self, tasks: &[Task], width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let view = self.board.view();
        let (grouping, triage) = (view.grouping(), view.active().id == task_filters::TRIAGE);
        if tasks.is_empty() {
            return if !view.view_edits().is_empty() {
                empty_page(IconName::ListFilter, "No matching tickets", cx)
            } else if triage {
                // An empty Triage is done, not missing something.
                empty_page(task_filters::TRIAGE_ICON, "Nothing to triage", cx)
            } else {
                empty_page(IconName::Kanban, "No tickets", cx)
            };
        }
        let known = Offered {
            hosts: tasks.iter().any(|task| task.remote.is_some()),
            project: view.scope == TicketScope::All
                && grouping != Grouping::Project
                && !self.tasks.projects().is_empty(),
            assignee: triage || grouping != Grouping::Assignee,
            priority: grouping != Grouping::Priority,
            triage,
        };
        // Columns are as wide as larger text needs, so they're picked as if the list were narrower.
        let columns = ListColumns::for_width(width / scale(cx), known);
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
                                .px(space::M)
                                .h(RowHeight::Heading.px(cx))
                                .gap(space::S)
                                .typeset(Type::Section, cx)
                                .child(self.group_mark(&group, cx))
                                .child(div().min_w_0().truncate().child(name))
                                .children(group_count(rows.len(), cx)),
                        )
                        .children(rows.into_iter().map(|task| self.render_list_row(task, columns, cx)))
                        .into_any_element(),
                )
            })
            .collect();
        div()
            .id("task-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.board.view().list_scroll)
            .vertical_scrollbar(&self.board.view().list_scroll)
            .child(v_flex().px(space::M).py(space::L).gap(space::L).typeset(Type::Body, cx).children(groups))
            .into_any_element()
    }

    /// A list row's assignee: their face and name, or the face alone in a narrow list; blank without one.
    fn list_assignee(&self, task: &Task, named: bool, cx: &Context<Self>) -> AnyElement {
        let handler = task.handler();
        cell(if named { ASSIGNEE_WIDTH } else { MARK_WIDTH }, cx)
            .gap(space::S)
            .text_color(cx.theme().muted_foreground)
            .children(self.assignee_face(task, format!("row-assignee-{}", task.id), cx))
            .when(named && handler != Assignee::Unassigned, |cell| {
                cell.child(div().min_w_0().truncate().child(SharedString::from(self.assignee_name(&handler))))
            })
            .into_any_element()
    }

    /// A Triage row's assignee, picked in place.
    fn triage_assignee(&self, task: &Task, named: bool, cx: &mut Context<Self>) -> AnyElement {
        let (handler, key) = (task.handler(), task.key());
        let unassigned = handler == Assignee::Unassigned;
        let mark = if unassigned {
            icon(IconName::CircleUser, IconSize::Md).text_color(cx.theme().muted_foreground).into_any_element()
        } else {
            Self::assignee_avatar(&handler, IconSize::Md, cx)
        };
        let label = if unassigned { "Assign".into() } else { self.assignee_name(&handler) };
        let name = if unassigned { format!("Assign {key}") } else { format!("Assignee of {key}: {label}") };
        let content = if named { Self::chip_content(mark, label, unassigned, cx) } else { mark };
        cell(if named { ASSIGNEE_WIDTH } else { ASSIGN_FACE_WIDTH }, cx)
            .id(SharedString::from(format!("assign-{}", task.id)))
            .overflow_hidden()
            // The row under it opens the ticket.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(self.chip(Field::Assignee, Target::Task(task.id), content, Some(name), false, cx))
            .into_any_element()
    }

    /// What decides on a ticket in Triage, on its row: a button for each choice, or one with a menu
    /// of them where there's no room.
    fn triage_decision(&self, task: &Task, decide: Decide, cx: &mut Context<Self>) -> AnyElement {
        let (id, key) = (task.id, task.key());
        let refused = self.hosted_edit_reason(task, cx);
        let slot = h_flex()
            .id(SharedString::from(format!("decide-{id}")))
            .w(px(decide.width() * scale(cx)))
            .flex_none()
            .gap(space::XS)
            // A click beside them, or on one that's off, doesn't open the ticket.
            .on_click(|_, _, cx| cx.stop_propagation());
        if decide == Decide::Menu {
            let view = cx.weak_entity();
            let marks = DECISIONS.map(|(status, ..)| status_icon(status, cx));
            let button = Button::new(SharedString::from(format!("decide-menu-{id}")))
                .label("Decide")
                .dropdown_caret(true)
                .ghost()
                .small()
                .h(DECIDE_HEIGHT)
                .w_full()
                .disabled(refused.is_some())
                .when_some(refused, Button::tooltip)
                .accessibility_label(SharedString::from(format!("Decide on {key}")))
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                    DECISIONS.into_iter().zip(marks).fold(menu, |menu, ((status, label, ..), (glyph, color))| {
                        let view = view.clone();
                        menu.item(PopupMenuItem::new(label).icon(icon(glyph, IconSize::Md).text_color(color)).on_click(
                            move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| this.decide(id, status, cx));
                            },
                        ))
                    })
                });
            return slot.child(button).into_any_element();
        }
        slot.children(DECISIONS.map(|(status, label, says, width)| {
            let name =
                if status == Status::Cancelled { format!("Cancel {key}") } else { format!("Accept {key} to {label}") };
            Button::new(SharedString::from(format!("decide-{label}-{id}")))
                .label(label)
                .ghost()
                .small()
                .h(DECIDE_HEIGHT)
                .w(px(width * scale(cx)))
                .px_0()
                .disabled(refused.is_some())
                .tooltip(refused.clone().unwrap_or_else(|| says.into()))
                .accessibility_label(SharedString::from(name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.decide(id, status, cx);
                }))
        }))
        .into_any_element()
    }

    /// Decides on ticket `id` in Triage, and says so: its row goes.
    fn decide(&mut self, id: TaskId, status: Status, cx: &mut Context<Self>) {
        let Some(key) = self.tasks.tasks().get(id).map(Task::key) else { return };
        if self.task_op(Op::SetStatus { id, status, comment: None }, cx).is_none() {
            return;
        }
        let said = match status {
            Status::Cancelled => format!("Cancelled {key}"),
            Status::ToDo => format!("Accepted {key} to To do"),
            _ => format!("Accepted {key}"),
        };
        say(Outcome::success(said).about("triage"), cx);
    }

    fn render_list_row(&self, task: &Task, columns: ListColumns, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = task.id;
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
            .px(space::M)
            .h(RowHeight::List.px(cx))
            .gap(space::S)
            .rounded(theme.radius)
            .tab_index(0)
            .cursor_pointer()
            .selectable(false, cx)
            .on_click(cx.listener(move |this, _, window, cx| this.open_page(trail::ticket(id), window, cx)))
            .child(
                cell(columns.key(), cx)
                    .gap(space::S)
                    .typeset(Type::Meta, cx)
                    .text_color(theme.muted_foreground)
                    // The keys line up whether or not a ticket is on a host, under the group's name.
                    .when(columns.known.hosts, |cell| {
                        let mark = task.remote.as_ref().map(|remote| host_mark(remote.host, cx));
                        cell.child(h_flex().flex_none().w(IconSize::Sm.px()).children(mark))
                    })
                    .child(SharedString::from(task.key())),
            )
            .children(self.status_beside(task, cx))
            .child(div().flex_1().min_w(TITLE_LEAST).truncate().child(SharedString::from(task.title.clone())))
            // At the title's far end, so that they line up down the list.
            .child(
                h_flex()
                    .min_w_0()
                    .overflow_hidden()
                    .justify_end()
                    .gap(space::S)
                    .when_some(review, |this, review| this.child(review_mark(&review, cx)))
                    .when(task.idle_for_operator(), |this| this.child(idle_mark(cx)))
                    .children(self.paused_mark(task, cx))
                    .children(self.blockers_mark(id, cx))
                    .children(labels),
            )
            .when(columns.known.assignee && !columns.known.triage, |row| {
                row.child(self.list_assignee(task, columns.assignee_name, cx))
            })
            .when(columns.project, |row| row.child(cell(PROJECT_WIDTH, cx).children(self.project_chip(task, cx))))
            .when(columns.repo, |row| {
                row.child(
                    cell(REPO_WIDTH, cx).text_color(theme.muted_foreground).child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(task.repo.as_deref().map_or_default(path_name))),
                    ),
                )
            })
            .when(columns.known.priority, |row| {
                row.child(cell(MARK_WIDTH, cx).justify_center().children(self.priority_beside(task, cx)))
            })
            .when(columns.updated, |row| row.child(updated_cell(task, cx)))
            // What's done to one in Triage is together, at the end.
            .children(columns.decide.map(|decide| {
                h_flex()
                    .flex_none()
                    .gap(space::S)
                    .child(self.triage_assignee(task, columns.assignee_name, cx))
                    .child(self.triage_decision(task, decide, cx))
            }))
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
                .on_click(cx.listener(move |this, _, window, cx| this.open_page(trail::ticket(id), window, cx)))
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

/// How many tickets a group has, beside its name; nothing for none.
fn group_count(count: usize, cx: &App) -> Option<gpui::Div> {
    let ink = cx.theme().muted_foreground;
    (count > 0).then(|| div().flex_none().typeset(Type::Count, cx).text_color(ink).child(count.to_string()))
}

/// A list with nothing in it.
fn empty_page(glyph: IconName, title: &'static str, cx: &App) -> AnyElement {
    div()
        .id("no-tickets")
        .role(gpui::Role::Label)
        .aria_value(title)
        .flex_1()
        .min_h_0()
        .child(empty_state(glyph, title, None, None, cx))
        .into_any_element()
}

/// How much larger than the default the text is, and with it a list's columns.
pub(super) fn scale(cx: &App) -> f32 {
    f32::from(Text::Sm.line(cx)) / 20.
}

/// A list row's cell, `width` wide at the default text size, so that columns line up in every group.
fn cell(width: f32, cx: &App) -> gpui::Div {
    h_flex().w(px(width * scale(cx))).flex_none().min_w_0()
}

/// When a ticket last changed, at the row's end.
fn updated_cell(task: &Task, cx: &App) -> gpui::Div {
    cell(UPDATED_WIDTH, cx)
        .justify_end()
        .typeset(Type::Meta, cx)
        .text_color(cx.theme().muted_foreground)
        .child(SharedString::from(ar_store::threads::relative_time(now(), task.updated)))
}

/// The width of the key column of a list row, and of the slot for a host's mark before it: `WW-9514` fits.
const KEY_WIDTH: f32 = 60.;
const HOST_WIDTH: f32 = 22.;
/// The assignee, also as a chip to pick one.
const ASSIGNEE_WIDTH: f32 = 140.;
const REPO_WIDTH: f32 = 120.;
const PROJECT_WIDTH: f32 = 140.;
/// A priority, or a face alone.
const MARK_WIDTH: f32 = 20.;
const UPDATED_WIDTH: f32 = 48.;
/// What a list row keeps for its title and the marks at its end before another column gives way, and
/// what the title keeps beside its marks.
const TITLE_WIDTH: f32 = 220.;
const TITLE_LEAST: Pixels = px(120.);
/// The chip that picks an assignee as a face alone.
const ASSIGN_FACE_WIDTH: f32 = 44.;
const DECIDE_HEIGHT: Pixels = px(28.);
/// How wide a list has to be for each decision of Triage to have its button.
const DECIDE_ROOM: f32 = 800.;
/// Two label chips and the count of the rest.
const LABELS_WIDTH: f32 = 320.;

/// What a ticket in Triage can be decided to be: its label, what that does, and its button's width.
const DECISIONS: [(Status, &str, &str, f32); 3] = [
    (Status::Backlog, "Backlog", "Accept to Backlog", 72.),
    (Status::ToDo, "To do", "Accept to To do", 60.),
    (Status::Cancelled, "Cancel", "Cancel the ticket", 64.),
];

/// How a row of Triage offers its decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decide {
    /// A labelled button for each.
    Buttons,
    /// One button, which opens a menu of them.
    Menu,
}

impl Decide {
    fn width(self) -> f32 {
        match self {
            Self::Buttons => DECISIONS.iter().map(|(.., width)| width).sum::<f32>() + 8.,
            Self::Menu => 88.,
        }
    }
}

/// What a list has to say of its tickets, whatever its width: not what its groups say already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "each is a column")]
struct Offered {
    /// Some are on a host, whose mark leads their key.
    hosts: bool,
    project: bool,
    assignee: bool,
    priority: bool,
    /// They're to decide on, and to assign in place.
    triage: bool,
}

/// Which of a list row's columns there's room for beside the title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ListColumns {
    known: Offered,
    updated: bool,
    repo: bool,
    /// The project's chip.
    project: bool,
    /// The assignee's name beside their face.
    assignee_name: bool,
    /// Labels by name rather than as dots.
    label_names: bool,
    decide: Option<Decide>,
}

impl ListColumns {
    /// The columns of a list `width` wide. When a ticket changed goes first, then its repo, its project
    /// and its assignee's name; the key, the title and the face stay.
    fn for_width(width: Pixels, known: Offered) -> Self {
        let width = f32::from(width);
        let decide = known.triage.then_some(if width >= DECIDE_ROOM { Decide::Buttons } else { Decide::Menu });
        let mut columns = Self {
            known,
            updated: true,
            repo: true,
            project: known.project,
            assignee_name: known.assignee,
            label_names: false,
            decide,
        };
        let give_way: [fn(&mut Self); 4] =
            [|it| it.updated = false, |it| it.repo = false, |it| it.project = false, |it| it.assignee_name = false];
        for drop in give_way {
            if columns.taken() + TITLE_WIDTH <= width {
                break;
            }
            drop(&mut columns);
        }
        columns.label_names = columns.taken() + TITLE_WIDTH + LABELS_WIDTH <= width;
        columns
    }

    /// The width of the key's column.
    fn key(self) -> f32 {
        if self.known.hosts { KEY_WIDTH + HOST_WIDTH } else { KEY_WIDTH }
    }

    /// The width of a row but for its title: the key, these columns, the gaps and the padding.
    fn taken(self) -> f32 {
        let assignee = match (self.assignee_name, self.known.triage) {
            (true, _) => ASSIGNEE_WIDTH,
            (false, true) => ASSIGN_FACE_WIDTH,
            (false, false) => MARK_WIDTH,
        };
        let columns = [
            Some(self.key()),
            self.project.then_some(PROJECT_WIDTH),
            self.known.assignee.then_some(assignee),
            self.repo.then_some(REPO_WIDTH),
            self.known.priority.then_some(MARK_WIDTH),
            self.updated.then_some(UPDATED_WIDTH),
            self.decide.map(Decide::width),
        ];
        // A gap after each column, and the list's and the row's padding.
        columns.into_iter().flatten().map(|width| width + 8.).sum::<f32>() + 48.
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
            this.open_page(trail::pull_request(review), window, cx);
        }))
        .child(icon(glyph, IconSize::Sm).text_color(glyph_color))
        .child(SharedString::from(key))
}

/// A card's mark that stands for `name`, which its tooltip has; `says` is all of it for screen readers.
fn named_mark(id: String, says: String, name: SharedString) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .role(gpui::Role::Image)
        .aria_label(SharedString::from(says))
        .flex_none()
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(name.clone()).build(window, cx))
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

/// Keeps whether that comment stays in Agent Hub, until it's sent.
pub(super) fn keep_comment_private(id: TaskId, private: bool) {
    places::store().update(|state| {
        if private {
            state.board_drafts.private_comments.insert(id.0);
        } else {
            state.board_drafts.private_comments.remove(&id.0);
        }
    });
}

/// Whether the comment being written on task `id` stays in Agent Hub: only one on a host can go anywhere.
pub(super) fn comment_is_private(task: &Task) -> bool {
    task.remote.is_some() && places::store().read(|state| state.board_drafts.private_comments.contains(&task.id.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Offered = Offered { hosts: true, project: true, assignee: true, priority: true, triage: false };

    #[test]
    fn a_narrow_list_gives_up_the_time_then_the_repo_the_project_and_the_name() {
        let columns = |width, known| {
            let found = ListColumns::for_width(px(width), known);
            [found.updated, found.repo, found.project, found.assignee_name]
        };
        assert_eq!(columns(928., ALL), [true; 4]);
        assert_eq!(columns(860., ALL), [false, true, true, true]);
        assert_eq!(columns(740., ALL), [false, false, true, true]);
        assert_eq!(columns(600., ALL), [false, false, false, true]);
        assert_eq!(columns(480., ALL), [false; 4]);
        // Without projects, or beside a heading that names it, there's room for the rest.
        assert_eq!(columns(760., Offered { project: false, ..ALL }), [true, true, false, true]);
        for width in [500, 640, 800, 1200] {
            #[allow(clippy::cast_precision_loss, reason = "small numbers")]
            let width = width as f32;
            for triage in [false, true] {
                let taken = ListColumns::for_width(px(width), Offered { triage, ..ALL }).taken();
                assert!(width - taken >= f32::from(TITLE_LEAST), "{width} {triage}: {taken}");
            }
        }
    }

    #[test]
    fn triage_has_a_button_for_each_decision_from_800_and_one_menu_below() {
        let decide = |width, triage| ListColumns::for_width(px(width), Offered { triage, ..ALL }).decide;
        assert_eq!(decide(800., true), Some(Decide::Buttons));
        assert_eq!(decide(799., true), Some(Decide::Menu));
        assert_eq!(decide(1200., false), None);
    }

    #[test]
    fn what_the_groups_say_takes_no_room() {
        let taken = |known| ListColumns::for_width(px(2000.), known).taken();
        assert!(taken(Offered { priority: false, ..ALL }) < taken(ALL));
        assert!(taken(Offered { assignee: false, ..ALL }) < taken(ALL));
        assert!(taken(Offered { hosts: false, ..ALL }) < taken(ALL));
    }
}
