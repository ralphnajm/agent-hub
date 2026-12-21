//! Estimates and project milestones on tickets: pulled, checked, queued and sent.
#![allow(clippy::redundant_closure_for_method_calls)]

use super::projects::{
    act, connected as connected_with_default_scale, effects, kinds, linear_project, make_ticket, project, project_of,
    pulled_project, task, with_projects,
};
use super::*;
use crate::connection::Team;
use crate::estimates::{EstimateKind, EstimateScale};
use crate::history::{Change, Field};
use crate::hosted::linear_edits::{IssueCreate, LinearEditAction};
use crate::milestones::{self, MilestoneAction, MilestoneId, ProjectMilestone};
use crate::projects::{self as local_projects, NewProject, ProjectId};
use crate::{Edit, NewHost, NewTask, Op as TaskOp, Role, TaskAction};

fn connected() -> Hub {
    let hub = connected_with_default_scale();
    let verified = ConnectionAction::Verified {
        host: LINEAR,
        viewer: Account { id: "u-ada".into(), login: Some("ada".into()), url: None },
        teams: vec![Team {
            id: "team-ww".into(),
            key: "WW".into(),
            name: "Workgenius".into(),
            estimates: EstimateScale { kind: EstimateKind::TShirt, extended: false, allow_zero: false },
        }],
        repos: Vec::new(),
        from_cli: false,
    };
    hub.apply(&connector(), &verified).unwrap();
    hub
}

fn pulled_milestone(id: &str, project: &str, name: &str) -> PulledMilestone {
    PulledMilestone {
        id: id.into(),
        project: project.into(),
        name: name.into(),
        description: String::new(),
        target: Some("2027-01-31".into()),
        sort_order: 1.0,
        created: 1_000,
        updated: 2_000,
        archived: false,
    }
}

fn with_milestones(found: Vec<PulledMilestone>) -> Pulled {
    let mut pulled = page(Vec::new());
    pulled.milestones = found;
    pulled
}

fn milestone_of(hub: &Hub, remote: &str) -> ProjectMilestone {
    hub.read(|read| milestones::by_remote(read, LINEAR, remote)).unwrap().unwrap()
}

fn run(hub: &Hub, op: TaskOp) -> Result<ar_data::Applied, Error> {
    hub.apply(&DataActor::Operator, &TaskAction::new(Role::Operator, op))
}

fn edit(hub: &Hub, id: TaskId, edit: Edit) -> Result<ar_data::Applied, Error> {
    run(hub, TaskOp::Edit { id, edit })
}

fn milestone_op(hub: &Hub, op: milestones::Op) -> Result<MilestoneId, Error> {
    let action = MilestoneAction::new(Role::Operator, op);
    hub.apply(&DataActor::Operator, &action)?;
    Ok(action.take().unwrap())
}

fn local_project(hub: &Hub, name: &str) -> ProjectId {
    act(hub, local_projects::Op::Create(NewProject { name: name.into(), ..NewProject::default() })).unwrap()
}

fn local_ticket(hub: &Hub, project: Option<ProjectId>, milestone: Option<MilestoneId>) -> Result<TaskId, Error> {
    let new = NewTask { title: "Ticket".into(), project, milestone, ..NewTask::default() };
    let action = TaskAction::new(Role::Operator, TaskOp::Create(new));
    hub.apply(&DataActor::Operator, &action)?;
    Ok(action.take().unwrap().0.created.unwrap())
}

fn set_history(hub: &Hub, id: TaskId, field: Field) -> Vec<(Value, Value)> {
    hub.read(|read| crate::data::history(read, id))
        .unwrap()
        .into_iter()
        .filter_map(|entry| match entry.change {
            Change::Set { field: found, from, to } if found == field => Some((from, to)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_pulled_ticket_carries_its_estimate_and_a_milestone_stored_after_it_is_set_on_it() {
    let hub = connected();
    store(&hub, with_projects(vec![pulled_project("pr-1", "Website")]));
    let mut found = ticket("i-1", "WW-1", "s-todo");
    found.project = Some("pr-1".into());
    found.milestone = Some("ms-1".into());
    found.estimate = Some(2);
    store(&hub, page(vec![found.clone()]));
    let one = task_of(&hub, "i-1");
    assert_eq!((one.estimate, one.milestone), (Some(2), None), "its milestone isn't stored yet");

    // The milestone arrives: the ticket is put in it (and one that has a milestone of its own isn't touched).
    store(&hub, with_milestones(vec![pulled_milestone("ms-1", "pr-1", "Document editor")]));
    let editor = milestone_of(&hub, "ms-1");
    assert_eq!((editor.project, editor.name.as_str()), (project_of(&hub, "pr-1").id, "Document editor"));
    assert_eq!(task_of(&hub, "i-1").milestone, Some(editor.id));
    assert_eq!(set_history(&hub, one.id, Field::Milestone).len(), 1);

    // The same page again changes nothing.
    let before = task_of(&hub, "i-1");
    store(&hub, with_milestones(vec![pulled_milestone("ms-1", "pr-1", "Document editor")]));
    store(&hub, page(vec![found]));
    assert_eq!(task_of(&hub, "i-1"), before);
}

#[test]
fn a_milestone_of_a_project_that_isnt_stored_is_skipped() {
    let hub = connected();
    store(&hub, with_milestones(vec![pulled_milestone("ms-9", "pr-gone", "Orphan")]));
    assert!(hub.read(|read| milestones::by_remote(read, LINEAR, "ms-9")).unwrap().is_none());
}

#[test]
fn only_linears_changed_milestone_counts_and_an_unsent_edit_is_kept() {
    let hub = connected();
    store(&hub, with_projects(vec![pulled_project("pr-1", "Website")]));
    store(
        &hub,
        with_milestones(vec![pulled_milestone("ms-1", "pr-1", "Editor"), pulled_milestone("ms-2", "pr-1", "Review")]),
    );
    let mut found = ticket("i-1", "WW-1", "s-todo");
    found.project = Some("pr-1".into());
    found.milestone = Some("ms-1".into());
    store(&hub, page(vec![found.clone()]));
    let id = task_of(&hub, "i-1").id;
    let (editor, review) = (milestone_of(&hub, "ms-1").id, milestone_of(&hub, "ms-2").id);
    assert_eq!(task(&hub, id).milestone, Some(editor));

    // Moved to Review here: waiting to be sent, Linear's old word doesn't undo it.
    edit(&hub, id, Edit { milestone: Some(Some(review)), ..Edit::default() }).unwrap();
    let sent = effects(&hub, "issue.update");
    assert_eq!((sent[0]["field"].as_str(), sent[0]["value"].as_str()), (Some("milestone"), Some("ms-2")));
    let mut again = found.clone();
    again.updated = 3_000;
    store(&hub, page(vec![again.clone()]));
    assert_eq!(task(&hub, id).milestone, Some(review));

    // A ticket whose milestone Linear clears has none here.
    let hub = connected();
    store(&hub, with_projects(vec![pulled_project("pr-1", "Website")]));
    store(&hub, with_milestones(vec![pulled_milestone("ms-1", "pr-1", "Editor")]));
    store(&hub, page(vec![found.clone()]));
    let id = task_of(&hub, "i-1").id;
    assert!(task(&hub, id).milestone.is_some());
    let mut cleared = found;
    cleared.milestone = None;
    cleared.updated = 4_000;
    store(&hub, page(vec![cleared]));
    assert_eq!(task(&hub, id).milestone, None);
}

#[test]
fn a_milestone_linear_no_longer_lists_is_archived_and_leaves_its_tickets() {
    let hub = connected();
    store(&hub, with_projects(vec![pulled_project("pr-1", "Website")]));
    store(&hub, with_milestones(vec![pulled_milestone("ms-1", "pr-1", "Editor")]));
    let mut found = ticket("i-1", "WW-1", "s-todo");
    found.project = Some("pr-1".into());
    found.milestone = Some("ms-1".into());
    store(&hub, page(vec![found]));
    let id = task_of(&hub, "i-1").id;
    assert!(task(&hub, id).milestone.is_some());
    let project = project_of(&hub, "pr-1").id;
    assert_eq!(hub.read(|read| open_milestone_ids(read, LINEAR, &["pr-1".to_owned()])).unwrap(), ["ms-1"]);

    let mut gone = page(Vec::new());
    gone.missing_milestones = vec!["ms-1".into()];
    store(&hub, gone);
    assert!(milestone_of(&hub, "ms-1").archived);
    assert_eq!(task(&hub, id).milestone, None);
    assert_eq!(hub.read(|read| milestones::milestones(read, project)).unwrap().len(), 0);
    assert_eq!(set_history(&hub, id, Field::Milestone).len(), 1, "taken out of it by Linear");
}

#[test]
fn a_milestone_needs_the_tickets_project_and_belongs_to_it() {
    let hub = connected();
    let (one, first) = linear_project(&hub, "Website");
    let (two, _) = linear_project(&hub, "Docs");
    store(&hub, with_projects(vec![pulled_project("pr-1", "Website")]));
    let _ = (first, two, one);

    let site = local_project(&hub, "Site");
    let docs = local_project(&hub, "Docs local");
    let editor =
        milestone_op(&hub, milestones::Op::Create { project: site, name: "Editor".into(), target: None }).unwrap();
    let id = local_ticket(&hub, None, None).unwrap();
    let err = edit(&hub, id, Edit { milestone: Some(Some(editor)), ..Edit::default() }).unwrap_err().to_string();
    assert!(err.contains(&format!("A milestone needs a project: put {id} in a project first")), "{err}");
    let err = local_ticket(&hub, None, Some(editor)).unwrap_err().to_string();
    assert!(err.contains("A milestone needs a project"), "{err}");

    edit(&hub, id, Edit { project: Some(Some(docs)), ..Edit::default() }).unwrap();
    let err = edit(&hub, id, Edit { milestone: Some(Some(editor)), ..Edit::default() }).unwrap_err().to_string();
    assert!(err.contains(&format!("Milestone {editor} is in {site}, not {docs}")), "{err}");

    // In its project it's accepted; a move to another project takes it out of the milestone.
    edit(&hub, id, Edit { project: Some(Some(site)), milestone: Some(Some(editor)), ..Edit::default() }).unwrap();
    assert_eq!(task(&hub, id).milestone, Some(editor));
    edit(&hub, id, Edit { project: Some(Some(docs)), ..Edit::default() }).unwrap();
    assert_eq!(task(&hub, id).milestone, None);
    assert_eq!(set_history(&hub, id, Field::Milestone).len(), 2);
    // Taking it out of its project does the same.
    edit(&hub, id, Edit { project: Some(Some(site)), milestone: Some(Some(editor)), ..Edit::default() }).unwrap();
    edit(&hub, id, Edit { project: Some(None), ..Edit::default() }).unwrap();
    assert_eq!(task(&hub, id).milestone, None);
}

#[test]
fn local_milestones_are_made_renamed_and_removed_with_their_tickets_and_a_linear_projects_are_not() {
    let hub = connected();
    let site = local_project(&hub, "Site");
    let a = milestone_op(&hub, milestones::Op::Create { project: site, name: "Alpha".into(), target: None }).unwrap();
    let b = milestone_op(&hub, milestones::Op::Create { project: site, name: "Beta".into(), target: None }).unwrap();
    let names = |hub: &Hub| -> Vec<String> {
        hub.read(|read| milestones::milestones(read, site)).unwrap().into_iter().map(|m| m.name).collect()
    };
    assert_eq!(names(&hub), ["Alpha", "Beta"]);
    let err = milestone_op(&hub, milestones::Op::Create { project: site, name: "alpha".into(), target: None });
    assert!(err.unwrap_err().to_string().contains("already has a milestone named alpha"));
    milestone_op(&hub, milestones::Op::Rename { id: b, name: "Gamma".into() }).unwrap();
    assert_eq!(hub.read(|read| Ok(milestones::resolve(read, site, "gamma"))).unwrap(), Ok(b));
    assert_eq!(hub.read(|read| Ok(milestones::resolve(read, site, &a.to_string()))).unwrap(), Ok(a));
    let miss = hub.read(|read| Ok(milestones::resolve(read, site, "Delta"))).unwrap().unwrap_err();
    assert_eq!(miss, format!("No milestone \"Delta\" in {site} (Site); its milestones are Alpha, Gamma"));

    let id = local_ticket(&hub, Some(site), Some(a)).unwrap();
    assert_eq!(hub.read(|read| milestones::open_tickets(read, a)).unwrap(), 1);
    milestone_op(&hub, milestones::Op::Remove(a)).unwrap();
    assert_eq!(task(&hub, id).milestone, None, "removing it takes its tickets out");
    assert_eq!(set_history(&hub, id, Field::Milestone).len(), 1);
    assert_eq!(names(&hub), ["Gamma"]);
    // A removed milestone can't be chosen any more.
    let err = edit(&hub, id, Edit { milestone: Some(Some(a)), ..Edit::default() }).unwrap_err().to_string();
    assert!(err.contains("There's no milestone"), "{err}");

    // Those of a Linear project are managed there.
    let (linear, _) = linear_project(&hub, "Linear site");
    let err = milestone_op(&hub, milestones::Op::Create { project: linear, name: "New".into(), target: None });
    assert!(err.unwrap_err().to_string().contains(&format!("Manage milestones of {linear} in Linear")));
    let _ = project(&hub, linear);
}

fn linear_new(project: Option<ProjectId>, milestone: Option<MilestoneId>, estimate: Option<u32>) -> NewTask {
    NewTask {
        title: "Sign documents".into(),
        project,
        milestone,
        estimate,
        host: Some(Box::new(NewHost { host: Some(LINEAR), team: "WW".into(), ..NewHost::default() })),
        ..NewTask::default()
    }
}

#[test]
fn a_ticket_made_for_linear_with_a_project_milestone_and_estimate_sends_all_three() {
    let hub = connected();
    store(&hub, with_projects(vec![pulled_project("pr-1", "Website")]));
    store(&hub, with_milestones(vec![pulled_milestone("ms-1", "pr-1", "Document editor")]));
    let (site, editor) = (project_of(&hub, "pr-1").id, milestone_of(&hub, "ms-1").id);

    let action = TaskAction::new(Role::Operator, TaskOp::Create(linear_new(Some(site), Some(editor), Some(2))));
    let applied = hub.apply(&DataActor::Operator, &action).unwrap();
    let id = action.take().unwrap().0.created.unwrap();
    let create = &applied.effects[0];
    assert_eq!(create.kind, "issue.create");
    assert_eq!(
        (create.payload["project"].as_str(), create.payload["milestone"].as_str(), create.payload["estimate"].as_u64()),
        (Some("pr-1"), Some("ms-1"), Some(2))
    );
    assert_eq!((task(&hub, id).estimate, task(&hub, id).milestone), (Some(2), Some(editor)));

    // The answer keeps them as what Linear has, so a pull that says the same changes nothing.
    let sent: IssueCreate = serde_json::from_value(create.payload.clone()).unwrap();
    let mut issue = ticket(&sent.id, "WW-77", "s-back");
    (issue.project, issue.milestone, issue.estimate) = (Some("pr-1".into()), Some("ms-1".into()), Some(2));
    hub.apply(&connector(), &LinearEditAction::IssueCreated { create: sent, issue: issue.clone() }).unwrap();
    let before = task(&hub, id);
    store(&hub, page(vec![issue]));
    assert_eq!((task(&hub, id).estimate, task(&hub, id).milestone), (before.estimate, before.milestone));
}

#[test]
fn an_estimate_must_be_on_the_teams_scale() {
    let hub = connected();
    let err = run(&hub, TaskOp::Create(linear_new(None, None, Some(4)))).unwrap_err().to_string();
    assert!(err.contains("WW estimates in t-shirt sizes: XS (1), S (2), M (3), L (5), XL (8)"), "{err}");
    assert!(kinds(&hub).is_empty(), "nothing was queued");

    let id = make_ticket(&hub, "i-1");
    let err = edit(&hub, id, Edit { estimate: Some(Some(13)), ..Edit::default() }).unwrap_err().to_string();
    assert!(err.contains("WW estimates in t-shirt sizes"), "{err}");
    assert_eq!(task(&hub, id).estimate, None);
    edit(&hub, id, Edit { estimate: Some(Some(3)), ..Edit::default() }).unwrap();
    edit(&hub, id, Edit { estimate: Some(None), ..Edit::default() }).unwrap();
    let sent = effects(&hub, "issue.update");
    // The second edit's value is Linear's old one: the two collapse into what changes.
    assert!(sent.iter().all(|edit| edit["field"] == "estimate"), "{sent:?}");

    // A team that doesn't estimate refuses any.
    let verified = ConnectionAction::Verified {
        host: LINEAR,
        viewer: Account { id: "u-ada".into(), login: Some("ada".into()), url: None },
        teams: vec![Team {
            id: "team-ww".into(),
            key: "WW".into(),
            name: "Workgenius".into(),
            estimates: EstimateScale::default(),
        }],
        repos: Vec::new(),
        from_cli: false,
    };
    hub.apply(&connector(), &verified).unwrap();
    let err = edit(&hub, id, Edit { estimate: Some(Some(2)), ..Edit::default() }).unwrap_err().to_string();
    assert!(err.contains("Team WW doesn't use estimates"), "{err}");
}

#[test]
fn a_project_change_goes_out_before_the_milestone_change() {
    let hub = connected();
    store(&hub, with_projects(vec![pulled_project("pr-1", "Website"), pulled_project("pr-2", "Docs")]));
    store(
        &hub,
        with_milestones(vec![pulled_milestone("ms-1", "pr-1", "Editor"), pulled_milestone("ms-2", "pr-2", "Guides")]),
    );
    let id = make_ticket(&hub, "i-1");
    let (first, second) = (project_of(&hub, "pr-1").id, project_of(&hub, "pr-2").id);
    let (editor, guides) = (milestone_of(&hub, "ms-1").id, milestone_of(&hub, "ms-2").id);
    edit(&hub, id, Edit { project: Some(Some(first)), milestone: Some(Some(editor)), ..Edit::default() }).unwrap();
    let fields: Vec<(String, Value)> = effects(&hub, "issue.update")
        .into_iter()
        .map(|edit| (edit["field"].as_str().unwrap().to_owned(), edit["value"].clone()))
        .collect();
    assert_eq!(fields, [("project".to_owned(), "pr-1".into()), ("milestone".to_owned(), "ms-1".into())]);

    // Moving the ticket to another project sends the project, then clears its milestone there.
    edit(&hub, id, Edit { project: Some(Some(second)), ..Edit::default() }).unwrap();
    assert_eq!(task(&hub, id).milestone, None);
    let sent = effects(&hub, "issue.update");
    let last = sent.last().unwrap();
    assert_eq!((last["field"].as_str(), last["value"].is_null()), (Some("milestone"), true), "{sent:?}");
    edit(&hub, id, Edit { milestone: Some(Some(guides)), ..Edit::default() }).unwrap();
    assert_eq!(effects(&hub, "issue.update").last().unwrap()["value"], "ms-2");
}

#[test]
fn a_milestone_of_a_local_project_stays_here() {
    let hub = connected();
    let site = local_project(&hub, "Local site");
    let editor =
        milestone_op(&hub, milestones::Op::Create { project: site, name: "Editor".into(), target: None }).unwrap();
    let id = make_ticket(&hub, "i-1");
    let before = kinds(&hub).len();
    edit(&hub, id, Edit { project: Some(Some(site)), milestone: Some(Some(editor)), ..Edit::default() }).unwrap();
    assert_eq!(task(&hub, id).milestone, Some(editor));
    assert_eq!(kinds(&hub).len(), before, "a local project and its milestone aren't sent");
}
