//! A task's properties as chips, each opening a searchable picker, as in
//! Linear: status, priority, assignee, project,
//! blockers and watchers, and what Run runs a ticket on. The same chips set the
//! properties of a task on its page and of a new task in its dialog.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_component::popover::Popover;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use serde::{Deserialize, Serialize};

use super::board::status_icon;
use super::models::{From, Group, Section, SignIn};
use super::person_card::Whose;
use super::sidebar::{matches_query, path_name};
use super::workspace::WorkspaceView;
use crate::app_usage::ran;
use crate::ui::assets::{agent_icon, provider_icon};
use crate::ui::avatar::face;
use crate::ui::icons::{IconName, icon};
use crate::ui::outcomes::{Outcome, say};
use crate::ui::parts::{fact_name, heading_button};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Text, space};
use ar_agents::{AgentKind, Provider};
use ar_data::app_usage::{Command, How};
use ar_tasks::{
    AgentChange, AgentSpec, Assignee, Edit, EstimateScale, LabelId, MilestoneId, Op, Party, Priority, ProjectId,
    Remote, Status, Task, TaskId,
};

/// A property a chip shows and its picker sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Status,
    Priority,
    Assignee,
    /// What its agent runs on, picked as it's started (on a ticket's page only: [`super::run`]).
    Run,
    Repo,
    /// The project it's part of.
    Project,
    /// The milestone of its project it's in (on a ticket's page only).
    Milestone,
    /// How big it is, on its team's scale (on a ticket's page only).
    Estimate,
    Labels,
    BlockedBy,
    Blocking,
    /// The people and bots who watch a task (on its page only).
    Watchers,
    /// Where a new ticket is made: here, or on Linear in a team (in its dialog only).
    Host,
    /// Which of a ticket's unset properties to set (on its page only).
    Add,
    /// Whom the person of the open hover card is ([`super::person_card`]).
    Person,
}

/// The properties a ticket's page shows only once they're set, as Add property offers them.
const OPTIONAL: [(Field, &str, IconName); 7] = [
    (Field::Labels, "Labels", IconName::Tag),
    (Field::Project, "Project", IconName::Cube),
    (Field::Milestone, "Milestone", IconName::Milestone),
    (Field::Estimate, "Estimate", IconName::Gauge),
    (Field::Watchers, "Watchers", IconName::Eye),
    (Field::BlockedBy, "Blocked by", IconName::Hand),
    (Field::Blocking, "Blocking", IconName::CircleSlash),
];

impl Field {
    /// The command its key runs on a ticket's page, if it has one.
    pub(super) fn command(self) -> Option<Command> {
        Some(match self {
            Self::Status => Command::TicketStatus,
            Self::Priority => Command::TicketPriority,
            Self::Assignee => Command::TicketAssignee,
            Self::Run => Command::TicketRun,
            Self::Project => Command::TicketProject,
            Self::Milestone => Command::TicketMilestone,
            Self::Labels => Command::TicketLabels,
            Self::Repo
            | Self::Estimate
            | Self::BlockedBy
            | Self::Blocking
            | Self::Watchers
            | Self::Host
            | Self::Add
            | Self::Person => {
                return None;
            }
        })
    }

    fn disabled_on(self, view: &WorkspaceView, task: &Task, cx: &App) -> Option<SharedString> {
        if self == Self::Run {
            return view.run_state(task, cx)?.err().map(Into::into);
        }
        let remote = task.remote.as_ref()?;
        match self {
            Self::Run | Self::Repo | Self::Project | Self::Add | Self::Person => None,
            // A Linear ticket's relations and watchers sync with Linear, or stay here where it can't hold them.
            Self::BlockedBy | Self::Blocking | Self::Watchers if remote.host == ar_tasks::Host::Linear => None,
            Self::Estimate => {
                let scale = view.estimate_scale_of(task, cx);
                if scale.is_used() {
                    view.hosted_edit_reason(task, cx)
                } else {
                    Some(format!("{} doesn't use estimates", view.linear_team_key(remote.scope.as_deref()?, cx)).into())
                }
            }
            Self::BlockedBy | Self::Blocking | Self::Watchers => {
                Some(format!("Make this change on {}", remote.host.label()).into())
            }
            Self::Host => Some("A ticket's host is chosen when it's made".into()),
            Self::Status | Self::Priority | Self::Assignee | Self::Milestone | Self::Labels => {
                view.hosted_edit_reason(task, cx)
            }
        }
    }

    /// The picker's search placeholder.
    fn prompt(self) -> &'static str {
        match self {
            Self::Status => "Change status…",
            Self::Priority => "Set priority…",
            Self::Assignee => "Assign to…",
            Self::Run => "Run with…",
            Self::Repo => "Move to repo…",
            Self::Project => "Add to project…",
            Self::Milestone => "Set milestone…",
            Self::Estimate => "Set estimate…",
            Self::Labels => "Add labels…",
            Self::BlockedBy => "Blocked by…",
            Self::Blocking => "Blocking…",
            Self::Watchers => "Change watchers…",
            Self::Host => "Create in…",
            Self::Add => "Add property…",
            Self::Person => "Same person as…",
        }
    }

    /// The key that opens the picker on a task's page.
    pub fn key(self) -> Option<&'static str> {
        match self {
            Self::Status => Some("S"),
            Self::Priority => Some("P"),
            Self::Assignee => Some("A"),
            Self::Run => Some("R"),
            Self::Project => Some("Shift+P"),
            Self::Milestone => Some("Shift+M"),
            Self::Labels => Some("L"),
            _ => None,
        }
    }

    /// Whether choosing leaves the picker open, for fields with several values.
    fn stays_open(self) -> bool {
        matches!(self, Self::Labels | Self::BlockedBy | Self::Blocking | Self::Watchers)
    }
}

/// Whose properties a picker sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Task(TaskId),
    /// The new task being written.
    Draft,
    /// The person of the open hover card.
    Person,
}

/// An open picker.
pub struct Picker {
    pub field: Field,
    pub target: Target,
    /// Whom it's about, on a person's hover card, and what had the keyboard before.
    pub(super) person: Option<(Whose, Option<FocusHandle>)>,
    search: Entity<InputState>,
    highlighted: usize,
    /// Whether it's under Add property, where one of a property that isn't set opens.
    added: bool,
    /// How far into Run's menu it is, each step behind a row of the one before; empty at its start.
    steps: Vec<Step>,
}

impl Picker {
    /// The entry Enter picks until another is highlighted: the first that isn't the way back.
    fn first(&self, query: &str) -> usize {
        match self.steps.last() {
            Some(Step::Model(..)) => 1,
            Some(_) if query.is_empty() => 1,
            _ => 0,
        }
    }
}

/// A list behind a row of Run's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Step {
    /// The newest models of an agent.
    Agent(AgentKind),
    /// The rest of those of one of its sections, by its name.
    Older(AgentKind, &'static str),
    /// The efforts of a model of an agent, by its id.
    Model(AgentKind, String),
}

/// The properties a new task starts with; kept in its draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Props {
    pub status: Status,
    pub priority: Priority,
    pub assignee: Assignee,
    pub repo: Option<PathBuf>,
    /// The project it's part of.
    pub in_project: Option<ProjectId>,
    /// Its project's milestone it's in (set on its page only).
    pub milestone: Option<MilestoneId>,
    /// How big it is (set on its page only).
    pub estimate: Option<u32>,
    pub labels: Vec<LabelId>,
    pub blocked_by: Vec<TaskId>,
    pub parent: Option<TaskId>,
    /// A Linear team's id when it's made in Linear; none is local. Not remembered after a create.
    pub linear_team: Option<String>,
}

impl Default for Props {
    fn default() -> Self {
        Self {
            status: Status::ToDo,
            priority: Priority::Normal,
            assignee: Assignee::Unassigned,
            repo: None,
            in_project: None,
            milestone: None,
            estimate: None,
            labels: Vec::new(),
            blocked_by: Vec::new(),
            parent: None,
            linear_team: None,
        }
    }
}

/// What choosing an entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Pick {
    Status(Status),
    Priority(Priority),
    Assignee(Assignee),
    /// Opens the picker of a property to add.
    Add(Field),
    /// Runs the ticket on this, or as it is.
    Run(Option<AgentSpec>),
    /// Opens the list behind a row of Run's menu.
    Into(Step),
    /// Back to the list before.
    Back,
    /// Nothing: it only says something.
    Note,
    SignIn(Provider),
    Repo(Option<PathBuf>),
    Project(Option<ProjectId>),
    Milestone(Option<MilestoneId>),
    Estimate(Option<u32>),
    /// Puts the labels of this name on, or takes them off.
    Label(String),
    /// Makes a label of this name and puts it on.
    NewLabel(String),
    BlockedBy(TaskId),
    Blocking(TaskId),
    /// Starts or stops `party` watching.
    Watcher(Party),
    /// Where a new ticket is made: a Linear team's id, or here.
    Host(Option<String>),
    /// They're this person, by id.
    Person(String),
}

/// What an entry shows before its label.
pub(super) enum Mark {
    None,
    Icon(IconName, Hsla),
    Agent(AgentKind),
    Provider(Provider),
    /// A person's or bot's face.
    Party(Party),
    Host(ar_tasks::Host),
    /// A label's colour.
    Dot(String),
}

/// An entry of a picker.
pub(super) struct Choice {
    /// The heading of the group it starts, if any.
    group: Option<&'static str>,
    label: String,
    mark: Mark,
    /// What tells it from another of the same name, muted after it.
    note: Option<String>,
    /// The open tasks it has, for assignees.
    count: Option<usize>,
    checked: bool,
    /// Whether it leads to more choices.
    more: bool,
    pick: Pick,
}

impl Choice {
    pub(super) fn new(label: impl Into<String>, mark: Mark, checked: bool, pick: Pick) -> Self {
        Self { group: None, label: label.into(), mark, note: None, count: None, checked, more: false, pick }
    }

    /// Something to read, in place of what there would be to pick.
    fn note(label: impl Into<String>) -> Self {
        Self::new(label, Mark::None, false, Pick::Note)
    }

    pub(super) fn group(mut self, group: &'static str) -> Self {
        self.group = Some(group);
        self
    }

    pub(super) fn known_by(mut self, note: Option<String>) -> Self {
        self.note = note;
        self
    }

    fn count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }
}

/// The entry of `choices` to pick with Enter for `highlighted`: itself, or the nearest that isn't a note.
fn pickable(choices: &[Choice], highlighted: usize) -> usize {
    let picks = |index: &usize| choices.get(*index).is_some_and(|choice| choice.pick != Pick::Note);
    let after = (highlighted..choices.len()).find(picks);
    after.or_else(|| (0..highlighted).rev().find(picks)).unwrap_or(highlighted)
}

/// The entry `by` from the one highlighted, past any note; the same where there's none.
fn stepped(choices: &[Choice], highlighted: usize, by: isize) -> usize {
    let from = pickable(choices, highlighted);
    let mut at = from;
    while let Some(next) = at.checked_add_signed(by).filter(|next| *next < choices.len()) {
        if choices[next].pick != Pick::Note {
            return next;
        }
        at = next;
    }
    from
}

pub fn priority_label(priority: Priority) -> &'static str {
    match priority {
        Priority::Urgent => "Urgent",
        Priority::High => "High",
        Priority::Normal => "Normal",
        Priority::Low => "Low",
    }
}

/// A slot of one width for the mark that leads a row or chip (an icon, avatar
/// or logo), so the labels after the marks start at one left edge.
pub fn mark_slot(mark: impl IntoElement) -> gpui::Div {
    div().flex_none().w(IconSize::Md.px()).flex().items_center().justify_center().child(mark)
}

/// A priority's icon and color.
pub fn priority_mark(priority: Priority, cx: &App) -> (IconName, Hsla) {
    let theme = cx.theme();
    match priority {
        Priority::Urgent => (IconName::TriangleAlert, theme.danger),
        Priority::High => (IconName::SignalHigh, theme.warning),
        Priority::Normal => (IconName::SignalMedium, theme.muted_foreground),
        Priority::Low => (IconName::SignalLow, theme.muted_foreground),
    }
}

impl Props {
    pub fn from_draft(mut value: serde_json::Value) -> serde_json::Result<Self> {
        if value["assignee"]["type"] == "agent" {
            value["assignee"] = serde_json::to_value(Assignee::operator())?;
        }
        serde_json::from_value(value)
    }
}

impl WorkspaceView {
    /// Whether `target` is a ticket in Triage.
    fn target_in_triage(&self, target: Target) -> bool {
        matches!(target, Target::Task(id) if self.tasks.tasks().get(id).is_some_and(Task::in_triage))
    }

    /// The properties of `target`, as a new task would have them.
    pub(super) fn props_of(&self, target: Target) -> Option<Props> {
        match target {
            Target::Task(id) => {
                let task = self.tasks.tasks().get(id)?;
                Some(Props {
                    status: task.status,
                    priority: task.priority,
                    assignee: task.handler(),
                    repo: task.repo.clone(),
                    in_project: task.project,
                    milestone: task.milestone,
                    estimate: task.estimate,
                    labels: task.labels.clone(),
                    blocked_by: task.blocked_by.clone(),
                    parent: task.parent,
                    linear_team: None,
                })
            }
            Target::Draft => self.board.new_task.as_ref().map(|form| form.props.clone()),
            Target::Person => None,
        }
    }

    pub(super) fn assignee_name(&self, assignee: &Assignee) -> String {
        assignee.party().map_or_else(|| "No assignee".into(), |party| self.party_name(&party))
    }

    /// A person's or bot's name: "You" for the operator.
    pub(super) fn party_name(&self, party: &Party) -> String {
        match party {
            Party::Person { id } => {
                crate::ui::avatar::person_name(id, self.tasks.people().iter().find(|person| person.goes_by(id)))
            }
            Party::Bot { id } => self.bot_name(id),
        }
    }

    pub(super) fn agent_spec_name(&self, spec: &AgentSpec, cx: &App) -> String {
        let mut name = self.catalog.read(cx).face(spec.kind, spec.model.as_deref()).1;
        if let Some(effort) = &spec.effort {
            name.push_str(" · ");
            name.push_str(&crate::ui::chat::effort_label(effort));
        }
        name
    }

    pub(super) fn bot_name(&self, id: &str) -> String {
        self.bots.iter().find(|bot| bot.id == id).map_or_else(|| id.to_owned(), |bot| bot.name.clone())
    }

    /// The mark of `assignee`: their face, or a circle for nobody.
    pub(super) fn assignee_avatar(assignee: &Assignee, size: IconSize, cx: &App) -> AnyElement {
        match assignee.party() {
            None => icon(IconName::CircleDashed, size).text_color(cx.theme().muted_foreground).into_any_element(),
            Some(party) => face(&party, size, cx),
        }
    }

    /// How many open tasks each assignee has.
    fn open_count(&self, assignee: &Assignee) -> usize {
        self.tasks.tasks().all().filter(|task| task.is_open() && task.handler() == *assignee).count()
    }

    pub(super) fn hosted_edit_reason(&self, task: &Task, cx: &App) -> Option<SharedString> {
        super::linear_sync::edit_reason(task, self.linear_connection.read(cx).get().as_ref())
    }

    /// Opens the picker of `field` for `target`, with its search focused.
    pub(super) fn open_picker(&mut self, field: Field, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if self.props_of(target).is_none() {
            return;
        }
        if let Target::Task(id) = target
            && self
                .tasks
                .tasks()
                .get_including_deleted(id)
                .is_some_and(|task| field.disabled_on(self, task, cx).is_some())
        {
            return;
        }
        let added = field == Field::Add || matches!(target, Target::Task(id) if self.is_unset(field, id));
        self.show_picker(field, target, None, added, window, cx);
    }

    /// Opens a picker, with its search focused.
    pub(super) fn show_picker(
        &mut self,
        field: Field,
        target: Target,
        person: Option<(Whose, Option<FocusHandle>)>,
        added: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(field.prompt()));
        cx.subscribe_in(&search, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let query = this.board.picker.as_ref().map(|picker| picker.search.read(cx).value());
                if let (Some(picker), Some(query)) = (&mut this.board.picker, query) {
                    picker.highlighted = picker.first(query.trim());
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.pick_highlighted(window, cx),
            _ => {}
        })
        .detach();
        let focus = search.downgrade();
        window.defer(cx, move |window, cx| {
            let _ = focus.update(cx, |search, cx| search.focus(window, cx));
        });
        self.board.picker = Some(Picker { field, target, person, search, highlighted: 0, added, steps: Vec::new() });
        cx.notify();
    }

    /// Whether ticket `id` has nothing for `field`, which its page then leaves out.
    fn is_unset(&self, field: Field, id: TaskId) -> bool {
        let tasks = self.tasks.tasks();
        let Some(task) = tasks.get(id) else { return false };
        match field {
            Field::Labels => task.labels.is_empty(),
            Field::Project => task.project.is_none(),
            Field::Milestone => task.milestone.is_none(),
            Field::Estimate => task.estimate.is_none(),
            Field::Watchers => task.watchers.is_empty(),
            Field::BlockedBy => !task.blocked_by.iter().any(|by| tasks.get(*by).is_some()),
            Field::Blocking => !tasks.all().any(|other| other.blocked_by.contains(&id)),
            _ => false,
        }
    }

    /// Whether ticket `id`'s page shows `field`: it's set, or was until its open picker took it off.
    pub(super) fn shows_property(&self, field: Field, id: TaskId) -> bool {
        !self.is_unset(field, id) || self.picker_open(field, Target::Task(id))
    }

    /// The properties ticket `id` could have and hasn't, each with why it can't be set now, if it can't.
    fn missing(&self, id: TaskId, cx: &App) -> Vec<(Field, &'static str, IconName, Option<SharedString>)> {
        let Some(task) = self.tasks.tasks().get(id) else { return Vec::new() };
        OPTIONAL
            .into_iter()
            // Only a ticket in a project has a milestone.
            .filter(|(field, ..)| self.is_unset(*field, id) && (*field != Field::Milestone || task.project.is_some()))
            .map(|(field, name, glyph)| (field, name, glyph, field.disabled_on(self, task, cx)))
            .collect()
    }

    /// Whether the open picker is the one under `field`'s chip on `target`.
    fn picker_open(&self, field: Field, target: Target) -> bool {
        self.board.picker.as_ref().is_some_and(|picker| {
            picker.target == target && if picker.added { field == Field::Add } else { picker.field == field }
        })
    }

    /// Closes the picker, giving the keyboard back to the page or the dialog.
    pub(super) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.board.picker.take() else { return };
        match picker.target {
            Target::Draft => self.focus_new_task(window, cx),
            Target::Task(_) => self.focus_board(window, cx),
            Target::Person => {
                if let Some(back) = picker.person.and_then(|(_, back)| back) {
                    back.focus(window, cx);
                }
            }
        }
        cx.notify();
    }

    fn picker_step(&mut self, by: isize, cx: &mut Context<Self>) {
        let choices = self.picker_choices(cx);
        if let Some(picker) = &mut self.board.picker {
            picker.highlighted = stepped(&choices, picker.highlighted, by);
        }
        cx.notify();
    }

    fn pick_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.board.picker.as_ref().map(|picker| picker.highlighted) else { return };
        let choices = self.picker_choices(cx);
        let index = pickable(&choices, index);
        if let Some(choice) = choices.into_iter().nth(index) {
            self.pick(choice.pick, window, cx);
        }
    }

    /// The open picker's entries, as its search narrows them.
    fn picker_choices(&self, cx: &App) -> Vec<Choice> {
        let Some(picker) = &self.board.picker else { return Vec::new() };
        let props = if picker.target == Target::Person { Some(Props::default()) } else { self.props_of(picker.target) };
        let Some(props) = props else { return Vec::new() };
        let query = picker.search.read(cx).value().trim().to_lowercase();
        let theme = cx.theme();
        let triage = self.target_in_triage(picker.target);
        let choices: Vec<Choice> = match picker.field {
            Field::Status => Status::ALL
                .into_iter()
                .map(|status| {
                    let (glyph, color) = status_icon(status, cx);
                    // In Triage none is picked yet: Backlog is a choice too, which accepts it.
                    let checked = props.status == status && !triage;
                    Choice::new(status.label(), Mark::Icon(glyph, color), checked, Pick::Status(status))
                })
                .collect(),
            Field::Priority => [Priority::Urgent, Priority::High, Priority::Normal, Priority::Low]
                .into_iter()
                .map(|priority| {
                    let (glyph, color) = priority_mark(priority, cx);
                    Choice::new(
                        priority_label(priority),
                        Mark::Icon(glyph, color),
                        props.priority == priority,
                        Pick::Priority(priority),
                    )
                })
                .collect(),
            Field::Assignee => {
                let linear = match picker.target {
                    Target::Task(id) => self
                        .tasks
                        .tasks()
                        .get(id)
                        .and_then(|task| task.remote.as_ref())
                        .is_some_and(|remote| remote.host == ar_tasks::Host::Linear),
                    Target::Draft | Target::Person => props.linear_team.is_some(),
                };
                self.assignee_choices(&props.assignee, linear, cx)
            }
            Field::Run => match picker.target {
                Target::Task(id) => self.run_choices(id, picker, &query, cx),
                Target::Draft | Target::Person => Vec::new(),
            },
            Field::Repo => std::iter::once(Choice::new(
                "No repo",
                Mark::Icon(IconName::FolderDashed, theme.muted_foreground),
                props.repo.is_none(),
                Pick::Repo(None),
            ))
            .chain(self.workspace.repos().iter().map(|repo| {
                Choice::new(
                    path_name(repo),
                    Mark::Icon(IconName::Repo, theme.muted_foreground),
                    props.repo.as_deref() == Some(repo.as_path()),
                    Pick::Repo(Some(repo.clone())),
                )
            }))
            .collect(),
            Field::Project => std::iter::once(Choice::new(
                "No project",
                Mark::Icon(IconName::CircleDashed, theme.muted_foreground),
                props.in_project.is_none(),
                Pick::Project(None),
            ))
            .chain(
                self.tasks
                    .projects()
                    .iter()
                    // An archived project shows only while the ticket is still in it.
                    .filter(|project| !project.archived || props.in_project == Some(project.id))
                    .map(|project| {
                        Choice::new(
                            project.name.clone(),
                            Mark::Icon(IconName::Cube, theme.muted_foreground),
                            props.in_project == Some(project.id),
                            Pick::Project(Some(project.id)),
                        )
                    }),
            )
            .collect(),
            Field::Milestone => std::iter::once(Choice::new(
                "No milestone",
                Mark::Icon(IconName::CircleDashed, theme.muted_foreground),
                props.milestone.is_none(),
                Pick::Milestone(None),
            ))
            .chain(props.in_project.into_iter().flat_map(|project| self.tasks.milestones(project)).map(|milestone| {
                Choice::new(
                    milestone.name.clone(),
                    Mark::Icon(IconName::Milestone, theme.muted_foreground),
                    props.milestone == Some(milestone.id),
                    Pick::Milestone(Some(milestone.id)),
                )
            }))
            .collect(),
            Field::Estimate => self.estimate_choices(picker.target, &props, &query, cx),
            Field::Labels => {
                let typed = picker.search.read(cx).value().trim().to_owned();
                self.label_choices(picker.target, &props, &typed, cx)
            }
            Field::Host => self.host_choices(&props, cx),
            Field::Add => match picker.target {
                Target::Task(id) => self
                    .missing(id, cx)
                    .into_iter()
                    .filter(|(.., disabled)| disabled.is_none())
                    .map(|(field, name, glyph, _)| {
                        Choice::new(name, Mark::Icon(glyph, theme.muted_foreground), false, Pick::Add(field))
                    })
                    .collect(),
                Target::Draft | Target::Person => Vec::new(),
            },
            Field::Person => picker.person.as_ref().map_or_default(|(whose, _)| self.person_choices(whose, cx)),
            Field::BlockedBy | Field::Blocking => self.relation_choices(picker, &props, cx),
            Field::Watchers => match picker.target {
                Target::Task(id) => self.watcher_choices(id),
                Target::Draft | Target::Person => Vec::new(),
            },
        };
        let mut shown: Vec<Choice> = choices
            .into_iter()
            .filter(|choice| {
                matches!(choice.pick, Pick::Back | Pick::NewLabel(_)) || {
                    matches_query(&query, &[&choice.label, choice.note.as_deref().unwrap_or_default()])
                }
            })
            .collect();
        // Each group's heading shows once, above its first entry left.
        let mut previous = None;
        for choice in &mut shown {
            let group = choice.group;
            if group == previous {
                choice.group = None;
            }
            previous = group;
        }
        shown
    }

    /// No assignee, you, the other people and the bots.
    fn assignee_choices(&self, current: &Assignee, linear: bool, cx: &App) -> Vec<Choice> {
        let theme = cx.theme();
        let mut choices = vec![
            Choice::new(
                "No assignee",
                Mark::Icon(IconName::CircleDashed, theme.muted_foreground),
                *current == Assignee::Unassigned,
                Pick::Assignee(Assignee::Unassigned),
            )
            .count(self.open_count(&Assignee::Unassigned)),
        ];
        // On a Linear ticket the teammates are who has it there; the bots are kept here, as its delegate.
        let parties = if linear {
            self.tasks
                .people()
                .iter()
                .filter(|person| person.can_be_picked() && person.account(ar_tasks::Host::Linear).is_some())
                .map(ar_tasks::people::Person::party)
                .chain(self.bots.iter().map(|bot| Party::Bot { id: bot.id.clone() }))
                .collect()
        } else {
            self.people_and_bots()
        };
        for party in parties {
            let assignee = Assignee::from(party.clone());
            let choice = Choice::new(
                self.party_name(&party),
                Mark::Party(party.clone()),
                *current == assignee,
                Pick::Assignee(assignee.clone()),
            )
            .count(self.open_count(&assignee));
            choices.push(match party {
                Party::Bot { .. } => choice.group("Bots"),
                Party::Person { .. } if linear => choice.group("Teammates"),
                Party::Person { .. } => choice,
            });
        }
        choices
    }

    /// The scale `task`'s estimate is chosen from: its Linear team's, or any whole number
    /// (offered as [`EstimateScale::plain`]) for a ticket that isn't in Linear.
    pub(super) fn estimate_scale_of(&self, task: &Task, cx: &App) -> EstimateScale {
        let Some(remote) = task.remote.as_ref().filter(|remote| remote.host == ar_tasks::Host::Linear) else {
            return EstimateScale::plain();
        };
        self.linear_connection
            .read(cx)
            .get()
            .as_ref()
            .and_then(|conn| conn.teams.iter().find(|team| Some(&team.id) == remote.scope.as_ref()))
            .map_or_else(EstimateScale::default, |team| team.estimates)
    }

    /// No estimate, then the scale's values (`S · 2` on a t-shirt scale); a ticket that isn't in
    /// Linear also takes a whole number typed into the search.
    fn estimate_choices(&self, target: Target, props: &Props, query: &str, cx: &App) -> Vec<Choice> {
        let Target::Task(id) = target else { return Vec::new() };
        let Some(task) = self.tasks.tasks().get(id) else { return Vec::new() };
        let scale = self.estimate_scale_of(task, cx);
        let muted = cx.theme().muted_foreground;
        let mut choices = vec![Choice::new(
            "No estimate",
            Mark::Icon(IconName::CircleDashed, muted),
            props.estimate.is_none(),
            Pick::Estimate(None),
        )];
        let values = scale.values();
        choices.extend(values.iter().map(|(value, label)| {
            let shown = if *label == value.to_string() { label.clone() } else { format!("{label} · {value}") };
            Choice::new(
                shown,
                Mark::Icon(IconName::Gauge, muted),
                props.estimate == Some(*value),
                Pick::Estimate(Some(*value)),
            )
        }));
        if task.remote.is_none()
            && let Ok(typed) = query.parse::<u32>()
            && !values.iter().any(|(value, _)| *value == typed)
        {
            choices.push(Choice::new(
                format!("Set to {typed}"),
                Mark::Icon(IconName::Gauge, muted),
                props.estimate == Some(typed),
                Pick::Estimate(Some(typed)),
            ));
        }
        // A value the ticket has that the scale doesn't offer (changed since) stays visible.
        if let Some(have) = props.estimate
            && !values.iter().any(|(value, _)| *value == have)
            && !choices.iter().any(|choice| choice.pick == Pick::Estimate(Some(have)))
        {
            choices.push(Choice::new(
                have.to_string(),
                Mark::Icon(IconName::Gauge, muted),
                true,
                Pick::Estimate(Some(have)),
            ));
        }
        choices
    }

    /// Where `target` is on Linear, as far as its labels care: none for a local ticket.
    fn linear_remote(&self, target: Target, props: &Props, cx: &App) -> Option<Remote> {
        match target {
            Target::Task(id) => {
                let remote = self.tasks.tasks().get(id)?.remote.as_ref();
                remote.filter(|remote| remote.host == ar_tasks::Host::Linear).cloned()
            }
            Target::Draft => {
                let team = props.linear_team.clone()?;
                let conn = self.linear_connection.read(cx).get();
                let conn = conn.as_ref()?;
                Some(Remote { scope: Some(team), ..Remote::new(ar_tasks::Host::Linear, &conn.id) })
            }
            Target::Person => None,
        }
    }

    /// The labels offered, those the ticket has checked, and on a local ticket a new one of
    /// the name `typed` when there's none.
    fn label_choices(&self, target: Target, props: &Props, typed: &str, cx: &App) -> Vec<Choice> {
        let labels = self.tasks.tasks().labels();
        let remote = self.linear_remote(target, props, cx);
        let has = ar_tasks::labels::of(labels, &props.labels);
        let mut offered = ar_tasks::labels::offered(labels, remote.as_ref());
        // One it has that isn't offered (retired, or made here) can still come off.
        for label in &has {
            if !offered.iter().any(|other| other.is_named(&label.name)) {
                offered.push(label);
            }
        }
        offered.sort_by_key(|label| label.name.to_lowercase());
        let mut choices: Vec<Choice> = offered
            .iter()
            .map(|label| {
                Choice::new(
                    label.name.clone(),
                    Mark::Dot(label.color.clone()),
                    has.iter().any(|had| had.is_named(&label.name)),
                    Pick::Label(label.name.clone()),
                )
            })
            .collect();
        if remote.is_none() && !typed.is_empty() && !offered.iter().any(|label| label.is_named(typed)) {
            let mark = Mark::Icon(IconName::Plus, cx.theme().muted_foreground);
            choices.push(Choice::new(format!("Create “{typed}”"), mark, false, Pick::NewLabel(typed.to_owned())));
        }
        choices
    }

    /// What `target`'s labels become once `name` is picked: its labels of that name come
    /// off, or the one offered goes on.
    fn labels_after(&self, target: Target, props: &Props, name: &str, cx: &App) -> Vec<LabelId> {
        let labels = self.tasks.tasks().labels();
        let remote = self.linear_remote(target, props, cx);
        let mut after = props.labels.clone();
        let had: Vec<&LabelId> = ar_tasks::labels::of(labels, &props.labels)
            .into_iter()
            .filter(|label| label.is_named(name))
            .map(|label| &label.id)
            .collect();
        if had.is_empty() {
            after.extend(ar_tasks::labels::named(labels, name, remote.as_ref(), &[]).map(|label| label.id.clone()));
        } else {
            after.retain(|id| !had.contains(&id));
        }
        after
    }

    /// The Linear teams that are on, as the places a new ticket can be made besides here.
    pub(super) fn linear_teams(&self, cx: &App) -> Vec<ar_tasks::connection::Team> {
        let connection = self.linear_connection.read(cx).get();
        let Some(conn) = connection.as_ref().filter(|conn| conn.on) else { return Vec::new() };
        conn.teams.iter().filter(|team| conn.scope.teams.contains(&team.id)).cloned().collect()
    }

    /// A team's key (`WW`) by its id; the id itself when it isn't known.
    pub(super) fn linear_team_key(&self, id: &str, cx: &App) -> String {
        self.linear_teams(cx).into_iter().find(|team| team.id == id).map_or_else(|| id.to_owned(), |team| team.key)
    }

    /// Here, then each team of Linear that's on.
    fn host_choices(&self, props: &Props, cx: &App) -> Vec<Choice> {
        let mut choices = vec![Choice::new(
            "Local",
            Mark::Icon(IconName::HardDrive, cx.theme().muted_foreground),
            props.linear_team.is_none(),
            Pick::Host(None),
        )];
        for team in self.linear_teams(cx) {
            choices.push(Choice::new(
                format!("Linear · {} {}", team.key, team.name),
                Mark::Host(ar_tasks::Host::Linear),
                props.linear_team.as_deref() == Some(team.id.as_str()),
                Pick::Host(Some(team.id)),
            ));
        }
        choices
    }

    /// The people who can be picked, you first, then the bots: a member their host has
    /// deactivated is left out, and so are the hosts' apps.
    pub(super) fn people_and_bots(&self) -> Vec<Party> {
        let people =
            self.tasks.people().iter().filter(|person| person.can_be_picked()).map(ar_tasks::people::Person::party);
        let bots = self.bots.iter().map(|bot| Party::Bot { id: bot.id.clone() });
        people.chain(bots).collect()
    }

    /// The people and bots, each checked when it watches task `id`.
    fn watcher_choices(&self, id: TaskId) -> Vec<Choice> {
        let Some(task) = self.tasks.tasks().get(id) else { return Vec::new() };
        // Whoever already watches stays, so they can be taken off.
        let mut parties = self.people_and_bots();
        parties.extend(task.watchers.iter().filter(|party| !parties.contains(party)).cloned().collect::<Vec<_>>());
        parties
            .into_iter()
            .map(|party| {
                let choice = Choice::new(
                    self.party_name(&party),
                    Mark::Party(party.clone()),
                    task.watchers.contains(&party),
                    Pick::Watcher(party.clone()),
                );
                match party {
                    Party::Bot { .. } => choice.group("Bots"),
                    Party::Person { .. } => choice.group("People"),
                }
            })
            .collect()
    }

    /// Run's menu for ticket `id`: as it would run now, then each agent, its models with the
    /// older ones behind a row, and the efforts of a model. A search finds every model.
    fn run_choices(&self, id: TaskId, picker: &Picker, query: &str, cx: &App) -> Vec<Choice> {
        let Some(task) = self.tasks.tasks().get(id) else { return Vec::new() };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let back = |label: &str| Choice::new(label, Mark::Icon(IconName::ChevronLeft, muted), false, Pick::Back);
        let stored = task.agent.as_ref();
        if let Some(Step::Model(agent, model)) = picker.steps.last() {
            let stored = stored.filter(|spec| spec.kind == *agent && spec.model.as_ref() == Some(model));
            return self.effort_choices(back, *agent, model, stored, cx);
        }
        let as_it_is = self.ticket_runs_on(task, cx).ok().map(|spec| {
            let label = self.run_label(&spec, cx);
            Choice::new(label, Mark::Icon(IconName::Play, theme.foreground), false, Pick::Run(None))
        });
        let row = |agent: AgentKind, option: &ar_agents::ModelOption| {
            let spec = AgentSpec { kind: agent, model: Some(option.id.clone()), effort: None };
            let mark = match agent.plan(Some(&option.id)) {
                Some(provider) => Mark::Provider(provider),
                None => Mark::Icon(IconName::Sparkles, muted),
            };
            let checked = stored.is_some_and(|stored| stored.kind == agent && stored.model == spec.model);
            let more = !option.efforts.is_empty();
            let pick = if more { Pick::Into(Step::Model(agent, option.id.clone())) } else { Pick::Run(Some(spec)) };
            Choice { more, ..Choice::new(option.name.clone(), mark, checked, pick) }
        };
        // A provider that isn't signed in has that in place of its models: Codex's is said, as it's its own.
        let sign_in = |section: &Section| match section.needs.as_ref()? {
            SignIn::Here(provider) => Some(Choice::new(
                format!("Sign in to {}", provider.name()),
                Mark::Provider(*provider),
                false,
                Pick::SignIn(*provider),
            )),
            needs @ SignIn::Command(_) => needs.note().map(Choice::note),
        };
        let groups = super::models::groups(self.catalog.read(cx), From::Installed, cx);
        let sections = |agent: AgentKind| {
            groups.iter().find(|group| group.agent == agent).map_or(&[][..], |group| group.sections.as_slice())
        };
        match picker.steps.last().filter(|_| query.is_empty()) {
            Some(Step::Agent(agent)) => {
                let several = sections(*agent).len() > 1;
                let models = sections(*agent).iter().flat_map(|section| {
                    let (newest, older) = crate::agents::by_age(&section.models);
                    let more = (!older.is_empty()).then(|| {
                        let label =
                            if several { format!("Older {} models", section.name()) } else { "Older models".into() };
                        let into = Pick::Into(Step::Older(*agent, section.name()));
                        Choice { more: true, ..Choice::new(label, Mark::Icon(IconName::Clock, muted), false, into) }
                    });
                    let models = newest.iter().map(|option| row(*agent, option)).chain(more);
                    let choices = sign_in(section).into_iter().chain(models);
                    choices.map(|c| if several { c.group(section.name()) } else { c }).collect::<Vec<_>>()
                });
                let group = groups.iter().find(|group| group.agent == *agent);
                let nothing = group.and_then(Group::note).map(Choice::note);
                std::iter::once(back(agent.name())).chain(models).chain(nothing).collect()
            }
            Some(Step::Older(agent, name)) => {
                let section = sections(*agent).iter().find(|section| section.name() == *name);
                let older = section.map_or_default(|section| crate::agents::by_age(&section.models).1);
                let label =
                    if sections(*agent).len() > 1 { format!("Older {name} models") } else { "Older models".into() };
                std::iter::once(back(&label)).chain(older.iter().map(|option| row(*agent, option))).collect()
            }
            _ if query.is_empty() => {
                let agents = groups.iter().map(|group| {
                    let into = Pick::Into(Step::Agent(group.agent));
                    Choice { more: true, ..Choice::new(group.agent.name(), Mark::Agent(group.agent), false, into) }
                });
                as_it_is.into_iter().chain(agents.map(|choice| choice.group("Another model"))).collect()
            }
            _ => {
                let found = groups.iter().flat_map(|group| {
                    let of = |section: &Section| {
                        let (newest, older) = crate::agents::by_age(&section.models);
                        let models: Vec<_> =
                            newest.iter().chain(&older).map(|option| row(group.agent, option)).collect();
                        sign_in(section).into_iter().chain(models).collect::<Vec<_>>()
                    };
                    let choices: Vec<_> = group.sections.iter().flat_map(of).collect();
                    choices.into_iter().map(|choice| choice.group(group.agent.name()))
                });
                as_it_is.into_iter().chain(found).collect()
            }
        }
    }

    /// The effort levels of `model` of `agent`, each of which runs with it, under its name, which
    /// goes back to the models. `stored` is what the ticket runs on, if it's this model.
    fn effort_choices(
        &self,
        back: impl Fn(&str) -> Choice,
        agent: AgentKind,
        model: &str,
        stored: Option<&AgentSpec>,
        cx: &App,
    ) -> Vec<Choice> {
        let catalog = self.catalog.read(cx);
        let option = catalog.models_of(agent).iter().find(|option| option.id == model);
        let efforts = option.map_or_default(|option| option.efforts.clone());
        let level = |effort: Option<String>| {
            let label = effort
                .as_deref()
                .map_or("Default effort".into(), |level| crate::ui::chat::effort_label(level).to_string());
            let checked = stored.is_some_and(|spec| spec.effort == effort);
            let run = Pick::Run(Some(AgentSpec { kind: agent, model: Some(model.to_owned()), effort }));
            Choice::new(label, Mark::Icon(IconName::Brain, cx.theme().muted_foreground), checked, run).group("Effort")
        };
        let name = catalog.model_name(agent, model);
        std::iter::once(back(&name))
            .chain(std::iter::once(None).chain(efforts.into_iter().map(Some)).map(level))
            .collect()
    }

    /// The tasks `target` can wait for, or hold up: open ones other than itself, those chosen first.
    fn relation_choices(&self, picker: &Picker, props: &Props, cx: &App) -> Vec<Choice> {
        let tasks = self.tasks.tasks();
        let own = match picker.target {
            Target::Task(id) => Some(id),
            Target::Draft | Target::Person => None,
        };
        let chosen = |task: &Task| match picker.field {
            Field::BlockedBy => props.blocked_by.contains(&task.id),
            _ => own.is_some_and(|own| task.blocked_by.contains(&own)),
        };
        let mut candidates: Vec<&Task> = tasks
            .all()
            .filter(|task| Some(task.id) != own && (task.is_open() || chosen(task)))
            .filter(|task| props.repo.is_none() || task.repo == props.repo || chosen(task))
            .collect();
        candidates.sort_by_key(|task| (!chosen(task), std::cmp::Reverse(task.id)));
        candidates
            .into_iter()
            .take(60)
            .map(|task| {
                let (glyph, color) = status_icon(task.status, cx);
                let pick = match picker.field {
                    Field::BlockedBy => Pick::BlockedBy(task.id),
                    _ => Pick::Blocking(task.id),
                };
                Choice::new(format!("{} {}", task.key(), task.title), Mark::Icon(glyph, color), chosen(task), pick)
            })
            .collect()
    }

    /// Does what choosing `pick` does, and closes the picker unless it stays open.
    fn pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some((field, target)) = self.board.picker.as_ref().map(|picker| (picker.field, picker.target)) else {
            return;
        };
        if let Pick::Person(id) = &pick {
            self.pick_person(id, window, cx);
            return;
        }
        let Some(props) = self.props_of(target) else { return };
        let stays = field.stays_open();
        match &pick {
            Pick::Note => return,
            Pick::Into(_) | Pick::Back => {
                if let Some(picker) = &mut self.board.picker {
                    if let Pick::Into(step) = pick {
                        picker.steps.push(step);
                    } else {
                        picker.steps.pop();
                    }
                    picker.highlighted = picker.first("");
                    // The arrows and the search go on from here.
                    picker.search.update(cx, |search, cx| {
                        search.set_value("", window, cx);
                        search.focus(window, cx);
                    });
                }
                cx.notify();
                return;
            }
            Pick::Add(field) => {
                let field = *field;
                if let Some(command) = field.command() {
                    ran(command, How::Button);
                }
                self.open_picker(field, target, window, cx);
                return;
            }
            Pick::SignIn(provider) => {
                let provider = *provider;
                super::subscriptions::global(cx).update(cx, |sign_ins, cx| sign_ins.sign_in(provider, cx));
                self.close_picker(window, cx);
                return;
            }
            Pick::Run(spec) => {
                self.close_picker(window, cx);
                if let Target::Task(id) = target {
                    self.run_ticket(id, spec.clone(), cx);
                }
                return;
            }
            _ => {}
        }
        // The labels as the pick leaves them.
        let labels = match &pick {
            Pick::Label(name) => Some(self.labels_after(target, &props, name, cx)),
            Pick::NewLabel(name) => match self.tasks.create_label(name) {
                Ok(made) => {
                    // The search is done with: the whole list shows again, the new one checked.
                    if let Some(picker) = &mut self.board.picker {
                        picker.highlighted = 0;
                        picker.search.update(cx, |search, cx| search.set_value("", window, cx));
                    }
                    Some(props.labels.iter().cloned().chain([made]).collect())
                }
                Err(err) => {
                    say(Outcome::error(err.to_string()), cx);
                    return;
                }
            },
            _ => None,
        };
        match target {
            Target::Task(id) => {
                let op = match pick {
                    // Blocking asks someone first, in the comment box.
                    Pick::Status(Status::Blocked) if props.status != Status::Blocked => {
                        self.board.picker = None;
                        self.start_blocking(id, window, cx);
                        return;
                    }
                    Pick::Status(status) if status != props.status || self.target_in_triage(target) => {
                        Some(Op::SetStatus { id, status, comment: None })
                    }
                    Pick::Priority(priority) if priority != props.priority => {
                        Some(Op::Edit { id, edit: Edit { priority: Some(priority), ..Edit::default() } })
                    }
                    Pick::Repo(repo) if repo != props.repo => {
                        Some(Op::Edit { id, edit: Edit { repo: Some(repo), ..Edit::default() } })
                    }
                    Pick::Project(project) if project != props.in_project => {
                        Some(Op::Edit { id, edit: Edit { project: Some(project), ..Edit::default() } })
                    }
                    Pick::Milestone(milestone) if milestone != props.milestone => {
                        Some(Op::Edit { id, edit: Edit { milestone: Some(milestone), ..Edit::default() } })
                    }
                    Pick::Estimate(estimate) if estimate != props.estimate => {
                        Some(Op::Edit { id, edit: Edit { estimate: Some(estimate), ..Edit::default() } })
                    }
                    Pick::Label(_) | Pick::NewLabel(_) => labels
                        .filter(|labels| *labels != props.labels)
                        .map(|labels| Op::Edit { id, edit: Edit { labels: Some(labels), ..Edit::default() } }),
                    Pick::BlockedBy(by) if props.blocked_by.contains(&by) => Some(Op::Unblock { id, by }),
                    Pick::BlockedBy(by) => Some(Op::Block { id, by }),
                    Pick::Blocking(other) => {
                        let blocks = self.tasks.tasks().get(other).is_some_and(|task| task.blocked_by.contains(&id));
                        Some(if blocks { Op::Unblock { id: other, by: id } } else { Op::Block { id: other, by: id } })
                    }
                    Pick::Assignee(assignee) if assignee != props.assignee => {
                        Some(Op::Assign { id, assignee: Some(assignee), agent: AgentChange::Keep })
                    }
                    Pick::Watcher(party) => {
                        let watching = self.tasks.tasks().get(id).is_some_and(|task| task.watchers.contains(&party));
                        Some(Op::SetWatcher { id, party, watch: !watching })
                    }
                    _ => None,
                };
                if let Some(op) = op {
                    self.task_op(op, cx);
                }
            }
            Target::Person => {}
            Target::Draft => {
                if let Some(form) = &mut self.board.new_task {
                    match pick {
                        Pick::Status(status) => form.props.status = status,
                        Pick::Priority(priority) => form.props.priority = priority,
                        Pick::Repo(repo) => form.props.repo = repo,
                        Pick::Host(team) => {
                            form.props.linear_team = team;
                            form.props.labels.clear();
                            // A teammate or bot is a choice of the other place: start over.
                            form.props.assignee = Assignee::Unassigned;
                        }
                        Pick::Project(project) => {
                            if form.props.in_project != project {
                                form.props.milestone = None;
                            }
                            form.props.in_project = project;
                        }
                        Pick::Milestone(milestone) => form.props.milestone = milestone,
                        Pick::Label(_) | Pick::NewLabel(_) => form.props.labels = labels.unwrap_or_default(),
                        Pick::BlockedBy(by) => {
                            if let Some(at) = form.props.blocked_by.iter().position(|known| *known == by) {
                                form.props.blocked_by.remove(at);
                            } else {
                                form.props.blocked_by.push(by);
                            }
                        }
                        Pick::Assignee(assignee) => form.props.assignee = assignee,
                        _ => {}
                    }
                }
            }
        }
        if !stays {
            self.close_picker(window, cx);
        }
        cx.notify();
    }

    /// A chip showing a property of `target`, which opens its picker.
    pub(super) fn property_chip(
        &self,
        field: Field,
        target: Target,
        content: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.chip(field, target, content, None, false, cx)
    }

    /// A chip, or a `wide` one: a row of a ticket's properties. `name` is what screen readers call it,
    /// where its text doesn't say it.
    pub(super) fn chip(
        &self,
        field: Field,
        target: Target,
        content: AnyElement,
        name: Option<String>,
        wide: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = SharedString::from(format!("chip-{field:?}-{target:?}"));
        // A wide chip is a row of the properties column: its height, inset and hover.
        let row = ButtonCustomVariant::new(cx).hover(cx.theme().secondary).active(cx.theme().secondary);
        let task = match target {
            Target::Task(id) => self.tasks.tasks().get_including_deleted(id),
            Target::Draft | Target::Person => None,
        };
        let disabled = task.and_then(|task| field.disabled_on(self, task, cx));
        let state = task.and_then(|task| task.remote_state.as_ref()).filter(|_| field == Field::Status);
        let has_card = field == Field::Assignee
            && wide
            && disabled.is_none()
            && matches!(task.map(Task::handler).and_then(|handler| handler.party()), Some(Party::Person { .. }));
        let hint = field.prompt().trim_end_matches('…');
        let tooltip = if let Some(why) = &disabled {
            why.to_string()
        } else if let Some(state) = state {
            format!("{hint} · {} in Linear", state.name)
        } else {
            field.key().map_or_else(|| hint.to_owned(), |key| format!("{hint} ({key})"))
        };
        let trigger = Button::new(id.clone())
            .small()
            .disabled(disabled.is_some())
            .when(wide, |button| button.custom(row).w_full().h(RowHeight::Fact.px(cx)).px(space::S))
            .when(!wide, |button| button.outline().rounded_full())
            .when_some(name, Button::accessibility_label)
            .child(h_flex().w_full().gap_2().child(content))
            // A person assigned has their card on hover, in its place.
            .when(!has_card, |button| button.tooltip(tooltip));
        self.picker_popover(field, target, trigger, gpui::Anchor::TopLeft, cx)
            .when(wide, |popover| popover.trigger_style(gpui::StyleRefinement::default().w_full()))
            .into_any_element()
    }

    /// A property of ticket `id` by its `name`, as a row that opens its picker.
    pub(super) fn property_fact(
        &self,
        field: Field,
        id: TaskId,
        name: &'static str,
        value: (AnyElement, String, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (mark, label, muted) = value;
        let row = h_flex().w_full().min_w_0().gap(space::S).child(fact_name(name, cx)).child(Self::chip_content(
            mark,
            label.clone(),
            muted,
            cx,
        ));
        self.chip(field, Target::Task(id), row.into_any_element(), Some(format!("{name}: {label}")), true, cx)
    }

    /// The button at the end of a section's heading that adds to what it lists.
    pub(super) fn add_button(
        &self,
        field: Field,
        id: TaskId,
        name: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = Target::Task(id);
        let disabled = self.tasks.tasks().get(id).and_then(|task| field.disabled_on(self, task, cx));
        let button = heading_button(SharedString::from(format!("add-{field:?}")), IconName::Plus, name)
            .disabled(disabled.is_some())
            .when_some(disabled, Button::tooltip);
        self.picker_popover(field, target, button, gpui::Anchor::TopRight, cx).into_any_element()
    }

    /// Add property, the last row of ticket `id`'s properties: the ones it hasn't. Gone when it has all.
    pub(super) fn add_property(&self, id: TaskId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let target = Target::Task(id);
        let missing = self.missing(id, cx);
        if missing.is_empty() && !self.picker_open(Field::Add, target) {
            return None;
        }
        // Off only when none of them can be set.
        let offered = missing.is_empty() || missing.iter().any(|(.., disabled)| disabled.is_none());
        let why = missing.into_iter().find_map(|(.., disabled)| disabled).filter(|_| !offered);
        let mark = icon(IconName::Plus, IconSize::Md).text_color(cx.theme().muted_foreground).into_any_element();
        let trigger = Button::new("add-property")
            .small()
            .custom(ButtonCustomVariant::new(cx).hover(cx.theme().secondary).active(cx.theme().secondary))
            .w_full()
            .h(RowHeight::Fact.px(cx))
            .px(space::S)
            .accessibility_label("Add property")
            .disabled(why.is_some())
            .when_some(why, Button::tooltip)
            .child(h_flex().w_full().child(Self::chip_content(mark, "Add property", true, cx)));
        Some(
            self.picker_popover(Field::Add, target, trigger, gpui::Anchor::TopLeft, cx)
                .trigger_style(gpui::StyleRefinement::default().w_full())
                .into_any_element(),
        )
    }

    /// `trigger` with the picker of `field` under it, which it opens and closes.
    pub(super) fn picker_popover(
        &self,
        field: Field,
        target: Target,
        trigger: Button,
        anchor: gpui::Anchor,
        cx: &Context<Self>,
    ) -> Popover {
        let open = self.picker_open(field, target);
        let view = cx.entity();
        let on_change = view.clone();
        Popover::new(SharedString::from(format!("picker-{field:?}-{target:?}")))
            .anchor(anchor)
            .appearance(false)
            .open(open)
            // Opened by its key, the popover would keep the focus to itself.
            .when_some(self.board.picker.as_ref().filter(|_| open), |popover, picker| {
                popover.track_focus(&picker.search.focus_handle(cx))
            })
            .on_open_change(move |opened, window, cx| {
                on_change.update(cx, |this, cx| {
                    if *opened {
                        if let (Target::Task(_), Some(command)) = (target, field.command()) {
                            ran(command, How::Button);
                        }
                        this.open_picker(field, target, window, cx);
                    } else if this.picker_open(field, target) {
                        this.close_picker(window, cx);
                    }
                });
            })
            .trigger(trigger)
            .content(move |_, _, cx| view.read(cx).render_picker(&view, cx))
    }

    /// The open picker: its search, then its entries in groups.
    pub(super) fn render_picker(&self, view: &Entity<Self>, cx: &App) -> AnyElement {
        let Some(picker) = &self.board.picker else { return div().into_any_element() };
        let theme = cx.theme();
        let choices = self.picker_choices(cx);
        let highlighted = pickable(&choices, picker.highlighted);
        let rows: Vec<AnyElement> = choices
            .into_iter()
            .enumerate()
            .flat_map(|(index, choice)| {
                let heading = choice.group.map(|group| {
                    div()
                        .px_2()
                        .pt_2()
                        .pb_1()
                        .text(Text::Xs, cx)
                        .text_color(theme.muted_foreground)
                        .child(group)
                        .into_any_element()
                });
                if choice.pick == Pick::Note {
                    let label = SharedString::from(choice.label);
                    let note = div()
                        .id(("picker-note", index))
                        .role(gpui::Role::Note)
                        .aria_label(label.clone())
                        .px_2()
                        .py_1p5()
                        .text_color(theme.muted_foreground)
                        .child(label)
                        .into_any_element();
                    return heading.into_iter().chain(std::iter::once(note));
                }
                let mark = match choice.mark {
                    Mark::None => div().into_any_element(),
                    Mark::Icon(glyph, color) => icon(glyph, IconSize::Md).text_color(color).into_any_element(),
                    Mark::Agent(agent) => agent_icon(agent).size(IconSize::Md.px()).into_any_element(),
                    Mark::Provider(provider) => provider_icon(provider).size(IconSize::Md.px()).into_any_element(),
                    Mark::Party(party) => face(&party, IconSize::Md, cx),
                    Mark::Host(host) => crate::ui::assets::host_icon(host).size(IconSize::Md.px()).into_any_element(),
                    Mark::Dot(color) => mark_slot(crate::ui::labels::dot(&color, cx)).into_any_element(),
                };
                let (hover, chosen) = (view.clone(), view.clone());
                let pick = choice.pick.clone();
                let row = h_flex()
                    .id(("picker-choice", index))
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(match &choice.note {
                        Some(note) => format!("{}, {note}", choice.label),
                        None => choice.label.clone(),
                    }))
                    .h_8()
                    .px_2()
                    .gap_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(index == highlighted, |row| row.bg(theme.accent))
                    .on_mouse_move(move |_, _, cx| {
                        hover.update(cx, |this, cx| {
                            if let Some(picker) = &mut this.board.picker
                                && picker.highlighted != index
                            {
                                picker.highlighted = index;
                                cx.notify();
                            }
                        });
                    })
                    .on_click(move |_, window, cx| chosen.update(cx, |this, cx| this.pick(pick.clone(), window, cx)))
                    .child(div().flex_none().child(mark))
                    .child(div().flex_1().min_w_0().truncate().child(SharedString::from(choice.label)))
                    .children(choice.note.map(|note| {
                        div()
                            .max_w(relative(0.6))
                            .flex_none()
                            .truncate()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(note))
                    }))
                    .when(choice.checked, |row| {
                        row.child(icon(IconName::Check, IconSize::Sm).text_color(theme.foreground))
                    })
                    .children(choice.count.map(|count| {
                        div()
                            .w(px(20.))
                            .flex_none()
                            .text_right()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(count.to_string()))
                    }))
                    .when(choice.more, |row| {
                        row.child(icon(IconName::ChevronRight, IconSize::Sm).text_color(theme.muted_foreground))
                    })
                    .into_any_element();
                heading.into_iter().chain(std::iter::once(row))
            })
            .collect();
        let empty = rows.is_empty();
        let (up, down, escape) = (view.clone(), view.clone(), view.clone());
        v_flex()
            // In a card's place it's as wide as the card.
            .w(px(if picker.target == Target::Person { super::hover_card::WIDTH } else { 280. }))
            .occlude()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_lg()
            .text(Text::Sm, cx)
            .capture_action(move |_: &MoveUp, _, cx| {
                cx.stop_propagation();
                up.update(cx, |this, cx| this.picker_step(-1, cx));
            })
            .capture_action(move |_: &MoveDown, _, cx| {
                cx.stop_propagation();
                down.update(cx, |this, cx| this.picker_step(1, cx));
            })
            .capture_action(move |_: &Escape, window, cx| {
                cx.stop_propagation();
                escape.update(cx, |this, cx| this.close_picker(window, cx));
            })
            .child(
                h_flex()
                    .px_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().flex_1().child(Input::new(&picker.search).appearance(false)))
                    .children(picker.field.key().map(|key| {
                        div()
                            .px_1p5()
                            .mr_2()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(key)
                    })),
            )
            .child(
                v_flex()
                    .id("picker-choices")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .p_1()
                    .when(empty, |list| {
                        list.child(div().px_2().py_1p5().text_color(theme.muted_foreground).child("No matches"))
                    })
                    .children(rows),
            )
            .into_any_element()
    }

    /// A chip's usual content: an icon or avatar and a label.
    pub(super) fn chip_content(mark: AnyElement, label: impl Into<SharedString>, muted: bool, cx: &App) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .gap(space::S)
            .min_w_0()
            .child(mark_slot(mark))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(if muted { theme.muted_foreground } else { theme.foreground })
                    .child(label.into()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_in_a_menu_is_never_picked() {
        let row = || Choice::new("Row", Mark::None, false, Pick::Back);
        // An agent with nothing to pick has the way back, and why.
        let signed_out = [row(), Choice::note("Run `codex login` in a terminal to sign in")];
        assert_eq!(pickable(&signed_out, 1), 0);
        assert_eq!((stepped(&signed_out, 1, 1), stepped(&signed_out, 0, -1)), (0, 0));
        // Between others it's stepped over.
        let between = [row(), Choice::note("Checking the models…"), row()];
        assert_eq!((pickable(&between, 1), pickable(&between, 2)), (2, 2));
        assert_eq!((stepped(&between, 0, 1), stepped(&between, 2, -1), stepped(&between, 2, 1)), (2, 0, 2));
        assert_eq!((pickable(&[], 0), stepped(&[], 0, 1)), (0, 0));
    }

    #[test]
    fn a_draft_keeps_its_properties() {
        let props = Props {
            status: Status::InDevelopment,
            priority: Priority::High,
            assignee: Assignee::operator(),
            repo: Some("/work/demo".into()),
            in_project: Some(ProjectId(2)),
            milestone: None,
            estimate: None,
            labels: Vec::new(),
            blocked_by: vec![TaskId(3)],
            parent: Some(TaskId(1)),
            linear_team: Some("team-ww".into()),
        };
        let saved = serde_json::to_value(&props).unwrap();
        assert_eq!(serde_json::from_value::<Props>(saved).unwrap(), props);
        assert_eq!(serde_json::from_value::<Props>(serde_json::Value::Null).unwrap_or_default(), Props::default());
    }

    #[test]
    fn restores_a_draft_from_before_agent_and_assignee_were_separate() {
        let props = Props::from_draft(serde_json::json!({
            "assignee": {"type": "agent", "kind": "claude", "model": "opus"},
            "status": "in_development",
        }))
        .unwrap();
        assert_eq!(props.assignee, Assignee::operator());
        assert_eq!(props.status, Status::InDevelopment);
    }
}
