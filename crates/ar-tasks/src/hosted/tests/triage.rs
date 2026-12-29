//! What comes in waits in Triage until someone decides on it, and only that moves it in Linear.

use serde_json::json;

use super::*;
use crate::connection::StateMap;
use crate::hosted::linear_edits::LinearEditAction;
use crate::{AgentChange, Edit, Op, Role, TaskAction};

const TRIAGE: &str = "s-tri";

fn with_triage(at: usize) -> Vec<WorkflowState> {
    let mut states = team_states();
    states.insert(at, state(TRIAGE, "Triage", "triage"));
    states
}

fn triage_page(mut tickets: Vec<PulledTicket>) -> Pulled {
    for ticket in &mut tickets {
        if ticket.state.is_none() {
            ticket.state = Some(state(TRIAGE, "Triage", "triage"));
        }
    }
    let mut pulled = page(tickets);
    // Where Triage comes first, as Linear orders it.
    pulled.teams[0].states = with_triage(0);
    pulled
}

/// A hub with WW-1, in Triage in Linear.
fn triaged() -> (Hub, Task) {
    let hub = hub();
    store(&hub, triage_page(vec![ticket("i-1", "WW-1", TRIAGE)]));
    let task = task_of(&hub, "i-1");
    (hub, task)
}

fn say(hub: &Hub, role: &Role, op: Op) -> Task {
    let actor = crate::data::actor(role);
    hub.apply(&actor, &TaskAction::new(role.clone(), op)).unwrap();
    task_of(hub, "i-1")
}

fn to(task: &Task, status: Status) -> Op {
    Op::SetStatus { id: task.id, status, comment: None }
}

/// The issue updates waiting to go to Linear, as (field, value).
fn queued(hub: &Hub) -> Vec<(String, Value)> {
    hub.read(|read| read.unsent("linear"))
        .unwrap()
        .into_iter()
        .filter(|row| row.effect.kind == "issue.update")
        .map(|row| {
            let payload = row.effect.payload;
            (payload["field"].as_str().unwrap().to_owned(), payload["value"].clone())
        })
        .collect()
}

fn states_queued(hub: &Hub) -> Vec<Value> {
    queued(hub).into_iter().filter(|(field, _)| field == "state").map(|(_, value)| value).collect()
}

#[test]
fn a_ticket_in_a_triage_state_is_in_triage_until_its_decided_on() {
    let (hub, task) = triaged();
    assert!(task.in_triage() && task.status == Status::Backlog);
    assert_eq!(task.status_label(), "Triage");
    store(&hub, triage_page(vec![ticket("i-2", "WW-2", "s-back")]));
    assert!(!task_of(&hub, "i-2").in_triage());
}

#[test]
fn accepting_keeps_it_in_backlog_and_moves_it_there() {
    let (hub, task) = triaged();
    let task = say(&hub, &Role::Operator, to(&task, Status::Backlog));
    assert!(!task.in_triage() && task.status == Status::Backlog);
    assert_eq!(queued(&hub), [("state".to_owned(), json!("s-back"))]);
    assert_eq!(history(&hub, &task).last().unwrap().change, Change::Accepted);
    // Said again, there's nothing left to accept.
    say(&hub, &Role::Operator, to(&task, Status::Backlog));
    assert_eq!((queued(&hub).len(), history(&hub, &task).len()), (1, 2));
}

#[test]
fn to_do_and_cancelled_leave_triage_and_send_their_states() {
    for (status, sent) in [(Status::ToDo, "s-todo"), (Status::Cancelled, "s-cancel")] {
        let (hub, task) = triaged();
        let task = say(&hub, &Role::Operator, to(&task, status));
        assert!(!task.in_triage() && task.status == status);
        assert_eq!(queued(&hub), [("state".to_owned(), json!(sent))]);
        // Back to Backlog by hand, it was decided on.
        let task = say(&hub, &Role::Operator, to(&task, Status::Backlog));
        assert!(!task.in_triage());
        assert_eq!(states_queued(&hub).last(), Some(&json!("s-back")));
    }
}

#[test]
fn assigning_it_sends_the_assignee_and_leaves_it_in_triage() {
    let (hub, task) = triaged();
    let assign = Op::Assign { id: task.id, assignee: Some(Assignee::operator()), agent: AgentChange::Keep };
    let task = say(&hub, &Role::Operator, assign);
    assert!(task.in_triage());
    assert_eq!(queued(&hub), [("assignee".to_owned(), json!("u-ada"))]);
}

#[test]
fn nothing_but_a_decision_moves_it_out_of_triage_in_linear() {
    let (hub, task) = triaged();
    let edit = Edit {
        title: Some("Clearer".into()),
        purpose: Some("What happens".into()),
        priority: Some(Priority::High),
        ..Edit::default()
    };
    assert!(say(&hub, &Role::Operator, Op::Edit { id: task.id, edit }).in_triage());
    // Blocked to ask someone, and out of it again.
    let ask = Op::SetStatus {
        id: task.id,
        status: Status::Blocked,
        comment: Some("Is it real, [@Hubie](ar-mention:bot/hubie)?".into()),
    };
    assert_eq!(say(&hub, &Role::Operator, ask).status, Status::Blocked);
    assert!(say(&hub, &Role::Operator, to(&task, Status::Backlog)).in_triage());
    // An agent repeats the status it has.
    let thread = crate::ThreadRef { repo: "/work/demo".into(), id: "t-1".into() };
    say(&hub, &Role::Operator, Op::Attach { id: task.id, thread: thread.clone(), executing: true });
    assert!(say(&hub, &Role::Agent { thread }, to(&task, Status::Backlog)).in_triage());
    assert_eq!(states_queued(&hub), Vec::<Value>::new());
    assert_eq!(queued(&hub).len(), 3);
    // A bot decides, as the operator does.
    assert!(!say(&hub, &Role::Bot { id: "hubie".into() }, to(&task, Status::Backlog)).in_triage());
    assert_eq!(states_queued(&hub), [json!("s-back")]);
}

#[test]
fn accepted_offline_it_stays_accepted_through_a_pull_that_still_says_triage() {
    let (hub, task) = triaged();
    say(&hub, &Role::Operator, to(&task, Status::Backlog));
    let mut again = ticket("i-1", "WW-1", TRIAGE);
    again.title = "Renamed there".into();
    again.updated = 3_000;
    store(&hub, triage_page(vec![again]));
    let task = task_of(&hub, "i-1");
    assert_eq!((task.title.as_str(), task.in_triage()), ("Renamed there", false));
    assert_eq!(states_queued(&hub), [json!("s-back")]);
}

#[test]
fn moved_on_in_linear_meanwhile_linear_wins() {
    let (hub, task) = triaged();
    say(&hub, &Role::Operator, to(&task, Status::Backlog));
    let mut moved = ticket("i-1", "WW-1", "s-todo");
    moved.updated = 3_000;
    store(&hub, triage_page(vec![moved]));
    assert_eq!(task_of(&hub, "i-1").status, Status::ToDo);
    assert_eq!(states_queued(&hub), Vec::<Value>::new());
}

#[test]
fn discarding_the_change_puts_it_back_in_triage() {
    for status in [Status::Backlog, Status::ToDo] {
        let (hub, task) = triaged();
        say(&hub, &Role::Operator, to(&task, status));
        let id = hub.read(|read| read.unsent("linear")).unwrap()[0].effect.id.clone();
        hub.apply(&DataActor::Operator, &LinearEditAction::Discard { id }).unwrap();
        assert!(task_of(&hub, "i-1").in_triage());
        assert_eq!(queued(&hub), []);
    }
}

#[test]
fn put_back_in_triage_in_linear_its_to_be_decided_on_again() {
    let (hub, task) = triaged();
    say(&hub, &Role::Operator, to(&task, Status::ToDo));
    let row = hub.read(|read| read.unsent("linear")).unwrap().remove(0);
    let edit = serde_json::from_value(row.effect.payload).unwrap();
    hub.apply(&connector(), &LinearEditAction::IssueSent { id: row.effect.id.clone(), edit }).unwrap();
    // The state it was sent to has its type too.
    assert_eq!(task_of(&hub, "i-1").remote_state.unwrap().kind.as_deref(), Some("unstarted"));
    // Moved there since, and then back to Triage.
    for (state, updated, triage) in [("s-prog", 3_000, false), (TRIAGE, 4_000, true)] {
        let mut moved = ticket("i-1", "WW-1", state);
        moved.updated = updated;
        store(&hub, triage_page(vec![moved]));
        assert_eq!(task_of(&hub, "i-1").in_triage(), triage);
    }
}

#[test]
fn no_status_is_sent_as_triage_wherever_it_comes() {
    for at in [0, 3] {
        let map = StateMap::build(with_triage(at));
        assert_eq!(map.outgoing(Status::Backlog), Some("s-back"));
    }
    let (hub, _) = triaged();
    let choose =
        ConnectionAction::SetStateOut { team: "team-ww".into(), status: Status::Backlog, state: Some(TRIAGE.into()) };
    assert!(hub.apply(&DataActor::Operator, &choose).is_err());
}

#[test]
fn a_status_kept_here_leaves_triage_and_sends_nothing() {
    let (hub, task) = triaged();
    let keep = ConnectionAction::SetStateOut { team: "team-ww".into(), status: Status::Backlog, state: None };
    hub.apply(&DataActor::Operator, &keep).unwrap();
    assert!(!say(&hub, &Role::Operator, to(&task, Status::Backlog)).in_triage());
    assert_eq!(queued(&hub), []);
}
