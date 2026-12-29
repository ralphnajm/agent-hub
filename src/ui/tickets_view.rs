//! A tickets view: the board or list of one scope (all tickets, or a project's), with its own
//! views, filters, layout, scroll positions and open ticket. The rules are here; `board.rs` draws
//! the view shown.

use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::ui::places;
use ar_store::ui_state::{self, TASKS, TASKS_BOARD};
use ar_tasks::query::Filter;
use ar_tasks::{ProjectId, Status, Task, Tasks};
use gpui::Entity;

use super::board::{Layout, TaskPage};
use super::filter::menu::FilterMenu;
use super::filter::quick::{self, QuickEdit};
use super::filter::{self, Clock, Field, FilterSet, QuickFilter, QuickFilters, ViewGrouping as Grouping};
use super::task_filters::{self, FIELDS, Facts, KANBAN, shows_cancelled};

/// A project's one view, all of its tickets.
const PROJECT_VIEW: &str = "all";

/// Which tickets a view is of. It's a fixed limit, not one of its filters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum TicketScope {
    #[default]
    All,
    Project(ProjectId),
}

impl TicketScope {
    /// The app's own views. A project has no tabs: just its tickets, as a board.
    pub fn default_views(self) -> Vec<QuickFilter> {
        match self {
            Self::All => task_filters::default_views(),
            Self::Project(_) => vec![QuickFilter {
                id: PROJECT_VIEW.into(),
                name: "All tickets".into(),
                filters: FilterSet::default(),
                layout: Layout::Board,
                group: Grouping::Status,
            }],
        }
    }

    /// The view shown until another is picked.
    fn first_view(self) -> &'static str {
        match self {
            Self::All => KANBAN,
            Self::Project(_) => PROJECT_VIEW,
        }
    }

    /// The views before any are saved.
    pub fn first_quick_filters(self) -> QuickFilters {
        match self {
            Self::All => task_filters::first_quick_filters(),
            Self::Project(_) => QuickFilters { items: Vec::new(), active: Some(self.first_view().to_owned()) },
        }
    }

    /// What the tickets can be filtered on: a project's can't be on their project.
    pub fn fields(self) -> Vec<Field> {
        FIELDS.into_iter().filter(|field| self == Self::All || field.key != "project").collect()
    }

    fn limit(self) -> Filter {
        let project = match self {
            Self::All => None,
            Self::Project(id) => Some(Some(id)),
        };
        Filter { project, ..Filter::default() }
    }

    /// Names the filter menu and chips.
    pub fn filter_id(self) -> String {
        match self {
            Self::All => TASKS_BOARD.to_owned(),
            Self::Project(_) => self.views_key(),
        }
    }

    /// Where the views and their layouts are kept.
    pub fn views_key(self) -> String {
        match self {
            Self::All => TASKS.to_owned(),
            Self::Project(id) => ui_state::project_views(&id.key()),
        }
    }

    /// Where the unsaved filters of the view `view` are kept.
    pub fn edits_key(self, view: &str) -> String {
        match self {
            Self::All => ui_state::task_view_filters(view),
            Self::Project(id) => ui_state::project_view_filters(&id.key(), view),
        }
    }

    /// Where the board's column `name` (a group's id) is scrolled to is kept.
    pub fn column_scroll_key(self, name: &str) -> String {
        let view = column_view(name);
        match self {
            Self::All => view,
            Self::Project(id) => ui_state::project_scroll(&view, &id.key()),
        }
    }

    /// Whether tickets can be grouped that way: by project only where there are several, by
    /// milestone only in a project.
    pub fn groups_by(self, grouping: Grouping) -> bool {
        match grouping {
            Grouping::Project => self == Self::All,
            Grouping::Milestone => self != Self::All,
            Grouping::Status | Grouping::Assignee | Grouping::Priority => true,
        }
    }

    /// Where the board and the list are scrolled to are kept.
    pub fn scroll_keys(self) -> [String; 2] {
        [ui_state::BOARD_VIEW, ui_state::TASK_LIST_VIEW].map(|view| match self {
            Self::All => view.to_owned(),
            Self::Project(id) => ui_state::project_scroll(view, &id.key()),
        })
    }
}

/// One scope's tickets view.
#[derive(Default)]
pub struct TicketsView {
    pub scope: TicketScope,
    /// The views, and the one shown.
    pub quick: QuickFilters,
    /// What was changed in each view's filters and not saved, by view id.
    pub edits: BTreeMap<String, FilterSet>,
    pub filter_menu: Option<Entity<FilterMenu>>,
    /// The ticket page open over the view.
    pub page: TaskPage,
    /// Where the board and the list are scrolled to.
    pub board_scroll: gpui::ScrollHandle,
    pub list_scroll: gpui::ScrollHandle,
    /// Where each column of the board that has been shown is scrolled to, by its group's id.
    pub column_scrolls: RefCell<BTreeMap<String, gpui::ScrollHandle>>,
}

/// The name a column's scroll position is kept under.
pub fn column_view(name: &str) -> String {
    format!("board-column-{name}")
}

impl TicketsView {
    /// Where the board's column `name` (a group's id) is scrolled to: the first time, where it
    /// was left.
    pub fn column_scroll(&self, name: &str) -> gpui::ScrollHandle {
        let kept = || {
            let handle = gpui::ScrollHandle::default();
            let key = self.scope.column_scroll_key(name);
            if let Some(anchor) = places::store().read(|state| state.scroll.get(&key).copied()) {
                handle.set_offset(gpui::point(gpui::px(0.), gpui::px(-anchor.offset)));
            }
            handle
        };
        self.column_scrolls.borrow_mut().entry(name.to_owned()).or_insert_with(kept).clone()
    }

    /// A view as it first opens.
    pub fn new(scope: TicketScope) -> Self {
        Self { scope, quick: scope.first_quick_filters(), ..Self::default() }
    }

    /// The views, in the order of the sidebar's rows.
    pub fn items(&self) -> Vec<QuickFilter> {
        quick::merged(&self.quick, &self.scope.default_views())
    }

    /// The view shown: the scope's first one to show when none is, or the one shown is gone.
    pub fn active(&self) -> QuickFilter {
        let items = self.items();
        let first = || items.iter().find(|view| view.id == self.scope.first_view());
        quick::active(&self.quick, &items).or_else(first).unwrap_or(&items[0]).clone()
    }

    /// How the view shown lays tickets out.
    pub fn layout(&self) -> Layout {
        self.active().layout
    }

    /// What was changed in the view shown's filters and not saved.
    pub fn view_edits(&self) -> FilterSet {
        self.edits.get(&self.active().id).cloned().unwrap_or_default()
    }

    pub fn view_edits_mut(&mut self) -> &mut FilterSet {
        let id = self.active().id;
        self.edits.entry(id).or_default()
    }

    /// The view shown's own filters and what was changed in them.
    pub fn filters(&self) -> FilterSet {
        self.active().filters.and(&self.view_edits())
    }

    /// What the view shown groups tickets by: their status where its choice has no meaning here.
    pub fn grouping(&self) -> Grouping {
        Some(self.active().group).filter(|group| self.scope.groups_by(*group)).unwrap_or_default()
    }

    pub fn set_layout(&mut self, layout: Layout) {
        let id = self.active().id;
        self.edit(&QuickEdit::SetLayout(id, layout));
    }

    /// Changes the views; whether that deleted a saved one.
    pub fn edit(&mut self, edit: &QuickEdit) -> bool {
        let deleted = matches!(edit, QuickEdit::Remove(id)
            if quick::is_pinned(id) && self.items().iter().any(|view| view.id == *id));
        if let QuickEdit::Remove(id) = edit
            && deleted
        {
            self.edits.remove(id);
        }
        quick::edit(&mut self.quick, &self.scope.default_views(), self.scope.first_view(), edit);
        deleted
    }

    /// The scope's tickets before filtering. All tickets drops those closed a while ago unless
    /// `closed` asks for them; a project keeps all of its own.
    pub fn candidates<'a>(&self, tasks: &'a Tasks, closed: bool, now: i64) -> Vec<&'a Task> {
        let limit = self.scope.limit();
        if closed || self.scope != TicketScope::All { tasks.list(&limit) } else { tasks.on_board(&limit, now) }
    }

    /// The tickets that match the filters; cancelled ones only when they ask for them.
    pub fn tickets<'a>(&self, tasks: &'a Tasks, facts: &Facts, clock: &Clock) -> Vec<&'a Task> {
        self.matching(&self.filters(), tasks, facts, clock)
    }

    /// How many tickets `view` lists by itself, without what was changed in its filters.
    pub fn count(&self, view: &QuickFilter, tasks: &Tasks, facts: &Facts, clock: &Clock) -> usize {
        self.matching(&view.filters, tasks, facts, clock).len()
    }

    fn matching<'a>(&self, set: &FilterSet, tasks: &'a Tasks, facts: &Facts, clock: &Clock) -> Vec<&'a Task> {
        let fields = self.scope.fields();
        let cancelled = shows_cancelled(set);
        self.candidates(tasks, task_filters::asks_for_blocked(set), clock.now)
            .into_iter()
            .filter(|task| cancelled || task.status != Status::Cancelled)
            .filter(|task| filter::matches(set, &fields, &facts.item(task), clock))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;
    use crate::ui::board::Board;
    use ar_tasks::{NewTask, Op, Role, TaskId};

    const DAY: i64 = 24 * 60 * 60;
    const P1: TicketScope = TicketScope::Project(ProjectId(1));
    const P2: TicketScope = TicketScope::Project(ProjectId(2));

    /// Tickets 1 and 2 in P-1, 3 in P-2, 4 in none.
    fn tasks() -> Tasks {
        let mut tasks = Tasks::new(Vec::new(), 1);
        for title in ["Pricing page", "Header", "Invoices", "Loose end"] {
            let new = NewTask { title: title.into(), ready: true, ..NewTask::default() };
            tasks.apply(&Role::Operator, Op::Create(new), 100).unwrap();
        }
        Tasks::new(
            tasks.all().cloned().map(|mut task| {
                task.project = match task.id.0 {
                    1 | 2 => Some(ProjectId(1)),
                    3 => Some(ProjectId(2)),
                    _ => None,
                };
                task
            }),
            5,
        )
    }

    fn shown(view: &TicketsView, tasks: &Tasks, now: i64) -> Vec<u64> {
        let facts = Facts::new(tasks, HashSet::new(), HashMap::new());
        let clock = Clock { now, zone: jiff::tz::TimeZone::UTC };
        let mut ids: Vec<u64> = view.tickets(tasks, &facts, &clock).iter().map(|task| task.id.0).collect();
        ids.sort_unstable();
        ids
    }

    /// The view of all tickets on its row that filters nothing.
    fn all_tickets() -> TicketsView {
        let mut view = TicketsView::new(TicketScope::All);
        view.edit(&QuickEdit::Apply("all".into()));
        view
    }

    #[test]
    fn a_view_thats_gone_falls_back_to_my_tickets() {
        let mut view = TicketsView::new(TicketScope::All);
        view.quick.active = Some("in_progress".into());
        assert_eq!(view.active().id, KANBAN);
        view.quick.active = None;
        assert_eq!(view.active().id, KANBAN);
        assert_eq!(TicketsView { scope: P1, ..TicketsView::default() }.active().id, PROJECT_VIEW);
    }

    #[test]
    fn a_views_count_is_what_it_lists_whatever_was_changed_in_its_filters() {
        let mut tasks = tasks();
        for (id, status) in [(1, Status::Backlog), (2, Status::InReview), (3, Status::Backlog), (4, Status::Cancelled)]
        {
            tasks.apply(&Role::Operator, Op::SetStatus { id: TaskId(id), status, comment: None }, 101).unwrap();
        }
        let waiting = HashSet::from([TaskId(2)]);
        let facts = Facts::new(&tasks, waiting, HashMap::new());
        let clock = Clock { now: 200, zone: jiff::tz::TimeZone::UTC };
        let mut view = TicketsView::new(TicketScope::All);
        for item in view.items() {
            view.edit(&QuickEdit::Apply(item.id.clone()));
            let listed = view.tickets(&tasks, &facts, &clock).len();
            assert_eq!(view.count(&item, &tasks, &facts, &clock), listed, "{}", item.id);
        }
        view.edit(&QuickEdit::Apply("backlog".into()));
        view.view_edits_mut().toggle("content", "Pricing");
        assert_eq!(view.tickets(&tasks, &facts, &clock).len(), 1);
        assert_eq!(view.count(&view.active(), &tasks, &facts, &clock), 2);
    }

    #[test]
    fn a_projects_view_lists_only_its_tickets() {
        let tasks = tasks();
        assert_eq!(shown(&TicketsView::new(P1), &tasks, 200), [1, 2]);
        assert_eq!(shown(&TicketsView::new(P2), &tasks, 200), [3]);
        assert_eq!(shown(&all_tickets(), &tasks, 200), [1, 2, 3, 4]);
        assert_eq!(TicketsView::new(P1).layout(), Layout::Board);
    }

    #[test]
    fn each_scope_keeps_its_own_filters_and_layout() {
        let tasks = tasks();
        let mut board = Board::new();
        board.view_in_mut(P1).view_edits_mut().toggle("content", "Header");
        board.view_in_mut(P1).set_layout(Layout::List);
        assert_eq!(shown(board.view_in(P1).unwrap(), &tasks, 200), [2]);
        assert_eq!(shown(board.view_in_mut(P2), &tasks, 200), [3]);
        assert_eq!(board.view_in_mut(P2).layout(), Layout::Board);
        let all = board.view_in_mut(TicketScope::All);
        assert_eq!(all.filters(), TicketsView::new(TicketScope::All).filters());
        assert_eq!(all.layout(), Layout::Board);

        all.edit(&QuickEdit::Apply("all".into()));
        all.view_edits_mut().toggle("content", "Loose");
        all.set_layout(Layout::Board);
        let project = board.view_in_mut(P1);
        assert_eq!((shown(project, &tasks, 200), project.layout()), (vec![2], Layout::List));
    }

    #[test]
    fn the_project_is_a_limit_and_not_a_filter() {
        let tasks = tasks();
        let mut view = TicketsView::new(P1);
        assert!(view.scope.fields().iter().all(|field| field.key != "project"));
        assert!(TicketScope::All.fields().iter().any(|field| field.key == "project"));
        assert!(view.filters().is_empty() && view.view_edits().is_empty());
        view.view_edits_mut().toggle("content", "Header");
        *view.view_edits_mut() = FilterSet::default();
        assert_eq!(shown(&view, &tasks, 200), [1, 2]);
    }

    #[test]
    fn a_ticket_closed_long_ago_stays_in_its_project() {
        let mut tasks = tasks();
        let done = Op::SetStatus { id: TaskId(1), status: Status::Done, comment: None };
        tasks.apply(&Role::Operator, done, 100).unwrap();
        let later = 100 + 15 * DAY;
        assert_eq!(shown(&TicketsView::new(P1), &tasks, later), [1, 2]);
        assert_eq!(shown(&all_tickets(), &tasks, later), [2, 3, 4]);
    }

    #[test]
    fn saving_a_view_from_a_project_adds_it_to_all_tickets() {
        let mut board = Board::new();
        board.view_in_mut(P1).view_edits_mut().toggle("priority", "urgent");
        board.save_view(P1, "Urgent".into());
        let saved = board.view_in(TicketScope::All).unwrap().active();
        let mut expected = FilterSet::default();
        expected.toggle("priority", "urgent");
        // The project's own filters are left as they were.
        assert_eq!(board.view_in(P1).unwrap().view_edits(), expected);
        assert_eq!(board.view_in(P1).unwrap().items().len(), 1);
        expected.toggle("project", "p1");
        assert_eq!((saved.name.as_str(), saved.layout), ("Urgent", Layout::Board));
        assert_eq!(saved.filters, expected);
    }
}
