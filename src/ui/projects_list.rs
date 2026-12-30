//! The list of every project, in the Tickets section: tabs for which ones, a
//! row for each that opens its page, and the row a new one's name is typed in.

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::Input;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::assets::host_icon;
use super::board::scale;
use super::empty::empty_state;
use super::parts::{Selectable as _, Tab, Tabs};
use super::projects_page::day;
use super::resize_handle::workspace_width;
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Text, Type, space};
use ar_store::ui_state::ProjectsTab;
use ar_tasks::Host;
use ar_tasks::projects::{Project, ProjectStatus};

const TABS: [(ProjectsTab, &str, &str); 4] = [
    (ProjectsTab::Active, "active", "Active"),
    (ProjectsTab::Planned, "planned", "Planned"),
    (ProjectsTab::All, "all", "All"),
    (ProjectsTab::Archived, "archived", "Archived"),
];

/// The widths of the columns after the name.
const HEALTH: f32 = 112.;
const LEAD: f32 = 120.;
const TARGET: f32 = 104.;
const TICKETS: f32 = 64.;
const STATUS: f32 = 96.;
/// What the name keeps before a column gives way.
const NAME: f32 = 200.;

/// Which columns there's room for beside the name and the health.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Columns {
    status: bool,
    lead: bool,
    tickets: bool,
    target: bool,
}

impl Columns {
    /// Those of a list `width` wide: the status goes first, as its icon leads the row, then the lead,
    /// how many tickets are done, and the target.
    fn for_width(width: f32) -> Self {
        let mut columns = Self { status: true, lead: true, tickets: true, target: true };
        let give_way: [fn(&mut Self); 4] =
            [|it| it.status = false, |it| it.lead = false, |it| it.tickets = false, |it| it.target = false];
        for drop in give_way {
            if columns.taken() + NAME <= width {
                break;
            }
            drop(&mut columns);
        }
        columns
    }

    /// The width of a row but for its name: the columns, a gap before each, and the padding.
    fn taken(self) -> f32 {
        let shown =
            [(true, HEALTH), (self.lead, LEAD), (self.target, TARGET), (self.tickets, TICKETS), (self.status, STATUS)];
        shown.into_iter().filter(|(shown, _)| *shown).map(|(_, width)| width + 8.).sum::<f32>() + 48.
    }
}

/// Whether a project of `status`, archived or not, is listed under `tab`.
fn listed(tab: ProjectsTab, status: ProjectStatus, archived: bool) -> bool {
    if tab == ProjectsTab::Archived {
        return archived;
    }
    !archived
        && match tab {
            ProjectsTab::Active => matches!(status, ProjectStatus::Started | ProjectStatus::Paused),
            ProjectsTab::Planned => matches!(status, ProjectStatus::Backlog | ProjectStatus::Planned),
            _ => true,
        }
}

/// A column's cell, of one width in the heading and in every row.
fn cell(width: f32, cx: &gpui::App) -> gpui::Div {
    div().w(px(width * scale(cx))).flex_none().min_w_0().truncate()
}

impl WorkspaceView {
    /// The list's top bar: its name, and New project while the sidebar, which has it, is hidden.
    pub(super) fn render_projects_list_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl_4()
            .pr_2()
            .gap_2()
            .text(Text::Sm, cx)
            .child(icon(IconName::Cube, IconSize::Md).text_color(theme.muted_foreground))
            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child("Projects"))
            .when(!self.sidebar_visible(), |bar| bar.child(self.new_project_button(cx)))
            .into_any_element()
    }

    pub(super) fn render_projects_list(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let shown = self.sidebar.projects_tab;
        let columns = Columns::for_width(f32::from(workspace_width(window, cx)) / scale(cx));
        let view = cx.weak_entity();
        let tabs =
            TABS.into_iter().map(|(_, id, name)| Tab::label(format!("projects-view-{id}"), name, name)).collect();
        let selected = TABS.iter().position(|(tab, ..)| *tab == shown).unwrap_or_default();
        let tabs =
            Tabs::new("projects-tabs", self.projects_page.list_tabs.clone(), tabs, selected, move |index, _, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.sidebar.projects_tab = TABS[index].0;
                    cx.notify();
                });
            });
        let rows: Vec<AnyElement> = self
            .tasks
            .projects()
            .iter()
            .filter(|project| listed(shown, project.status, project.archived))
            .map(|project| self.project_list_row(project, columns, cx))
            .collect();
        let new = self.projects_page.new.as_ref().map(|(input, _)| {
            let team = self.projects_page.new_team.clone();
            h_flex()
                .flex_none()
                .h(RowHeight::List.px(cx))
                .px(space::M)
                .gap(space::S)
                .children(team.map(|team| {
                    div()
                        .id("project-new-host")
                        .flex_none()
                        .role(gpui::Role::Image)
                        .aria_label(SharedString::from(format!("Linear · {}", self.linear_team_key(&team, cx))))
                        .child(host_icon(Host::Linear).size(IconSize::Md.px()))
                }))
                .child(div().flex_1().min_w_0().child(Input::new(input).small()))
        });
        let empty = rows.is_empty() && new.is_none();
        let heading = h_flex()
            .px(space::XL)
            .pt(space::S)
            .h(RowHeight::Heading.px(cx) + space::S)
            .flex_none()
            .gap(space::S)
            .typeset(Type::Label, cx)
            .text_color(theme.muted_foreground)
            .child(div().flex_1().min_w_0().child("Name"))
            .child(cell(HEALTH, cx).child("Health"))
            .when(columns.lead, |row| row.child(cell(LEAD, cx).child("Lead")))
            .when(columns.target, |row| row.child(cell(TARGET, cx).child("Target")))
            .when(columns.tickets, |row| row.child(cell(TICKETS, cx).child("Tickets")))
            .when(columns.status, |row| row.child(cell(STATUS, cx).child("Status")));
        let page = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .typeset(Type::Body, cx)
            .bg(theme.background)
            .child(h_flex().flex_none().h_11().px(space::L).border_b_1().border_color(theme.border).child(tabs));
        if empty {
            return page
                .child(
                    div()
                        .id("no-projects")
                        .role(gpui::Role::Label)
                        .aria_value("No projects")
                        .flex_1()
                        .min_h_0()
                        .child(empty_state(IconName::Cube, "No projects", None, None, cx)),
                )
                .into_any_element();
        }
        page.child(heading)
            .child(
                v_flex()
                    .id("projects-list")
                    .flex_1()
                    .min_h_0()
                    .px(space::M)
                    .pb(space::L)
                    .overflow_y_scroll()
                    .track_scroll(&self.projects_page.list_scroll)
                    .children(new)
                    .children(rows),
            )
            .into_any_element()
    }

    fn project_list_row(&self, project: &Project, columns: Columns, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = project.id;
        let (all, done) = self.project_counts(id);
        let health = self.tasks.project_health(id);
        let health_mark = self.project_health_mark("project-row-health", id, cx);
        h_flex()
            .id(SharedString::from(format!("project-row-{}", id.key())))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(project.name.clone()))
            .aria_description(project.status.label())
            .flex_none()
            .px(space::M)
            .h(RowHeight::List.px(cx))
            .gap(space::S)
            .rounded(theme.radius)
            .tab_index(0)
            .cursor_pointer()
            .selectable(false, cx)
            .on_click(cx.listener(move |this, _, window, cx| this.select_project(id, window, cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(space::S)
                    .child(Self::project_mark(project, cx))
                    .child(div().min_w_0().truncate().child(SharedString::from(project.name.clone())))
                    .children(self.project_host_slot(project, cx)),
            )
            .child(
                h_flex()
                    .w(px(HEALTH * scale(cx)))
                    .flex_none()
                    .gap(space::S)
                    .children(health_mark)
                    .children(health.map(|health| div().min_w_0().truncate().child(health.label()))),
            )
            .when(columns.lead, |row| {
                row.child(cell(LEAD, cx).children(project.lead.as_ref().map(|lead| {
                    h_flex()
                        .gap(space::S)
                        .child(crate::ui::avatar::face(lead, IconSize::Md, cx))
                        .child(div().min_w_0().truncate().child(SharedString::from(self.party_name(lead))))
                })))
            })
            .when(columns.target, |row| row.child(cell(TARGET, cx).children(project.target.map(day))))
            .when(columns.tickets, |row| {
                row.child(cell(TICKETS, cx).children((all > 0).then(|| SharedString::from(format!("{done}/{all}")))))
            })
            .when(columns.status, |row| {
                row.child(cell(STATUS, cx).text_color(theme.muted_foreground).child(project.status.label()))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrow_list_keeps_the_name_and_the_health() {
        let columns = |width| {
            let found = Columns::for_width(width);
            [found.status, found.lead, found.tickets, found.target]
        };
        assert_eq!(columns(928.), [true; 4]);
        assert_eq!(columns(740.), [false, true, true, true]);
        assert_eq!(columns(540.), [false, false, false, true]);
        assert_eq!(columns(400.), [false; 4]);
    }

    #[test]
    fn each_tab_lists_its_own_projects() {
        let tabs = |status, archived| -> Vec<&str> {
            TABS.into_iter().filter(|(tab, ..)| listed(*tab, status, archived)).map(|(_, _, name)| name).collect()
        };
        assert_eq!(tabs(ProjectStatus::Started, false), ["Active", "All"]);
        assert_eq!(tabs(ProjectStatus::Paused, false), ["Active", "All"]);
        assert_eq!(tabs(ProjectStatus::Backlog, false), ["Planned", "All"]);
        assert_eq!(tabs(ProjectStatus::Completed, false), ["All"]);
        assert_eq!(tabs(ProjectStatus::Started, true), ["Archived"]);
    }
}
