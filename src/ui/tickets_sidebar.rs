//! The Tickets section's sidebar, one list of All tickets and the projects in progress, and which
//! of the section's pages shows: all tickets, the list of every project, or a project's.

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::board::{Rail, Showing};
use super::tickets_view::TicketScope;
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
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

    /// Whether a tickets view is on screen (or under a review): all tickets, or a project's on
    /// its Tickets tab or with a ticket open over its page.
    pub(super) fn tickets_shown(&self) -> bool {
        self.rail() == Rail::Tasks
            && match self.tickets_page() {
                TicketsPage::All => true,
                TicketsPage::Project => self.project_tab() == ProjectTab::Tickets || self.task_page_open().is_some(),
                TicketsPage::Projects => false,
            }
    }

    /// Shows the Tickets section on all tickets.
    pub(super) fn show_ticket_board(&mut self, cx: &mut Context<Self>) {
        self.sidebar.tickets_page = TicketsPage::All;
        self.set_tickets_scope(TicketScope::All, cx);
        self.show_rail(Rail::Tasks, cx);
    }

    /// All tickets from the sidebar: the view itself, with no ticket open over it.
    fn open_all_tickets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        self.show_ticket_board(cx);
        self.board.showing = Showing::Tickets;
        self.close_task_page(window, cx);
    }

    /// Shows the list of every project.
    pub(super) fn show_all_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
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

    /// The sidebar: All tickets, the projects in progress and All projects.
    pub(super) fn render_tickets_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let page = self.tickets_page();
        let open = self.open_project().filter(|_| page == TicketsPage::Project).map(|project| project.id);
        let started: Vec<&Project> = self
            .tasks
            .projects()
            .iter()
            .filter(|project| !project.archived && project.status == ProjectStatus::Started)
            .collect();
        // A project that isn't in progress is behind All projects, so that row stays marked.
        let listed = open.is_some_and(|id| started.iter().any(|project| project.id == id));
        let waiting = self.waiting_on_me(cx).len();
        let projects: Vec<AnyElement> =
            started.iter().map(|project| self.sidebar_project_row(project, open == Some(project.id), cx)).collect();
        v_flex()
            .w_full()
            .gap_0p5()
            .child(
                h_flex()
                    .pl_3()
                    .pr_2()
                    .pb_1()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted_foreground).child("Tickets"))
                    .child(Self::new_in_tickets_button(self.linear_teams(cx), cx)),
            )
            .child(
                sidebar_row("sidebar-all-tickets", page == TicketsPage::All, cx)
                    // Not the name of the view tab that lists every ticket.
                    .aria_label("Show all tickets")
                    .on_click(cx.listener(|this, _, window, cx| this.open_all_tickets(window, cx)))
                    .child(icon(IconName::SquareKanban, IconSize::Sm).text_color(theme.muted_foreground))
                    .child(div().flex_1().min_w_0().truncate().child("All tickets"))
                    .when(waiting > 0, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text(Text::Xs, cx)
                                .text_color(theme.warning)
                                .child(SharedString::from(waiting.to_string())),
                        )
                    }),
            )
            .children(projects)
            .child(
                sidebar_row(
                    "sidebar-all-projects",
                    page == TicketsPage::Projects || (page == TicketsPage::Project && !listed),
                    cx,
                )
                .aria_label("All projects")
                .on_click(cx.listener(|this, _, window, cx| this.show_all_projects(window, cx)))
                .child(icon(IconName::Ellipsis, IconSize::Sm).text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().child("All projects")),
            )
            .into_any_element()
    }

    fn sidebar_project_row(&self, project: &Project, selected: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = project.id;
        let (all, done) = self.project_counts(id);
        sidebar_row(SharedString::from(format!("sidebar-project-{}", id.key())), selected, cx)
            .aria_label(SharedString::from(format!("Project {}", project.name)))
            .on_click(cx.listener(move |this, _, window, cx| this.select_project(id, window, cx)))
            .child(Self::project_mark(project, cx))
            .child(div().flex_1().min_w_0().truncate().child(SharedString::from(project.name.clone())))
            .children(self.project_host_slot(project, cx))
            .children(self.project_health_mark("sidebar-project-health", id, cx))
            .when(all > 0, |row| {
                row.child(
                    div()
                        .flex_none()
                        .text(Text::Xs, cx)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(format!("{done}/{all}"))),
                )
            })
            .into_any_element()
    }

    /// The `+` of the sidebar: a new ticket, or a new project, local or in one of Linear's teams.
    fn new_in_tickets_button(teams: Vec<ar_tasks::connection::Team>, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        Button::new("tickets-new")
            .icon(icon(IconName::Plus, IconSize::Sm))
            .ghost()
            .small()
            .accessibility_label("New ticket or project")
            .tooltip("New ticket or project")
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                let ticket = view.clone();
                let menu =
                    menu.item(PopupMenuItem::new("New ticket").icon(icon(IconName::Plus, IconSize::Sm)).on_click(
                        move |_, window, cx| {
                            let _ = ticket.update(cx, |this, cx| {
                                this.run(Command::NewTicket, How::Menu, window, cx);
                            });
                        },
                    ));
                let project = |label: SharedString, team: Option<String>| {
                    let view = view.clone();
                    PopupMenuItem::new(label).icon(icon(IconName::Boxes, IconSize::Sm)).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| this.start_new_project(team.clone(), window, cx));
                        },
                    )
                };
                if teams.is_empty() {
                    return menu.item(project("New project".into(), None));
                }
                teams.iter().fold(menu.item(project("New local project".into(), None)), |menu, team| {
                    menu.item(project(format!("New project in Linear · {}", team.key).into(), Some(team.id.clone())))
                })
            })
            .into_any_element()
    }
}

/// A row of the sidebar, clickable as a whole.
fn sidebar_row(
    id: impl Into<gpui::ElementId>,
    selected: bool,
    cx: &Context<WorkspaceView>,
) -> gpui::Stateful<gpui::Div> {
    let theme = cx.theme().clone();
    h_flex()
        .id(id)
        .role(gpui::Role::ListItem)
        .mx_1()
        .px_2()
        .min_h_8()
        .gap_2()
        .rounded_md()
        .cursor_pointer()
        .when(selected, |row| row.bg(theme.sidebar_accent).text_color(theme.sidebar_accent_foreground))
        .hover(move |style| style.bg(theme.sidebar_accent))
}
