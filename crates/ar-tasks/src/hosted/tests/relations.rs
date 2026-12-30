//! Blocked-by relations and watchers of Linear tickets: sent to Linear, read back, and kept
//! when Linear can't hold them.
#![allow(clippy::redundant_closure_for_method_calls)]

use super::*;
use crate::hosted::linear_edits::LinearEditAction;
use crate::model::Party;
use crate::{Op, Role, TaskAction};
use ar_data::Applied;

fn run(hub: &Hub, op: Op) -> Result<Applied, Error> {
    hub.apply(&DataActor::Operator, &TaskAction::new(Role::Operator, op))
}

fn task(hub: &Hub, id: TaskId) -> Task {
    hub.read(|read| read.get::<Task>(&id.key())).unwrap().unwrap()
}

fn kinds(hub: &Hub) -> Vec<String> {
    hub.pending_effects("linear").unwrap().into_iter().map(|effect| effect.kind).collect()
}

/// Two Linear tickets, WW-1 and WW-2, and a local one.
fn setup() -> (Hub, TaskId, TaskId, TaskId) {
    let hub = create::connected();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo"), ticket("i-2", "WW-2", "s-todo")]));
    let local = hub
        .apply(
            &DataActor::Operator,
            &TaskAction::new(
                Role::Operator,
                Op::Create(crate::NewTask { title: "Local".into(), ..Default::default() }),
            ),
        )
        .map(|_| {
            hub.read(|read| read.all::<Task>()).unwrap().into_iter().find(|task| task.remote.is_none()).unwrap().id
        })
        .unwrap();
    let (one, two) = (task_of(&hub, "i-1").id, task_of(&hub, "i-2").id);
    (hub, one, two, local)
}

/// Grace's id here, once a pull has brought her as a watcher of WW-1.
fn grace(hub: &Hub) -> Party {
    let mut watched = ticket("i-1", "WW-1", "s-todo");
    watched.subscribers = vec!["u-grace".into()];
    watched.updated = 3_000;
    store(hub, page(vec![watched]));
    task_of(hub, "i-1").watchers.into_iter().find(|party| !party.is_operator()).unwrap()
}

#[test]
fn blocking_by_another_linear_ticket_queues_a_relation_and_unblocking_removes_it() {
    let (hub, one, two, _) = setup();
    let applied = run(&hub, Op::Block { id: one, by: two }).unwrap();
    assert_eq!(applied.effects.len(), 1);
    let effect = &applied.effects[0];
    assert_eq!(effect.kind, "relation.create");
    assert_eq!(
        (effect.payload["issue"].as_str(), effect.payload["blocker_issue"].as_str()),
        (Some("i-1"), Some("i-2"))
    );
    assert_eq!(task(&hub, one).blocked_by, [two]);
    // Taking it back before it went out is a delete behind the create.
    let applied = run(&hub, Op::Unblock { id: one, by: two }).unwrap();
    assert_eq!(applied.effects[0].kind, "relation.delete");
    assert_eq!(kinds(&hub), ["relation.create", "relation.delete"]);
    assert_eq!(task(&hub, one).blocked_by, Vec::<TaskId>::new());
}

#[test]
fn blocking_by_a_local_ticket_stays_here_with_no_effect_and_with_the_team_off() {
    let (hub, one, _, local) = setup();
    disable_team(&hub);
    let applied = run(&hub, Op::Block { id: one, by: local }).unwrap();
    assert!(applied.effects.is_empty(), "{:?}", applied.effects);
    assert_eq!(task(&hub, one).blocked_by, [local]);
}

#[test]
fn a_relation_between_linear_tickets_is_refused_while_their_team_is_off() {
    let (hub, one, two, _) = setup();
    disable_team(&hub);
    let refused = run(&hub, Op::Block { id: one, by: two }).unwrap_err().to_string();
    assert!(refused.contains("Enable this ticket"), "{refused}");
}

#[test]
fn a_person_with_a_linear_account_is_subscribed_and_others_and_bots_stay_local() {
    let (hub, one, _, _) = setup();
    let grace = grace(&hub);
    let applied = run(&hub, Op::SetWatcher { id: one, party: grace.clone(), watch: false }).unwrap();
    assert_eq!(applied.effects.len(), 1);
    assert_eq!(applied.effects[0].kind, "issue.unsubscribe");
    assert_eq!(applied.effects[0].payload["account"].as_str(), Some("u-grace"));
    let applied = run(&hub, Op::SetWatcher { id: one, party: grace, watch: true }).unwrap();
    assert_eq!(applied.effects[0].kind, "issue.subscribe");

    crate::participants::store_bot(&hub, "hubie", "Hubie");
    let nobody = Party::Person { id: "no-account".into() };
    for party in [nobody, Party::Bot { id: "hubie".into() }] {
        let applied = run(&hub, Op::SetWatcher { id: one, party: party.clone(), watch: true }).unwrap();
        assert!(applied.effects.is_empty(), "{party:?}: {:?}", applied.effects);
        assert!(task(&hub, one).watchers.contains(&party));
    }
}

#[test]
fn a_pull_keeps_local_blockers_and_watchers_and_what_waits_to_be_sent_and_brings_linears() {
    let (hub, one, two, local) = setup();
    let nobody = Party::Person { id: "no-account".into() };
    run(&hub, Op::Block { id: one, by: local }).unwrap();
    run(&hub, Op::SetWatcher { id: one, party: nobody.clone(), watch: true }).unwrap();
    run(&hub, Op::Block { id: one, by: two }).unwrap();
    let mut pulled = ticket("i-1", "WW-1", "s-todo");
    pulled.updated = 3_000;
    store(&hub, page(vec![pulled.clone()]));
    let kept = task(&hub, one);
    assert_eq!(kept.blocked_by, [local, two], "a create that hasn't gone out survives a pull without it");
    assert!(kept.watchers.contains(&nobody));
}

#[test]
fn a_relation_added_in_linear_appears_and_a_pending_removal_survives_a_pull() {
    let (hub, one, two, _) = setup();
    let mut pulled = ticket("i-1", "WW-1", "s-todo");
    pulled.blocked_by = vec!["i-2".into()];
    pulled.updated = 3_000;
    store(&hub, page(vec![pulled.clone()]));
    assert_eq!(task(&hub, one).blocked_by, [two]);
    assert_eq!(kinds(&hub), Vec::<String>::new());
    run(&hub, Op::Unblock { id: one, by: two }).unwrap();
    pulled.updated = 4_000;
    store(&hub, page(vec![pulled]));
    assert!(task(&hub, one).blocked_by.is_empty(), "the removal that waits is the ticket's word");
    // Once that is given up, Linear's word counts again.
    let id = hub.pending_effects("linear").unwrap()[0].id.clone();
    hub.apply(&DataActor::Operator, &LinearEditAction::Discard { id }).unwrap();
    assert_eq!(task(&hub, one).blocked_by, [two]);
    // And a relation Linear no longer has goes.
    let mut gone = ticket("i-1", "WW-1", "s-todo");
    gone.updated = 5_000;
    store(&hub, page(vec![gone]));
    assert_eq!(task(&hub, one).blocked_by, Vec::<TaskId>::new());
}

#[test]
fn a_new_tickets_relations_and_subscriptions_follow_its_creation_and_keeping_it_local_drops_them() {
    let (hub, one, ..) = setup();
    let grace = grace(&hub);
    let host = crate::NewHost { host: Some(LINEAR), team: "WW".into(), ..Default::default() };
    let new = crate::NewTask { title: "Blocker".into(), host: Some(Box::new(host)), ..Default::default() };
    let create = TaskAction::new(Role::Operator, Op::Create(new));
    hub.apply(&DataActor::Operator, &create).unwrap();
    let id = create.take().unwrap().0.created.unwrap();
    run(&hub, Op::Block { id: one, by: id }).unwrap();
    run(&hub, Op::SetWatcher { id, party: grace, watch: true }).unwrap();
    assert_eq!(kinds(&hub), ["issue.create", "relation.create", "issue.subscribe"]);
    let create = hub.pending_effects("linear").unwrap().remove(0);
    hub.apply(&DataActor::Operator, &LinearEditAction::KeepLocal { id: create.id }).unwrap();
    assert_eq!(kinds(&hub), Vec::<String>::new());
    assert_eq!(task(&hub, one).blocked_by, [id], "it stays blocked here");
}

#[test]
fn discarding_a_relation_or_a_subscription_puts_it_back() {
    let (hub, one, two, _) = setup();
    run(&hub, Op::Block { id: one, by: two }).unwrap();
    let id = hub.pending_effects("linear").unwrap()[0].id.clone();
    hub.apply(&DataActor::Operator, &LinearEditAction::Discard { id }).unwrap();
    assert_eq!(task(&hub, one).blocked_by, Vec::<TaskId>::new());
    assert_eq!(kinds(&hub), Vec::<String>::new());

    let grace = grace(&hub);
    run(&hub, Op::SetWatcher { id: one, party: grace.clone(), watch: false }).unwrap();
    let id = hub.pending_effects("linear").unwrap()[0].id.clone();
    hub.apply(&DataActor::Operator, &LinearEditAction::Discard { id }).unwrap();
    assert!(task(&hub, one).watchers.contains(&grace));
}

/// Grace with a second account in Linear, closed, that holds WW-1.
fn grace_twice(hub: &Hub) -> Party {
    let mut held = ticket("i-1", "WW-1", "s-todo");
    held.assignee = Some("u-grace-old".into());
    held.updated = 3_000;
    let mut pulled = page(vec![held]);
    pulled.people.push(PulledPerson { active: false, ..person("u-grace-old", "Grace", "grace@example.test") });
    store(hub, pulled);
    task_of(hub, "i-1").assignee.party().unwrap()
}

#[test]
fn an_issue_a_second_account_holds_stays_with_it_and_unwatching_goes_to_each() {
    let (hub, one, _, _) = setup();
    let grace = grace_twice(&hub);
    let person = hub.read(|read| read.all::<Person>()).unwrap().into_iter().find(|p| p.party() == grace).unwrap();
    assert_eq!((person.accounts[&LINEAR].len(), person.account(LINEAR).unwrap().id.as_str()), (2, "u-grace"));
    let assign = |assignee: Assignee| {
        let op = Op::Assign { id: one, assignee: Some(assignee), agent: crate::AgentChange::Keep };
        run(&hub, op).unwrap().effects
    };
    // Hers already: nothing to send, whichever account it is.
    assert_eq!(assign(grace.clone().into()), []);
    assert_eq!(assign(Assignee::operator())[0].payload["value"], "u-ada");
    // Given back, it's as it was there.
    assert_eq!(assign(grace.clone().into())[0].payload["value"], "u-grace-old");

    let watch = |watch| run(&hub, Op::SetWatcher { id: one, party: grace.clone(), watch }).unwrap().effects;
    let sent = |effects: Vec<ar_data::Effect>| -> Vec<(String, Value)> {
        effects.into_iter().map(|effect| (effect.kind, effect.payload["account"].clone())).collect()
    };
    assert_eq!(sent(watch(true)), [("issue.subscribe".to_owned(), json!("u-grace"))]);
    let both = ["u-grace", "u-grace-old"].map(|account| ("issue.unsubscribe".to_owned(), json!(account)));
    assert_eq!(sent(watch(false)), both);
}
