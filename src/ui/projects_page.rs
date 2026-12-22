//! A project's page in the Tickets section: its Tickets (the project's tickets view), Overview and
//! Updates tabs, with its properties and milestones beside each; and making a project.
//!
//! Projects are read from the task snapshot (the local store) and changed only through
//! [`ProjectAction`](ar_tasks::ProjectAction)s; a refusal is a toast. What's open is in the
//! sidebar's saved state (`tickets_sidebar.rs`).

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::notification::Notification;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use jiff::civil::Date;

use super::attachments::{self, editor_content};
use super::board::Rail;
use super::host_mark::{host_chip, host_mark};
use super::resize_handle::{Side, Split, pane_toggle, pane_visible, workspace_width};
use super::task_detail::property_heading;
use super::task_files::{self, Editor, attach_button, takes_files};
use super::task_picker::mark_slot;
use super::tickets_sidebar::{ProjectTab, TicketsPage};
use super::tickets_view::TicketScope;
use super::workspace::WorkspaceView;
use crate::ui::assets::host_icon;
use crate::ui::avatar::party_menu_item;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_store::ui_state::{Anchor, Pane};
use ar_tasks::project_updates::{self, Health, ProjectUpdate, ProjectUpdateId};
use ar_tasks::projects::{NewProject, Op, Project, ProjectEdit, ProjectId, ProjectStatus};
use ar_tasks::{FileStore, Host, NewHost, Party, Status};

/// A date of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DateField {
    Start,
    Target,
}

impl DateField {
    fn label(self) -> &'static str {
        match self {
            Self::Start => "Start date",
            Self::Target => "Target date",
        }
    }
}

/// The text of a project's description as it was last read or written, in its box.
struct Description {
    project: ProjectId,
    input: Entity<TextareaState>,
    /// What the project held when the box last took it, to tell a change made elsewhere from one
    /// being typed.
    held: String,
    _events: Subscription,
}

/// An update being written or edited, in a box in the Updates section.
struct Composer {
    project: ProjectId,
    /// The update being edited, none for a new one.
    editing: Option<ProjectUpdateId>,
    health: Health,
    input: Entity<TextareaState>,
    _events: Subscription,
}

/// The text column of Overview and Updates.
const COLUMN_WIDTH: f32 = 720.;

/// The live state of the list of projects and of a project's page: what's being typed, and where
/// they're scrolled to.
pub struct ProjectsPage {
    /// The list's search box, once it was shown.
    pub(super) search: Option<(Entity<InputState>, Subscription)>,
    /// Where the list is scrolled to.
    pub(super) list_scroll: ScrollHandle,
    /// The name of a project being made, at the top of the list.
    pub(super) new: Option<(Entity<InputState>, Subscription)>,
    /// The Linear team (its id) the project being made is for; none makes it local. Not
    /// remembered: the next one is local again.
    pub(super) new_team: Option<String>,
    /// The open project's name, while it's edited.
    name: Option<(Entity<InputState>, Subscription)>,
    /// A date being typed.
    date: Option<(DateField, Entity<InputState>, Subscription)>,
    description: Option<Description>,
    /// The update being written or edited on the open project.
    composer: Option<Composer>,
    /// The milestone being added or renamed.
    pub(super) milestone: Option<super::project_milestones::MilestoneName>,
    /// Where each project's Overview and Updates are scrolled to, by the key it's saved under.
    pub(super) scrolls: std::collections::BTreeMap<String, ScrollHandle>,
}

impl ProjectsPage {
    pub fn new() -> Self {
        Self {
            search: None,
            list_scroll: ScrollHandle::new(),
            new: None,
            new_team: None,
            name: None,
            date: None,
            description: None,
            composer: None,
            milestone: None,
            scrolls: std::collections::BTreeMap::new(),
        }
    }
}

impl Default for ProjectsPage {
    fn default() -> Self {
        Self::new()
    }
}

/// A project's status icon and its color.
fn project_icon(status: ProjectStatus, cx: &gpui::App) -> (IconName, Hsla) {
    let theme = cx.theme();
    match status {
        ProjectStatus::Backlog => (IconName::CircleDashed, theme.muted_foreground),
        ProjectStatus::Planned => (IconName::Circle, theme.muted_foreground),
        ProjectStatus::Started => (IconName::CircleDot, theme.info),
        ProjectStatus::Paused => (IconName::CirclePause, theme.warning),
        ProjectStatus::Completed => (IconName::CircleCheck, theme.success),
        ProjectStatus::Cancelled => (IconName::CircleSlash, theme.muted_foreground),
    }
}

/// A health's mark and its color.
fn health_icon(health: Health, cx: &gpui::App) -> (IconName, Hsla) {
    let theme = cx.theme();
    match health {
        Health::OnTrack => (IconName::CircleCheck, theme.success),
        Health::AtRisk => (IconName::TriangleAlert, theme.warning),
        Health::OffTrack => (IconName::CircleAlert, theme.danger),
    }
}

/// When an update was written: how long ago, and that it was changed since.
fn update_time(update: &ProjectUpdate) -> String {
    let now = jiff::Timestamp::now().as_second();
    let ago = match ar_store::threads::relative_time(now, update.created) {
        just if just == "now" => just,
        ago => format!("{ago} ago"),
    };
    if update.edited.is_some() { format!("{ago} · edited") } else { ago }
}

/// A moment in full, local time, for a tooltip.
fn full_time(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds).map_or_else(
        |_| seconds.to_string(),
        |at| at.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string(),
    )
}

/// The days of the week, the month and today, in local time, for the date presets.
fn today() -> Date {
    jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system()).date()
}

/// The coming Sunday (today, on a Sunday): the end of the week.
fn end_of_week(from: Date) -> Date {
    let mut day = from;
    for _ in 0..7 {
        if day.weekday() == jiff::civil::Weekday::Sunday {
            break;
        }
        match day.tomorrow() {
            Ok(next) => day = next,
            Err(_) => break,
        }
    }
    day
}

/// The last day of `from`'s month.
fn end_of_month(from: Date) -> Date {
    (28..=31).rev().find_map(|day| Date::new(from.year(), from.month(), day).ok()).unwrap_or(from)
}

/// The column of a project's properties beside its page.
pub(super) fn project_properties(window: &Window, cx: &gpui::App) -> Split {
    Split::panel(Pane::ProjectProperties, px(280.), workspace_width(window, cx), window, cx)
}

impl WorkspaceView {
    /// The project open, if it's still there.
    pub(super) fn open_project(&self) -> Option<&Project> {
        let id: ProjectId = self.sidebar.project.as_deref()?.parse().ok()?;
        self.tasks.project(id)
    }

    /// The tickets in `id`: how many, and how many are done.
    pub(super) fn project_counts(&self, id: ProjectId) -> (usize, usize) {
        let tickets = self.tasks.tasks().all().filter(|task| task.project == Some(id));
        tickets.fold((0, 0), |(all, done), task| (all + 1, done + usize::from(task.status == Status::Done)))
    }

    /// Applies a project change; a refusal is a toast. The project it made or changed.
    fn project_op(&mut self, op: Op, cx: &mut Context<Self>) -> Option<ProjectId> {
        match self.tasks.apply_project(op) {
            Ok(id) => {
                cx.notify();
                Some(id)
            }
            Err(err) => {
                super::notifications::toast(Notification::error(err.to_string()), cx);
                None
            }
        }
    }

    fn edit_project(&mut self, id: ProjectId, edit: ProjectEdit, cx: &mut Context<Self>) {
        self.project_op(Op::Update { id, edit }, cx);
    }

    pub(super) fn select_project(&mut self, id: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        self.sidebar.tickets_page = TicketsPage::Project;
        self.sidebar.project = Some(id.key());
        self.drop_composer();
        self.show_rail(Rail::Tasks, cx);
        self.show_tickets(TicketScope::Project(id), window, cx);
        // The project itself, with no ticket open over it.
        self.clear_task_page();
        self.enter_project_tab(window, cx);
    }

    /// The tab the open project's page shows: the one it was left on, its tickets the first time.
    pub(super) fn project_tab(&self) -> ProjectTab {
        self.sidebar.project.as_ref().and_then(|key| self.sidebar.project_tabs.get(key)).copied().unwrap_or_default()
    }

    fn set_project_tab(&mut self, tab: ProjectTab, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.sidebar.project.clone() else { return };
        if tab == ProjectTab::default() {
            self.sidebar.project_tabs.remove(&key);
        } else {
            self.sidebar.project_tabs.insert(key, tab);
        }
        self.enter_project_tab(window, cx);
    }

    /// Drops what was being typed in place, and gives the keys to what the tab shows.
    fn enter_project_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.projects_page.name = None;
        self.projects_page.date = None;
        self.projects_page.milestone = None;
        if self.project_tab() == ProjectTab::Tickets {
            self.focus_board(window, cx);
        } else {
            self.root_focus.focus(window, cx);
        }
        cx.notify();
    }

    /// The project page's tabs, in the row above what they show.
    pub(super) fn project_tabs(&self, id: ProjectId, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let shown = self.project_tab();
        let (tickets, _) = self.project_counts(id);
        [
            (ProjectTab::Tickets, "project-tab-tickets", "Tickets", "Project tickets", Some(tickets)),
            (ProjectTab::Overview, "project-tab-overview", "Overview", "Project overview", None),
            (ProjectTab::Updates, "project-tab-updates", "Updates", "Project updates", None),
        ]
        .into_iter()
        .map(|(tab, element, label, name, count)| {
            let selected = tab == shown;
            h_flex()
                .id(element)
                .role(gpui::Role::Button)
                .aria_label(name)
                .flex_none()
                .px_3()
                .h_7()
                .gap_1p5()
                .rounded_full()
                .border_1()
                .border_color(if selected { theme.secondary } else { theme.border })
                .tab_index(0)
                .cursor_pointer()
                .text(Text::Sm, cx)
                .when(selected, |tab| tab.bg(theme.secondary).text_color(theme.secondary_foreground))
                .when(!selected, |tab| tab.text_color(theme.muted_foreground).hover(|style| style.bg(theme.secondary)))
                .on_click(cx.listener(move |this, _, window, cx| this.set_project_tab(tab, window, cx)))
                .child(label)
                .children(count.map(|count| {
                    div()
                        .text(Text::Xs, cx)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(count.to_string()))
                }))
                .into_any_element()
        })
        .collect()
    }

    // ---- making a project ----

    /// Starts the name of a new project, for Linear's team `team` (an id) or local.
    pub(super) fn start_new_project(&mut self, team: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.show_all_projects(window, cx);
        if let Some((input, _)) = &self.projects_page.new {
            self.projects_page.new_team = team;
            input.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return;
        }
        self.projects_page.new_team = team;
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Project name"));
        let events = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.commit_new_project(input, window, cx),
            InputEvent::Blur => {
                this.projects_page.new = None;
                this.projects_page.new_team = None;
                cx.notify();
            }
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.projects_page.new = Some((input, events));
        cx.notify();
    }

    fn commit_new_project(&mut self, input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Self>) {
        let name = input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let host = self
            .projects_page
            .new_team
            .clone()
            .map(|team| Box::new(NewHost { host: Some(Host::Linear), team, ..NewHost::default() }));
        let new = NewProject { name: name.clone(), host, ..NewProject::default() };
        if let Some(id) = self.project_op(Op::Create(new), cx) {
            self.projects_page.new = None;
            self.projects_page.new_team = None;
            self.select_project(id, window, cx);
            super::notifications::toast(Notification::success(format!("Made {id} {name}")), cx);
        }
    }

    // ---- the open project ----

    fn start_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.open_project().map(|project| project.name.clone()) else { return };
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Project name");
            input.set_value(name, window, cx);
            input
        });
        let events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit_name(cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.projects_page.name = Some((input, events));
        cx.notify();
    }

    fn commit_name(&mut self, cx: &mut Context<Self>) {
        let Some((input, _)) = self.projects_page.name.take() else { return };
        let name = input.read(cx).value().trim().to_owned();
        if let Some(project) = self.open_project()
            && !name.is_empty()
            && name != project.name
        {
            let id = project.id;
            self.edit_project(id, ProjectEdit { name: Some(name), ..ProjectEdit::default() }, cx);
        }
        cx.notify();
    }

    fn start_date(&mut self, field: DateField, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.open_project() else { return };
        let current = match field {
            DateField::Start => project.start,
            DateField::Target => project.target,
        };
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("2027-01-15");
            if let Some(date) = current {
                input.set_value(date.to_string(), window, cx);
            }
            input
        });
        let events = cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let text = input.read(cx).value().trim().to_owned();
                this.projects_page.date = None;
                this.set_date_text(field, &text, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.projects_page.date = Some((field, input, events));
        cx.notify();
    }

    /// Sets a date from what was typed: empty clears it.
    fn set_date_text(&mut self, field: DateField, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            self.set_date(field, None, cx);
            return;
        }
        match text.parse::<Date>() {
            Ok(date) => self.set_date(field, Some(date), cx),
            Err(_) => super::notifications::toast(
                Notification::error(format!("A date is written 2027-01-15, not {text:?}")),
                cx,
            ),
        }
        cx.notify();
    }

    fn set_date(&mut self, field: DateField, date: Option<Date>, cx: &mut Context<Self>) {
        let Some(id) = self.open_project().map(|project| project.id) else { return };
        let mut edit = ProjectEdit::default();
        match field {
            DateField::Start => edit.start = Some(date),
            DateField::Target => edit.target = Some(date),
        }
        self.edit_project(id, edit, cx);
    }

    fn set_lead(&mut self, lead: Option<Party>, cx: &mut Context<Self>) {
        if let Some(id) = self.open_project().map(|project| project.id) {
            self.edit_project(id, ProjectEdit { lead: Some(lead), ..ProjectEdit::default() }, cx);
        }
    }

    fn set_status(&mut self, status: ProjectStatus, cx: &mut Context<Self>) {
        if let Some(id) = self.open_project().map(|project| project.id) {
            self.edit_project(id, ProjectEdit { status: Some(status), ..ProjectEdit::default() }, cx);
        }
    }

    fn archive_project(&mut self, archive: bool, cx: &mut Context<Self>) {
        let Some((id, name)) = self.open_project().map(|project| (project.id, project.name.clone())) else { return };
        let op = if archive { Op::Archive(id) } else { Op::Restore(id) };
        if self.project_op(op, cx).is_some() {
            let said = if archive { "Archived" } else { "Restored" };
            super::notifications::toast(Notification::success(format!("{said} {name}")), cx);
        }
    }

    /// Puts the description box on the open project: made for a project newly open, and brought up
    /// to date when the project changed elsewhere and nothing is being typed.
    fn sync_description(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, text)) = self.open_project().map(|project| (project.id, project.description.clone())) else {
            self.projects_page.description = None;
            return;
        };
        if let Some(held) = &mut self.projects_page.description
            && held.project == id
        {
            let typed = held.input.read(cx).value().to_string();
            if held.held != text && typed == held.held {
                held.held.clone_from(&text);
                let dirs = [FileStore::app().project_dir(id)];
                let content = editor_content(&text, &dirs, &crate::tasks::hosted_files(cx));
                held.input.update(cx, |input, cx| input.set_value(content, window, cx));
            }
            return;
        }
        let dirs = [FileStore::app().project_dir(id)];
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(3, 16).placeholder("Add description…");
            input.set_value(editor_content(&text, &dirs, &crate::tasks::hosted_files(cx)), window, cx);
            input
        });
        let events = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Blur) {
                this.commit_description(input, cx);
            }
        });
        self.projects_page.description = Some(Description { project: id, input, held: text, _events: events });
    }

    fn commit_description(&mut self, input: &Entity<TextareaState>, cx: &mut Context<Self>) {
        let text = input.read(cx).value().trim_end().to_owned();
        let Some(held) = &mut self.projects_page.description else { return };
        let id = held.project;
        if text == held.held.trim_end() {
            return;
        }
        held.held.clone_from(&text);
        self.edit_project(id, ProjectEdit { description: Some(text), ..ProjectEdit::default() }, cx);
    }

    // ---- updates ----

    /// Applies a project update change; a refusal is a toast. Whether it was made.
    fn update_op(&mut self, op: project_updates::Op, cx: &mut Context<Self>) -> bool {
        match self.tasks.apply_project_update(op) {
            Ok(_) => {
                cx.notify();
                true
            }
            Err(err) => {
                super::notifications::toast(Notification::error(err.to_string()), cx);
                false
            }
        }
    }

    /// Opens the box for a new update, or for `editing`: its text and health.
    fn open_composer(&mut self, editing: Option<ProjectUpdateId>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.open_project().map(|project| project.id) else { return };
        if let Some(composer) = &self.projects_page.composer
            && composer.editing == editing
        {
            composer.input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        let (body, health) = match editing {
            Some(id) => match self.tasks.project_updates(project).find(|update| update.id == id) {
                Some(update) => (update.body.clone(), update.health),
                None => return,
            },
            None => (String::new(), self.tasks.project_health(project).unwrap_or(Health::OnTrack)),
        };
        self.drop_composer();
        let dirs = Editor::ProjectUpdate(project).dirs(&FileStore::app());
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(3, 16).placeholder("Write an update…");
            input.set_value(editor_content(&body, &dirs, &crate::tasks::hosted_files(cx)), window, cx);
            input
        });
        let events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { secondary: true, .. }) {
                this.commit_composer(cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.projects_page.composer = Some(Composer { project, editing, health, input, _events: events });
        cx.notify();
    }

    fn set_composer_health(&mut self, health: Health, cx: &mut Context<Self>) {
        if let Some(composer) = &mut self.projects_page.composer {
            composer.health = health;
            cx.notify();
        }
    }

    /// Posts the new update, or saves the edited one, and closes the box; a refusal leaves it open.
    fn commit_composer(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.open_project().map(|project| project.id) else { return };
        let Some(composer) = &self.projects_page.composer else { return };
        let body = composer.input.read(cx).value().to_string();
        let (editing, health) = (composer.editing, composer.health);
        let text = body.clone();
        let (op, said) = match editing {
            Some(id) => (project_updates::Op::Edit { id, body: Some(body), health: Some(health) }, "Saved update"),
            None => (project_updates::Op::Post { project, body, health }, "Posted update"),
        };
        if self.update_op(op, cx) {
            // The files it shows are kept with the project as it's saved.
            let (store, editor) = (FileStore::app(), Editor::ProjectUpdate(project));
            if let Err(err) = store.post(&editor.draft(), &store.project_dir(project), &[&text]) {
                tracing::error!("Could not keep the files of an update of {project}: {err}");
            }
            self.drop_composer();
            super::notifications::toast(Notification::success(said), cx);
        }
    }

    fn delete_update(&mut self, id: ProjectUpdateId, cx: &mut Context<Self>) {
        if self.update_op(project_updates::Op::Delete(id), cx) {
            if self.projects_page.composer.as_ref().is_some_and(|composer| composer.editing == Some(id)) {
                self.drop_composer();
            }
            let view = cx.weak_entity();
            let note = Notification::success("Deleted update").action(move |_, _, _| {
                let view = view.clone();
                Button::new("project-update-undo").label("Undo").small().ghost().on_click(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.restore_update(id, cx));
                    window.clear_notifications(cx);
                })
            });
            super::notifications::toast(note, cx);
        }
    }

    fn restore_update(&mut self, id: ProjectUpdateId, cx: &mut Context<Self>) {
        if self.update_op(project_updates::Op::Restore(id), cx) {
            super::notifications::toast(Notification::success("Restored update"), cx);
        }
    }

    /// The update box's text, while it's open on project `id`.
    pub(super) fn update_input(&self, id: ProjectId) -> Option<Entity<TextareaState>> {
        let composer = self.projects_page.composer.as_ref().filter(|composer| composer.project == id)?;
        Some(composer.input.clone())
    }

    /// Closes the update box, and drops the files that waited for its text.
    pub(super) fn drop_composer(&mut self) {
        if let Some(composer) = self.projects_page.composer.take() {
            Editor::ProjectUpdate(composer.project).discard(&FileStore::app());
        }
    }

    /// The box an update is written or edited in.
    fn render_composer(composer: &Composer, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let view = cx.weak_entity();
        let current = composer.health;
        let (glyph, color) = health_icon(current, cx);
        let healths: Vec<(Health, IconName, Hsla)> = Health::ALL
            .into_iter()
            .map(|health| {
                let (glyph, color) = health_icon(health, cx);
                (health, glyph, color)
            })
            .collect();
        let editing = composer.editing.is_some();
        v_flex()
            .id("project-update-composer")
            .w_full()
            .gap_2()
            .p_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                cx.stop_propagation();
                this.drop_composer();
                cx.notify();
            }))
            .child(
                takes_files(
                    div().id("project-update-text").rounded_md().border_1().border_color(gpui::transparent_black()),
                    Editor::ProjectUpdate(composer.project),
                    view.clone(),
                )
                .child(task_files::textarea(&composer.input).appearance(false)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("project-update-health")
                            .ghost()
                            .small()
                            .accessibility_label(format!("Update health: {}", current.label()))
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(icon(glyph, IconSize::Sm).text_color(color))
                                    .child(current.label()),
                            )
                            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut menu, _, _| {
                                for (health, glyph, color) in &healths {
                                    let (view, health) = (view.clone(), *health);
                                    menu = menu.item(
                                        PopupMenuItem::new(health.label())
                                            .icon(icon(*glyph, IconSize::Sm).text_color(*color))
                                            .checked(health == current)
                                            .on_click(move |_, _, cx| {
                                                let _ =
                                                    view.update(cx, |this, cx| this.set_composer_health(health, cx));
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(attach_button(
                        Editor::ProjectUpdate(composer.project),
                        "project-update-attach",
                        cx.weak_entity(),
                    ))
                    .child(div().flex_1())
                    .child(Button::new("project-update-cancel").label("Cancel").ghost().small().on_click(cx.listener(
                        |this, _, _, cx| {
                            this.drop_composer();
                            cx.notify();
                        },
                    )))
                    .child(
                        Button::new("project-update-post")
                            .label(if editing { "Save" } else { "Post" })
                            .primary()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| this.commit_composer(cx))),
                    ),
            )
            .into_any_element()
    }

    /// One update: its health, who wrote it and when, a menu, and the text.
    fn render_update(&self, update: &ProjectUpdate, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = update.id;
        let (glyph, color) = health_icon(update.health, cx);
        let view = cx.weak_entity();
        let when = full_time(update.edited.unwrap_or(update.created));
        v_flex()
            .id(SharedString::from(format!("project-update-{}", id.key())))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(format!("{} update {}", update.health.label(), id)))
            .w_full()
            .gap_1()
            .p_2()
            .rounded_lg()
            .bg(theme.secondary)
            .child(
                h_flex()
                    .gap_2()
                    .child(icon(glyph, IconSize::Sm).text_color(color))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(update.health.label()))
                    .child(
                        div()
                            .id(SharedString::from(format!("project-update-time-{}", id.key())))
                            .min_w_0()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .tooltip(move |window, cx| Tooltip::new(when.clone()).build(window, cx))
                            .child(SharedString::from(format!(
                                "{} · {}",
                                self.party_name(&update.author),
                                update_time(update)
                            ))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(SharedString::from(format!("project-update-menu-{}", id.key())))
                            .icon(icon(IconName::Ellipsis, IconSize::Sm))
                            .ghost()
                            .small()
                            .accessibility_label(SharedString::from(format!("Options for {id}")))
                            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                                let (edit, delete) = (view.clone(), view.clone());
                                menu.item(
                                    PopupMenuItem::new("Edit").icon(icon(IconName::Pencil, IconSize::Sm)).on_click(
                                        move |_, window, cx| {
                                            let _ =
                                                edit.update(cx, |this, cx| this.open_composer(Some(id), window, cx));
                                        },
                                    ),
                                )
                                .item(
                                    PopupMenuItem::new("Delete").icon(icon(IconName::Trash, IconSize::Sm)).on_click(
                                        move |_, _, cx| {
                                            let _ = delete.update(cx, |this, cx| this.delete_update(id, cx));
                                        },
                                    ),
                                )
                            }),
                    ),
            )
            .child(div().w_full().line_height(gpui::relative(1.4)).child(attachments::task_text(
                &format!("project-update-body-{}", id.key()),
                &update.body,
                &FileStore::app().project_dir(update.project),
                &[],
                cx,
            )))
            .into_any_element()
    }

    /// The Updates section: the heading with Post update, the box when open, the updates.
    fn render_updates(&self, project: ProjectId, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let updates: Vec<&ProjectUpdate> = self.tasks.project_updates(project).collect();
        let heading = SharedString::from(format!("Updates · {}", updates.len()));
        let composer = self.projects_page.composer.as_ref();
        let cards: Vec<AnyElement> = updates
            .into_iter()
            .map(|update| match composer {
                Some(composer) if composer.editing == Some(update.id) => Self::render_composer(composer, cx),
                _ => self.render_update(update, cx),
            })
            .collect();
        v_flex()
            .id("project-updates")
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted_foreground).child(heading))
                    .child(
                        Button::new("project-post-update")
                            .icon(icon(IconName::Plus, IconSize::Sm))
                            .label("Post update")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _, window, cx| this.open_composer(None, window, cx))),
                    ),
            )
            .children(
                composer
                    .filter(|composer| composer.editing.is_none())
                    .map(|composer| Self::render_composer(composer, cx)),
            )
            .children(cards)
            .into_any_element()
    }

    // ---- a project's marks, in the sidebar and the list ----

    pub(super) fn project_mark(project: &Project, cx: &gpui::App) -> AnyElement {
        let (glyph, color) = project_icon(project.status, cx);
        icon(glyph, IconSize::Sm).text_color(color).into_any_element()
    }

    /// The mark of the tracker a project is on. Where Linear is in play its slot is always there,
    /// so a project made or moved there doesn't shift its row.
    pub(super) fn project_host_slot(&self, project: &Project, cx: &mut Context<Self>) -> Option<AnyElement> {
        let slot = !self.linear_teams(cx).is_empty() || self.tasks.projects().iter().any(|p| p.remote.is_some());
        let mark = project.remote.as_ref().map(|remote| host_mark(remote.host, cx));
        slot.then(|| mark_slot(div().children(mark)).into_any_element())
    }

    pub(super) fn project_health_mark(&self, id_prefix: &str, id: ProjectId, cx: &gpui::App) -> Option<AnyElement> {
        let health = self.tasks.project_health(id)?;
        let (glyph, color) = health_icon(health, cx);
        Some(
            div()
                .id(SharedString::from(format!("{id_prefix}-{}", id.key())))
                .flex_none()
                .role(gpui::Role::Image)
                .aria_label(SharedString::from(format!("Project health: {}", health.label())))
                .child(icon(glyph, IconSize::Sm).text_color(color))
                .into_any_element(),
        )
    }

    /// The list's New project: with Linear connected, a menu of where the project is made.
    pub(super) fn new_project_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let teams = self.linear_teams(cx);
        let button = Button::new("projects-new")
            .icon(icon(IconName::Plus, IconSize::Sm))
            .label("New project")
            .ghost()
            .small()
            .accessibility_label("New project");
        if teams.is_empty() {
            return button
                .on_click(cx.listener(|this, _, window, cx| this.start_new_project(None, window, cx)))
                .into_any_element();
        }
        let view = cx.weak_entity();
        button
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                let local = view.clone();
                let menu = menu.item(PopupMenuItem::new("Local").on_click(move |_, window, cx| {
                    let _ = local.update(cx, |this, cx| this.start_new_project(None, window, cx));
                }));
                teams.iter().fold(menu, |menu, team| {
                    let (view, id) = (view.clone(), team.id.clone());
                    menu.item(PopupMenuItem::new(format!("Linear · {}", team.key)).on_click(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| this.start_new_project(Some(id.clone()), window, cx));
                    }))
                })
            })
            .into_any_element()
    }

    /// "Move to Linear…" in a local project's top bar: a menu of the teams that are on.
    fn move_project_button(&self, id: ProjectId, cx: &mut Context<Self>) -> AnyElement {
        let teams = self.linear_teams(cx);
        let view = cx.weak_entity();
        Button::new("project-move-to-linear")
            .icon(host_icon(Host::Linear).size(IconSize::Sm.px()))
            .ghost()
            .small()
            .accessibility_label("Move to Linear…")
            .tooltip("Move to Linear…")
            .dropdown_menu_with_anchor(gpui::Anchor::BottomRight, move |menu, _, _| {
                teams.iter().fold(menu, |menu, team| {
                    let (view, team_id) = (view.clone(), team.id.clone());
                    menu.item(PopupMenuItem::new(format!("{} · {}", team.key, team.name)).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |this, cx| this.move_project_to_linear(id, &team_id, cx));
                    }))
                })
            })
            .into_any_element()
    }

    fn move_project_to_linear(&mut self, id: ProjectId, team: &str, cx: &mut Context<Self>) {
        if self.project_op(Op::MoveToLinear { id, team: team.to_owned() }, cx).is_some() {
            super::notifications::toast(Notification::success(format!("Moved {id} to Linear")), cx);
        }
    }

    // ---- the top bar and the page ----

    /// The top bar: the screen's name, then the open project's, with what's done to the project.
    pub(super) fn render_projects_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let open = self.open_project().map(|project| (project.id, project.name.clone(), project.archived));
        // A hosted project is already there; a local one can move when Linear has a team on.
        let movable = self.open_project().filter(|project| project.remote.is_none() && !project.archived).map(|p| p.id);
        let movable = movable.filter(|_| !self.linear_teams(cx).is_empty());
        let searching = self.project_tab() == ProjectTab::Tickets;
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl_4()
            .pr_2()
            .gap_2()
            .text(Text::Sm, cx)
            .child(
                Button::new("project-crumb-projects")
                    .icon(icon(IconName::Boxes, IconSize::Sm))
                    .label("Projects")
                    .link()
                    .text_color(theme.muted_foreground)
                    .small()
                    .min_h_7()
                    .accessibility_label("Back to projects")
                    .on_click(cx.listener(|this, _, window, cx| this.show_all_projects(window, cx))),
            )
            .when_some(open.clone(), |bar, (_, name, _)| {
                bar.child(icon(IconName::ChevronRight, IconSize::Sm).text_color(theme.muted_foreground))
                    .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(name)))
            })
            .child(div().flex_1())
            .when(searching, |bar| {
                bar.child(
                    div().w(px(240.)).min_w_0().child(
                        Input::new(&self.sidebar_search[&Rail::Tasks])
                            .small()
                            .cleanable(true)
                            .prefix(icon(IconName::Search, IconSize::Sm).text_color(theme.muted_foreground)),
                    ),
                )
            })
            .when_some(open, |bar, (id, _, archived)| {
                bar.child(
                    Button::new("project-new-ticket")
                        .icon(icon(IconName::Plus, IconSize::Sm))
                        .label("New ticket")
                        .ghost()
                        .small()
                        .tooltip("New ticket (N)")
                        .on_click(cx.listener(move |this, _, window, cx| this.new_ticket_in(id, window, cx))),
                )
                .children(movable.map(|id| self.move_project_button(id, cx)))
                .child(
                    Button::new("project-archive")
                        .icon(icon(if archived { IconName::ArchiveRestore } else { IconName::Archive }, IconSize::Sm))
                        .ghost()
                        .small()
                        .accessibility_label(if archived { "Restore project" } else { "Archive project" })
                        .tooltip(if archived { "Restore project" } else { "Archive project" })
                        .on_click(cx.listener(move |this, _, _, cx| this.archive_project(!archived, cx))),
                )
                .child(pane_toggle(Pane::ProjectProperties, Side::Right, "project properties"))
            })
            .into_any_element()
    }

    /// The open project's page: the tab shown, with the properties beside it. A ticket open on
    /// its Tickets tab, or the new ticket form expanded, takes the whole page.
    pub(super) fn render_projects_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.sync_description(window, cx);
        let open = self.open_project().filter(|_| self.tickets_page() == TicketsPage::Project).cloned();
        let Some(project) = open else {
            return self.render_new_task_page(cx).unwrap_or_else(|| self.render_projects_list(cx));
        };
        let tab = self.project_tab();
        // A ticket opened from any tab covers the page; going back shows the tab again.
        if self.task_page_open().is_some() {
            return self.render_tasks_main(window, cx);
        }
        if let Some(page) = self.render_new_task_page(cx) {
            return page;
        }
        let theme = cx.theme().clone();
        let main = match tab {
            ProjectTab::Tickets => self.render_tasks_main(window, cx),
            ProjectTab::Overview => self.render_overview(&project, cx),
            ProjectTab::Updates => {
                let updates = self.render_updates(project.id, cx);
                self.render_column_tab(project.id, tab, updates, cx)
            }
        };
        let split = project_properties(window, cx);
        h_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_start()
            .child(h_flex().flex_1().min_w_0().h_full().child(main))
            .when(pane_visible(Pane::ProjectProperties), |row| {
                row.child(
                    div()
                        .id("project-properties")
                        .w(split.width)
                        .flex_none()
                        .h_full()
                        .overflow_y_scroll()
                        .bg(theme.background)
                        .border_l_1()
                        .border_color(theme.border)
                        .child(self.render_project_properties(&project, cx)),
                )
                .child(split.handle(window, cx, None))
            })
            .into_any_element()
    }

    /// Overview or Updates: the tabs, then `content` in one column, scrolled where it was left.
    fn render_column_tab(
        &mut self,
        id: ProjectId,
        tab: ProjectTab,
        content: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let tabs = self.project_tabs(id, cx);
        let name = if tab == ProjectTab::Updates { "updates" } else { "overview" };
        let key = format!("project-page:{name}:{}", id.key());
        let scroll = self
            .projects_page
            .scrolls
            .entry(key.clone())
            .or_insert_with(|| {
                let scroll = ScrollHandle::new();
                let saved: Option<Anchor> = super::places::store().read(|state| state.scroll.get(&key).copied());
                if let Some(anchor) = saved {
                    scroll.set_offset(gpui::point(px(0.), px(-anchor.offset)));
                }
                scroll
            })
            .clone();
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme.background)
            .child(h_flex().flex_none().h_11().px_4().gap_1p5().border_b_1().border_color(theme.border).children(tabs))
            .child(
                div().id(SharedString::from(key)).flex_1().min_h_0().overflow_y_scroll().track_scroll(&scroll).child(
                    v_flex()
                        .w_full()
                        .max_w(px(COLUMN_WIDTH))
                        .mx_auto()
                        .px_6()
                        .py_8()
                        .gap_6()
                        .text(Text::Sm, cx)
                        .child(content),
                ),
            )
            .into_any_element()
    }

    /// The name and description, edited in place, and the latest update.
    fn render_overview(&mut self, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = project.id;
        let title = match &self.projects_page.name {
            Some((input, _)) => div()
                .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                    cx.stop_propagation();
                    this.projects_page.name = None;
                    cx.notify();
                }))
                .child(Input::new(input).large())
                .into_any_element(),
            None => div()
                .id("project-title")
                .role(gpui::Role::Button)
                .aria_label("Edit project name")
                .h_9()
                .truncate()
                .text(Text::Xl, cx)
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_text()
                .on_click(cx.listener(|this, _, window, cx| this.start_name(window, cx)))
                .child(SharedString::from(project.name.clone()))
                .into_any_element(),
        };
        let description =
            self.projects_page.description.as_ref().map(|held| {
                div().id("project-description").w_full().child(Textarea::new(&held.input).appearance(false))
            });
        let latest = self.tasks.project_updates(id).next().map(|update| match &self.projects_page.composer {
            Some(composer) if composer.editing == Some(update.id) => Self::render_composer(composer, cx),
            _ => self.render_update(update, cx),
        });
        let none = latest.is_none();
        let content = v_flex()
            .gap_6()
            .child(title)
            .children(description)
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child("Latest update"),
                    )
                    .children(latest)
                    .when(none, |section| section.child(div().text_color(theme.muted_foreground).child("No updates"))),
            )
            .into_any_element();
        self.render_column_tab(id, ProjectTab::Overview, content, cx)
    }

    /// The column beside every tab: the project's properties, then its milestones.
    fn render_project_properties(&self, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let id = project.id;
        let row = || h_flex().flex_none().min_h_8().items_center();
        let host = project.remote.as_ref().map(|remote| {
            row().px_2().child(host_chip(
                SharedString::from(format!("project-host-{}", id.key())).into(),
                remote,
                remote.host.label(),
            ))
        });
        v_flex()
            .px_3()
            .py_6()
            .gap_6()
            .text(Text::Sm, cx)
            .child(
                v_flex()
                    .child(property_heading("Properties", cx))
                    .children(host)
                    .child(row().child(Self::status_chip(project, cx)))
                    .child(row().child(Self::health_chip(self.tasks.project_health(id), cx)))
                    .child(row().child(self.lead_chip(project, cx)))
                    .child(row().child(self.date_chip(DateField::Start, project.start, cx)))
                    .child(row().child(self.date_chip(DateField::Target, project.target, cx))),
            )
            .child(self.render_milestones(project, cx))
            .into_any_element()
    }

    /// A chip that opens a menu: a mark and a label.
    fn chip_button(
        id: &'static str,
        mark: impl IntoElement,
        label: impl Into<SharedString>,
        muted: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let theme = cx.theme().clone();
        let label: SharedString = label.into();
        Button::new(id).ghost().small().accessibility_label(label.clone()).child(
            h_flex()
                .gap_1p5()
                .child(mark)
                .child(div().when(muted, |text| text.text_color(theme.muted_foreground)).child(label)),
        )
    }

    /// The project's health, as its latest update gave it: a mark and a label, nothing to open.
    /// Its row is there before there's one, so posting the first update moves nothing.
    fn health_chip(health: Option<Health>, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let (glyph, color) = health.map_or((IconName::CircleDashed, muted), |health| health_icon(health, cx));
        h_flex()
            .id("project-health")
            .h_6()
            .items_center()
            .px_2()
            .gap_1p5()
            .when_some(health, |chip, health| {
                chip.role(gpui::Role::Image)
                    .aria_label(SharedString::from(format!("Project health: {}", health.label())))
            })
            .child(icon(glyph, IconSize::Sm).text_color(color))
            .child(match health {
                Some(health) => div().child(health.label()),
                None => div().text_color(muted).child("No health"),
            })
            .into_any_element()
    }

    fn status_chip(project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let (glyph, color) = project_icon(project.status, cx);
        let view = cx.weak_entity();
        let current = project.status;
        let theme_icons: Vec<(ProjectStatus, IconName, Hsla)> = ProjectStatus::ALL
            .into_iter()
            .map(|status| {
                let (glyph, color) = project_icon(status, cx);
                (status, glyph, color)
            })
            .collect();
        Self::chip_button(
            "project-status",
            icon(glyph, IconSize::Sm).text_color(color),
            project.status.label(),
            false,
            cx,
        )
        .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut menu, _, _| {
            for (status, glyph, color) in &theme_icons {
                let (view, status) = (view.clone(), *status);
                menu = menu.item(
                    PopupMenuItem::new(status.label())
                        .icon(icon(*glyph, IconSize::Sm).text_color(*color))
                        .checked(status == current)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| this.set_status(status, cx));
                        }),
                );
            }
            menu
        })
        .into_any_element()
    }

    fn lead_chip(&self, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let view = cx.weak_entity();
        let label = project.lead.as_ref().map_or_else(|| "Lead".to_owned(), |lead| self.party_name(lead));
        let current = project.lead.clone();
        let people: Vec<(Party, String)> = self
            .people_and_bots()
            .into_iter()
            .map(|party| {
                let name = self.party_name(&party);
                (party, name)
            })
            .collect();
        let mark = match &project.lead {
            Some(lead) => self.party_mark(lead, IconSize::Md, cx),
            None => icon(IconName::CircleUser, IconSize::Sm).text_color(theme.muted_foreground).into_any_element(),
        };
        let repo = self.workspace.active().map(std::path::Path::to_path_buf);
        Self::chip_button("project-lead", mark, label, project.lead.is_none(), cx)
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut menu, _, _| {
                let none = view.clone();
                menu = menu.item(PopupMenuItem::new("No lead").checked(current.is_none()).on_click(move |_, _, cx| {
                    let _ = none.update(cx, |this, cx| this.set_lead(None, cx));
                }));
                for (party, name) in &people {
                    let (view, chosen) = (view.clone(), party.clone());
                    let item = party_menu_item(party.clone(), name.clone(), repo.clone());
                    menu = menu.item(item.checked(current.as_ref() == Some(party)).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |this, cx| this.set_lead(Some(chosen.clone()), cx));
                    }));
                }
                menu
            })
            .into_any_element()
    }

    fn date_chip(&self, field: DateField, date: Option<Date>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        // The slot keeps its width while the date is typed, so nothing around it moves.
        let slot = || h_flex().w(px(160.)).flex_none();
        if let Some((typing, input, _)) = &self.projects_page.date
            && *typing == field
        {
            return slot()
                .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                    cx.stop_propagation();
                    this.projects_page.date = None;
                    cx.notify();
                }))
                .child(Input::new(input).small())
                .into_any_element();
        }
        let view = cx.weak_entity();
        let id = match field {
            DateField::Start => "project-start",
            DateField::Target => "project-target",
        };
        let label = date.map_or_else(|| field.label().to_owned(), |date| date.to_string());
        slot()
            .child(
                Self::chip_button(
                    id,
                    icon(IconName::CalendarDays, IconSize::Sm).text_color(theme.muted_foreground),
                    label,
                    date.is_none(),
                    cx,
                )
                .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |mut menu, _, _| {
                    // Local time: today is the date on the user's clock.
                    let now = today();
                    let presets =
                        [("Today", now), ("End of week", end_of_week(now)), ("End of month", end_of_month(now))];
                    for (name, preset) in presets {
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new(name).on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| this.set_date(field, Some(preset), cx));
                        }));
                    }
                    let typing = view.clone();
                    menu = menu.item(PopupMenuItem::new("Type a date…").on_click(move |_, window, cx| {
                        let _ = typing.update(cx, |this, cx| this.start_date(field, window, cx));
                    }));
                    if date.is_some() {
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new("Clear").on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| this.set_date(field, None, cx));
                        }));
                    }
                    menu
                }),
            )
            .into_any_element()
    }
}
