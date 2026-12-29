//! The list of every project, in the Tickets section: tabs for which ones, a search by name, a
//! row for each that opens its page, and the row a new one's name is typed in.

use gpui::{
    AnyElement, AppContext as _, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::assets::host_icon;
use super::filter::quick::{self, OnQuick, QuickEdit};
use super::sidebar::matches_query;
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_store::ui_state::{ProjectsTab, QuickFilter};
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
const TARGET: f32 = 96.;
const TICKETS: f32 = 64.;
const STATUS: f32 = 112.;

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
fn cell(width: f32) -> gpui::Div {
    div().w(px(width)).flex_none().min_w_0().truncate()
}

impl WorkspaceView {
    /// Makes the search box of the list once it's shown.
    pub(super) fn prepare_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects_page.search.is_some() {
            return;
        }
        let query = self.sidebar.projects_query.clone();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search projects").default_value(query));
        let events = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.sidebar.projects_query = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        self.projects_page.search = Some((input, events));
    }

    /// The list's top bar: its name, the search and New project.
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
            .child(icon(IconName::Boxes, IconSize::Md).text_color(theme.muted_foreground))
            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child("Projects"))
            .children(self.projects_page.search.as_ref().map(|(input, _)| {
                div().w(px(240.)).flex_none().child(
                    Input::new(input)
                        .small()
                        .cleanable(true)
                        .prefix(icon(IconName::Search, IconSize::Sm).text_color(theme.muted_foreground)),
                )
            }))
            .child(self.new_project_button(cx))
            .into_any_element()
    }

    pub(super) fn render_projects_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let tab = self.sidebar.projects_tab;
        let editor = cx.weak_entity();
        let on: OnQuick = std::rc::Rc::new(move |edit, _, cx| {
            let QuickEdit::Apply(id) = edit else { return };
            let Some((tab, ..)) = TABS.into_iter().find(|(_, tab, _)| *tab == id) else { return };
            let _ = editor.update(cx, |this, cx| {
                this.sidebar.projects_tab = tab;
                cx.notify();
            });
        });
        let tabs: Vec<AnyElement> = TABS
            .into_iter()
            .map(|(shown, id, name)| {
                let view = QuickFilter { id: id.into(), name: name.into(), ..QuickFilter::default() };
                quick::tab("projects", &view, shown == tab, &on, cx)
            })
            .collect();
        let query = self.sidebar.projects_query.trim().to_lowercase();
        let rows: Vec<AnyElement> = self
            .tasks
            .projects()
            .iter()
            .filter(|project| listed(tab, project.status, project.archived) && matches_query(&query, &[&project.name]))
            .map(|project| self.project_list_row(project, cx))
            .collect();
        let new = self.projects_page.new.as_ref().map(|(input, _)| {
            let team = self.projects_page.new_team.clone();
            h_flex()
                .px_2()
                .gap_2()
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
            .px_6()
            .h_8()
            .flex_none()
            .gap_3()
            .text_color(theme.muted_foreground)
            .child(div().flex_1().min_w_0().child("Name"))
            .child(cell(HEALTH).child("Health"))
            .child(cell(LEAD).child("Lead"))
            .child(cell(TARGET).child("Target"))
            .child(cell(TICKETS).child("Tickets"))
            .child(cell(STATUS).child("Status"));
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .text(Text::Sm, cx)
            .bg(theme.background)
            .child(h_flex().flex_none().h_11().px_4().gap_1p5().border_b_1().border_color(theme.border).children(tabs))
            .child(heading)
            .child(
                v_flex()
                    .id("projects-list")
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .pb_4()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .track_scroll(&self.projects_page.list_scroll)
                    .children(new)
                    .children(rows)
                    .when(empty, |list| {
                        list.child(div().px_2().py_2().text_color(theme.muted_foreground).child("No projects"))
                    }),
            )
            .into_any_element()
    }

    fn project_list_row(&self, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = project.id;
        let (all, done) = self.project_counts(id);
        let health = self.tasks.project_health(id);
        let health_mark = self.project_health_mark("project-row-health", id, cx);
        h_flex()
            .id(SharedString::from(format!("project-row-{}", id.key())))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(project.name.clone()))
            .flex_none()
            .px_2()
            .min_h_9()
            .gap_3()
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(theme.secondary))
            .on_click(cx.listener(move |this, _, window, cx| this.select_project(id, window, cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(Self::project_mark(project, cx))
                    .child(div().min_w_0().truncate().child(SharedString::from(project.name.clone())))
                    .children(self.project_host_slot(project, cx)),
            )
            .child(
                h_flex()
                    .w(px(HEALTH))
                    .flex_none()
                    .gap_1p5()
                    .children(health_mark)
                    .children(health.map(|health| div().min_w_0().truncate().child(health.label()))),
            )
            .child(cell(LEAD).children(project.lead.as_ref().map(|lead| {
                h_flex()
                    .gap_1p5()
                    .child(crate::ui::avatar::face(lead, IconSize::Md, cx))
                    .child(div().min_w_0().truncate().child(SharedString::from(self.party_name(lead))))
            })))
            .child(cell(TARGET).children(project.target.map(|date| SharedString::from(date.to_string()))))
            .child(cell(TICKETS).children((all > 0).then(|| SharedString::from(format!("{done}/{all}")))))
            .child(cell(STATUS).text_color(theme.muted_foreground).child(project.status.label()))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
