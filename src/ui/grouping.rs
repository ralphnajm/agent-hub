//! What the board's columns and the list's groups stand for: a status, project, assignee,
//! priority or milestone. Which groups there are and in what order, what a ticket needs to move
//! into one, and what a ticket made in one starts with; `board.rs` draws them.

use ar_store::ui_state::ViewGrouping as Grouping;
use ar_tasks::{AgentChange, Assignee, Edit, MilestoneId, Op, Priority, ProjectId, Status, Task};

/// Priorities in the order of their groups.
const PRIORITIES: [Priority; 4] = [Priority::Urgent, Priority::High, Priority::Normal, Priority::Low];

/// One column of the board, or group of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Group {
    Status(Status),
    Project(Option<ProjectId>),
    /// By whom the ticket is shown with: [`Task::handler`].
    Assignee(Assignee),
    Priority(Priority),
    Milestone(Option<MilestoneId>),
}

/// What the groups of one view come from, beside its tickets.
pub struct Known<'a> {
    /// The statuses with a group, in order.
    pub statuses: &'a [Status],
    /// The project's milestones in order, in a project's view.
    pub milestones: &'a [MilestoneId],
    /// What a project's or assignee's group is called, to order them by.
    pub name: &'a dyn Fn(&Group) -> String,
}

impl Group {
    /// The group `task` is in.
    pub fn of(grouping: Grouping, task: &Task) -> Self {
        match grouping {
            Grouping::Status => Self::Status(task.status),
            Grouping::Project => Self::Project(task.project),
            Grouping::Assignee => Self::Assignee(task.handler()),
            Grouping::Priority => Self::Priority(task.priority),
            Grouping::Milestone => Self::Milestone(task.milestone),
        }
    }

    pub fn holds(&self, task: &Task) -> bool {
        let grouping = match self {
            Self::Status(_) => Grouping::Status,
            Self::Project(_) => Grouping::Project,
            Self::Assignee(_) => Grouping::Assignee,
            Self::Priority(_) => Grouping::Priority,
            Self::Milestone(_) => Grouping::Milestone,
        };
        *self == Self::of(grouping, task)
    }

    /// Names its column's elements and where it's scrolled to; a status's is its label. Never
    /// holds a `:`, which the kept scroll positions use to name a project.
    pub fn id(&self) -> String {
        match self {
            Self::Status(status) => status.label().to_owned(),
            Self::Project(id) => format!("project-{}", id.map_or_else(|| "none".to_owned(), ProjectId::key)),
            Self::Assignee(Assignee::Unassigned) => "assignee-none".to_owned(),
            Self::Assignee(Assignee::Person { id }) => format!("assignee-person-{}", id.replace(':', "-")),
            Self::Assignee(Assignee::Bot { id }) => format!("assignee-bot-{}", id.replace(':', "-")),
            Self::Priority(priority) => format!("priority-{priority:?}").to_lowercase(),
            Self::Milestone(id) => format!("milestone-{}", id.map_or_else(|| "none".to_owned(), MilestoneId::key)),
        }
    }

    /// Whether it's of the tickets that have none of what's grouped by.
    fn is_none(&self) -> bool {
        matches!(self, Self::Project(None) | Self::Milestone(None) | Self::Assignee(Assignee::Unassigned))
    }

    /// The change that moves `task` into this group. None when it's there already, and for a
    /// status, which has rules of its own (`WorkspaceView::move_task`).
    pub fn take(&self, task: &Task) -> Option<Op> {
        if self.holds(task) {
            return None;
        }
        let id = task.id;
        let edit = |edit| Some(Op::Edit { id, edit });
        match self {
            Self::Status(_) => None,
            Self::Project(project) => edit(Edit { project: Some(*project), ..Edit::default() }),
            Self::Priority(priority) => edit(Edit { priority: Some(*priority), ..Edit::default() }),
            Self::Milestone(milestone) => edit(Edit { milestone: Some(*milestone), ..Edit::default() }),
            Self::Assignee(assignee) => {
                Some(Op::Assign { id, assignee: Some(assignee.clone()), agent: AgentChange::Keep })
            }
        }
    }
}

/// The groups of `tickets`, in order, those with no ticket too; the list leaves those out.
///
/// Statuses, priorities and a project's milestones are all there. Projects and assignees are
/// those the tickets have, by name, the operator first. The group of tickets with none comes
/// last, and is always there to move a ticket into.
pub fn groups(grouping: Grouping, tickets: &[Task], known: &Known) -> Vec<Group> {
    let none = match grouping {
        Grouping::Status => return known.statuses.iter().copied().map(Group::Status).collect(),
        Grouping::Priority => return PRIORITIES.into_iter().map(Group::Priority).collect(),
        Grouping::Milestone => {
            let mut all: Vec<Group> = known.milestones.iter().map(|id| Group::Milestone(Some(*id))).collect();
            // A ticket in one that isn't listed still shows.
            for group in tickets.iter().map(|task| Group::of(grouping, task)) {
                if !group.is_none() && !all.contains(&group) {
                    all.push(group);
                }
            }
            all.push(Group::Milestone(None));
            return all;
        }
        Grouping::Project => Group::Project(None),
        Grouping::Assignee => Group::Assignee(Assignee::Unassigned),
    };
    let mut found: Vec<Group> = Vec::new();
    for task in tickets {
        let group = Group::of(grouping, task);
        if !group.is_none() && !found.contains(&group) {
            found.push(group);
        }
    }
    found.sort_by_cached_key(|group| {
        let operator = matches!(group, Group::Assignee(who) if who.is_operator());
        (!operator, (known.name)(group).to_lowercase(), group.id())
    });
    found.push(none);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_tasks::{NewTask, Role, Tasks};

    /// Ticket 1: urgent, the operator's, in P-2. 2: a bot's, in P-1. 3: nobody's, in none.
    fn tickets() -> Vec<Task> {
        let mut tasks = Tasks::new(Vec::new(), 1);
        for title in ["One", "Two", "Three"] {
            let new = NewTask { title: title.into(), ready: true, ..NewTask::default() };
            tasks.apply(&Role::Operator, Op::Create(new), 100).unwrap();
        }
        let mut tickets: Vec<Task> = tasks.all().cloned().collect();
        tickets.sort_by_key(|task| task.id);
        tickets[0].priority = Priority::Urgent;
        tickets[0].assignee = Assignee::operator();
        tickets[0].project = Some(ProjectId(2));
        tickets[1].assignee = Assignee::Bot { id: "amy".into() };
        tickets[1].project = Some(ProjectId(1));
        tickets
    }

    fn found(grouping: Grouping, tickets: &[Task]) -> Vec<String> {
        let name = |group: &Group| match group {
            Group::Project(Some(ProjectId(1))) => "Website".to_owned(),
            Group::Project(_) => "billing".to_owned(),
            Group::Assignee(Assignee::Bot { id }) => id.clone(),
            _ => "You".to_owned(),
        };
        let known = Known { statuses: &[Status::ToDo, Status::Done], milestones: &[MilestoneId(4)], name: &name };
        groups(grouping, tickets, &known).iter().map(Group::id).collect()
    }

    #[test]
    fn the_groups_of_a_view_are_ordered_with_those_of_none_last() {
        let tickets = tickets();
        assert_eq!(found(Grouping::Status, &tickets), ["To do", "Done"]);
        assert_eq!(
            found(Grouping::Priority, &tickets),
            ["priority-urgent", "priority-high", "priority-normal", "priority-low"]
        );
        assert_eq!(found(Grouping::Project, &tickets), ["project-p2", "project-p1", "project-none"]);
        assert_eq!(
            found(Grouping::Assignee, &tickets),
            ["assignee-person-operator", "assignee-bot-amy", "assignee-none"]
        );
        assert_eq!(found(Grouping::Milestone, &tickets), ["milestone-m4", "milestone-none"]);
        assert_eq!(found(Grouping::Project, &[]), ["project-none"]);
    }

    #[test]
    fn moving_into_a_group_changes_what_is_grouped_by() {
        let tickets = tickets();
        let (first, id) = (&tickets[0], tickets[0].id);
        assert_eq!(Group::Priority(Priority::Urgent).take(first), None);
        assert_eq!(Group::Status(Status::Done).take(first), None);
        let low = Edit { priority: Some(Priority::Low), ..Edit::default() };
        assert_eq!(Group::Priority(Priority::Low).take(first), Some(Op::Edit { id, edit: low }));
        let out = Edit { project: Some(None), ..Edit::default() };
        assert_eq!(Group::Project(None).take(first), Some(Op::Edit { id, edit: out }));
        let nobody = Op::Assign { id, assignee: Some(Assignee::Unassigned), agent: AgentChange::Keep };
        assert_eq!(Group::Assignee(Assignee::Unassigned).take(first), Some(nobody));
    }
}
