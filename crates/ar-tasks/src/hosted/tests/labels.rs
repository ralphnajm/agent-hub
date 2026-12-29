//! Labels on tickets: pulled, offered, queued and sent.

use super::projects::{connected, effects, kinds, make_ticket, task};
use super::*;
use crate::hosted::linear_edits::{IssueCreate, LinearEditAction};
use crate::labels::{self, CreateLabel, Label, LabelId};
use crate::{Edit, NewHost, NewTask, Op as TaskOp, Role, TaskAction};

fn pulled_label(id: &str, name: &str, team: Option<&str>) -> PulledLabel {
    PulledLabel {
        id: id.into(),
        name: name.into(),
        color: "#eb5757".into(),
        team: team.map(str::to_owned),
        archived: false,
    }
}

fn with_labels(found: Vec<PulledLabel>) -> Pulled {
    let mut pulled = page(Vec::new());
    pulled.labels = Some(found);
    pulled
}

fn workspace() -> Vec<PulledLabel> {
    vec![
        pulled_label("lab-bug", "Bug", None),
        pulled_label("lab-ui", "UI", Some("team-ww")),
        pulled_label("lab-ops", "Ops", Some("team-ops")),
    ]
}

fn ids(found: &[&str]) -> Vec<LabelId> {
    found.iter().map(|id| LabelId((*id).to_owned())).collect()
}

fn label(hub: &Hub, id: &str) -> Label {
    hub.read(labels::all).unwrap().into_iter().find(|label| label.id.0 == id).unwrap()
}

fn create_label(hub: &Hub, name: &str) -> LabelId {
    let action = CreateLabel::new(Role::Operator, name);
    hub.apply(&DataActor::Operator, &action).unwrap();
    action.take().unwrap()
}

fn run(hub: &Hub, op: TaskOp) -> Result<ar_data::Applied, Error> {
    hub.apply(&DataActor::Operator, &TaskAction::new(Role::Operator, op))
}

fn set_labels(hub: &Hub, id: TaskId, labels: Vec<LabelId>) -> Result<ar_data::Applied, Error> {
    run(hub, TaskOp::Edit { id, edit: Edit { labels: Some(labels), ..Edit::default() } })
}

fn issue(labels: &[&str], updated: i64) -> PulledTicket {
    let mut found = ticket("i-1", "WW-1", "s-todo");
    found.labels = labels.iter().map(|id| (*id).to_owned()).collect();
    found.updated = updated;
    found
}

#[test]
fn a_pulled_ticket_carries_its_labels_and_one_gone_from_the_workspace_is_archived() {
    let hub = connected();
    store(&hub, with_labels(workspace()));
    // One the reference read hasn't listed yet is carried all the same.
    store(&hub, page(vec![issue(&["lab-bug", "lab-new"], 3_000)]));
    let one = task_of(&hub, "i-1");
    assert_eq!(one.labels, ids(&["lab-bug", "lab-new"]));
    store(&hub, page(vec![issue(&["lab-new", "lab-bug"], 4_000)]));
    assert_eq!(task_of(&hub, "i-1").labels, one.labels, "the same set in another order changes nothing");

    store(&hub, with_labels(vec![pulled_label("lab-ui", "Interface", Some("team-ww"))]));
    assert!(label(&hub, "lab-bug").archived);
    assert_eq!(label(&hub, "lab-ui").name, "Interface");
    // A page that didn't read them all says nothing of them.
    store(&hub, page(Vec::new()));
    assert!(!label(&hub, "lab-ui").archived);
}

#[test]
fn a_label_edit_sends_what_was_added_and_removed_and_leaves_labels_unknown_here_alone() {
    let hub = connected();
    store(&hub, with_labels(workspace()));
    store(&hub, page(vec![issue(&["lab-new", "lab-bug"], 3_000)]));
    let id = task_of(&hub, "i-1").id;
    set_labels(&hub, id, ids(&["lab-new", "lab-ui"])).unwrap();
    let sent = effects(&hub, "issue.update");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["field"], "labels");
    assert_eq!(sent[0]["was"], serde_json::json!(["lab-bug", "lab-new"]));
    assert_eq!(sent[0]["value"], serde_json::json!(["lab-new", "lab-ui"]));

    // Linear still saying the old set doesn't undo the edit waiting to go.
    store(&hub, page(vec![issue(&["lab-new", "lab-bug"], 4_000)]));
    assert_eq!(task(&hub, id).labels, ids(&["lab-new", "lab-ui"]));
}

#[test]
fn a_label_edit_made_after_one_was_sent_counts_from_it() {
    let hub = connected();
    store(&hub, with_labels(workspace()));
    store(&hub, page(vec![issue(&["lab-bug"], 3_000)]));
    let id = task_of(&hub, "i-1").id;
    let applied = set_labels(&hub, id, Vec::new()).unwrap();
    let edit = serde_json::from_value(applied.effects[0].payload.clone()).unwrap();
    let sent = LinearEditAction::IssueSent { id: applied.effects[0].id.clone(), edit };
    hub.apply(&connector(), &sent).unwrap();
    set_labels(&hub, id, ids(&["lab-ui"])).unwrap();
    assert_eq!(effects(&hub, "issue.update").last().unwrap()["was"], serde_json::json!([]));
}

#[test]
fn a_linear_ticket_takes_only_its_teams_and_the_workspaces_labels() {
    let hub = connected();
    store(&hub, with_labels(workspace()));
    let id = make_ticket(&hub, "i-1");
    let local = create_label(&hub, "Mine");
    for refused in [ids(&["lab-ops"]), vec![local], ids(&["lab-none"])] {
        assert!(set_labels(&hub, id, refused).is_err());
    }
    assert!(kinds(&hub).is_empty(), "nothing was queued");
    set_labels(&hub, id, ids(&["lab-bug", "lab-ui"])).unwrap();
}

#[test]
fn a_local_label_is_made_once_and_a_ticket_moved_to_linear_takes_the_teams_of_its_name() {
    let hub = connected();
    store(&hub, with_labels(workspace()));
    let bug = create_label(&hub, " bug ");
    let mine = create_label(&hub, "Mine");
    assert_eq!(create_label(&hub, "BUG"), bug);
    assert!(bug.is_local() && bug != mine);

    let new = NewTask { title: "Ticket".into(), labels: vec![bug, mine.clone()], ..NewTask::default() };
    let action = TaskAction::new(Role::Operator, TaskOp::Create(new));
    hub.apply(&DataActor::Operator, &action).unwrap();
    let id = action.take().unwrap().0.created.unwrap();
    let moved = LinearEditAction::MoveToLinear { task: id, team: "WW".into() };
    let applied = hub.apply(&DataActor::Operator, &moved).unwrap();
    let create: IssueCreate = serde_json::from_value(applied.effects[0].payload.clone()).unwrap();
    assert_eq!(create.labels, ["lab-bug"]);
    // What Linear has no label for stays on the ticket, also once Linear says what it has.
    assert_eq!(task(&hub, id).labels, [LabelId("lab-bug".into()), mine.clone()]);
    let mut found = ticket(&create.id, "WW-9", "s-todo");
    found.labels = create.labels.clone();
    hub.apply(&connector(), &LinearEditAction::IssueCreated { create, issue: found.clone() }).unwrap();
    store(&hub, page(vec![found]));
    assert_eq!(task(&hub, id).labels, [LabelId("lab-bug".into()), mine]);

    // Made for Linear from the start, its labels go with it.
    let host = Some(Box::new(NewHost { host: Some(LINEAR), team: "WW".into(), ..NewHost::default() }));
    let new = NewTask { title: "Signed".into(), labels: ids(&["lab-ui"]), host, ..NewTask::default() };
    let applied = run(&hub, TaskOp::Create(new)).unwrap();
    assert_eq!(applied.effects[0].payload["labels"], serde_json::json!(["lab-ui"]));
}
