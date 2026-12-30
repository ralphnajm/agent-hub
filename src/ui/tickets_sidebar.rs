//! The Tickets section's sidebar, the views of all tickets above the projects in progress, and
//! which of the section's pages shows: a view, the list of every project, or a project's.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div,
};
use gpui_component::menu::ContextMenuExt as _;
use gpui_component::{ActiveTheme as _, v_flex};

use super::board::{Rail, Showing};
use super::filter::quick::{self, OnQuick, QuickEdit};
use super::filter::{Clock, QuickFilter, Tone};
use super::parts::{SidebarRow, heading_button, muted_ink, sidebar_heading};
use super::task_filters::{Facts, view_count, view_icon};
use super::tickets_view::TicketScope;
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Type, space};
use ar_data::app_usage::{Command, How};
use ar_tasks::projects::{Project, ProjectId, ProjectStatus};

pub use ar_store::ui_state::{ProjectTab, TicketsPage};

impl WorkspaceView {
    /// The page the Tickets section shows: a project that's gone leaves the list of them.
    pub(super) fn tickets_page(&self) -> TicketsPage {
        match self.sidebar.tickets_page {
            TicketsPage::Project if self.open_project().is_none() => TicketsPage::Projects,
            page => page,
        }
    }

    /// Whether the Tickets section shows a tickets view, or has one under what's open: all tickets,
    /// or a project's on its Tickets tab.
    pub(super) fn tickets_shown(&self) -> bool {
        self.rail() == Rail::Tasks
            && match self.tickets_page() {
                TicketsPage::All => true,
                TicketsPage::Project => self.project_tab() == ProjectTab::Tickets,
                TicketsPage::Projects => false,
            }
    }

    /// Shows the Tickets section on all tickets.
    pub(super) fn show_ticket_board(&mut self, cx: &mut Context<Self>) {
        self.sidebar.tickets_page = TicketsPage::All;
        self.set_tickets_scope(TicketScope::All, cx);
        self.show_rail(Rail::Tasks, cx);
    }

    /// The view `id` of all tickets, with no ticket open over it.
    fn open_view(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.show_ticket_board(cx);
        self.edit_quick(TicketScope::All, &QuickEdit::Apply(id), cx);
        self.leave_pages(Rail::Tasks, cx);
        self.focus_board(window, cx);
    }

    /// Shows the list of every project.
    pub(super) fn show_all_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_pages(Rail::Tasks, cx);
        self.sidebar.tickets_page = TicketsPage::Projects;
        self.set_tickets_scope(TicketScope::All, cx);
        self.show_rail(Rail::Tasks, cx);
        // The keys (N) work at once: what had the focus may be gone.
        self.root_focus.focus(window, cx);
    }

    /// A new ticket, over the page shown; in the project whose page it is.
    pub(super) fn new_ticket_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.open_project().filter(|_| self.tickets_page() == TicketsPage::Project);
        match project.map(|project| project.id) {
            Some(id) => self.new_ticket_in(id, window, cx),
            None => self.open_new_task(None, window, cx),
        }
    }

    /// Opens the new ticket form with the project already chosen.
    pub(super) fn new_ticket_in(&mut self, id: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_task(None, window, cx);
        if let Some(form) = &mut self.board.new_task {
            form.props.in_project = Some(id);
        }
        cx.notify();
    }

    /// The sidebar: the views of all tickets, then the projects in progress, All projects, and the project
    /// open if it's none of those.
    pub(super) fn render_tickets_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let page = self.tickets_page();
        let open = self.open_project().filter(|_| page == TicketsPage::Project).map(|project| project.id);
        let started: Vec<&Project> = self
            .tasks
            .projects()
            .iter()
            .filter(|project| !project.archived && project.status == ProjectStatus::Started)
            .collect();
        // One that isn't in progress has a row while it's open: the last, so that no other moves.
        let visiting = self
            .open_project()
            .filter(|project| open == Some(project.id) && !started.iter().any(|listed| listed.id == project.id));
        let new_ticket = heading_button("tickets-new", IconName::Plus, "New ticket")
            .tooltip("New ticket (N)")
            .on_click(cx.listener(|this, _, window, cx| this.run(Command::NewTicket, How::Button, window, cx)));
        let projects: Vec<AnyElement> =
            started.iter().map(|project| self.sidebar_project_row(project, open == Some(project.id), cx)).collect();
        v_flex()
            .w_full()
            .child(sidebar_heading("Tickets", Some(new_ticket.into_any_element()), cx))
            .children(self.sidebar_views(cx))
            .child(sidebar_heading("Projects", Some(self.new_project_button(cx)), cx).mt(space::L))
            .children(projects)
            .child(
                SidebarRow::new("sidebar-all-projects", "All projects")
                    .selected(page == TicketsPage::Projects)
                    .leading(icon(IconName::Cube, IconSize::Md))
                    .build(cx)
                    .on_click(cx.listener(|this, _, window, cx| this.show_all_projects(window, cx))),
            )
            .children(visiting.map(|project| self.sidebar_project_row(project, true, cx)))
            .into_any_element()
    }

    /// A row for each view of all tickets: the app's, then those saved.
    fn sidebar_views(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(all) = self.board.view_in(TicketScope::All) else { return Vec::new() };
        let shown = (self.tickets_page() == TicketsPage::All && self.board.showing == Showing::Tickets)
            .then(|| all.active().id);
        let tasks = self.tasks.tasks();
        // The views counted ask nothing of the threads linked to a ticket.
        let facts = Facts::new(tasks, self.waiting_on_me(cx).into_iter().collect(), HashMap::new());
        let clock = Clock::system();
        let counted: Vec<_> = all
            .items()
            .into_iter()
            .map(|view| {
                let count = view_count(&view.id).map(|tone| (all.count(&view, tasks, &facts, &clock), tone));
                (view, count.filter(|(count, _)| *count > 0))
            })
            .collect();
        counted
            .into_iter()
            .map(|(view, count)| Self::sidebar_view_row(&view, shown.as_ref() == Some(&view.id), count, cx))
            .collect()
    }

    fn sidebar_view_row(
        view: &QuickFilter,
        selected: bool,
        count: Option<(usize, Tone)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let id = view.id.clone();
        let name = SharedString::from(view.name.clone());
        let label = count.map_or_else(|| name.clone(), |(count, _)| format!("{name}, {count}").into());
        let mut row = SidebarRow::new(SharedString::from(format!("sidebar-view-{id}")), name)
            .selected(selected)
            .leading(icon(view_icon(&view.id), IconSize::Md));
        if let Some((count, tone)) = count {
            let color = if tone == Tone::Warning { theme.warning } else { muted_ink(selected, cx) };
            let count = SharedString::from(count.to_string());
            row = row.trailing(div().flex_none().typeset(Type::Count, cx).text_color(color).child(count));
        }
        let row = row
            .build(cx)
            .aria_label(label)
            .on_click(cx.listener(move |this, _, window, cx| this.open_view(id.clone(), window, cx)));
        if !quick::is_pinned(&view.id) {
            return row.into_any_element();
        }
        let editor = cx.weak_entity();
        let on: OnQuick = Rc::new(move |edit, _, cx| {
            let _ = editor.update(cx, |this, cx| this.edit_quick(TicketScope::All, &edit, cx));
        });
        row.context_menu(quick::saved_menu(view, on)).into_any_element()
    }

    fn sidebar_project_row(&self, project: &Project, selected: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = project.id;
        let (all, done) = self.project_counts(id);
        let mut row =
            SidebarRow::new(SharedString::from(format!("sidebar-project-{}", id.key())), project.name.clone())
                .selected(selected)
                .leading(Self::project_mark(project, cx));
        let marks = self.project_host_slot(project, cx).into_iter();
        for mark in marks.chain(self.project_health_mark("sidebar-project-health", id, cx)) {
            row = row.trailing(mark);
        }
        if all > 0 {
            let count = SharedString::from(format!("{done}/{all}"));
            row = row
                .trailing(div().flex_none().typeset(Type::Count, cx).text_color(muted_ink(selected, cx)).child(count));
        }
        row.build(cx)
            .aria_label(SharedString::from(format!("Project {}", project.name)))
            .on_click(cx.listener(move |this, _, window, cx| this.select_project(id, window, cx)))
            .into_any_element()
    }
}
