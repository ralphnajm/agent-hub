//! Replies to comments on a Linear ticket: those pulled find their comment whenever it comes, and those made here
//! name it by its entry until they're sent.

// The method path isn't general over the reader's lifetime.
#![allow(clippy::redundant_closure_for_method_calls)]

use ar_data::Hub;

use super::super::PulledComment;
use super::super::linear_edits::{CommentCreate, LinearEditAction};
use super::{Change, HistoryEntry, RemoteId, TaskId, comment, connector, hub, page, store, task_of, ticket};
use crate::history::ReplyTo;
use crate::{Op, Role, TaskAction};

fn ticket_on_linear() -> (Hub, TaskId) {
    let hub = hub();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let id = task_of(&hub, "i-1").id;
    (hub, id)
}

fn said(id: &str, at: i64, parent: Option<&str>) -> PulledComment {
    PulledComment { created: at, parent: parent.map(str::to_owned), ..comment(id, "i-1", Some("u-grace"), id) }
}

fn pull(hub: &Hub, comments: Vec<PulledComment>) {
    let mut pulled = page(Vec::new());
    pulled.comments = comments;
    store(hub, pulled);
}

/// Each comment's text, with that of the one it answers, or its id there while it isn't here.
fn threads(hub: &Hub, id: TaskId) -> Vec<(String, Option<String>)> {
    let rows = hub.read(|read| crate::data::history_rows(read, id)).unwrap();
    let text = |n: u64| {
        rows.iter().find(|row| row.n == n).and_then(|row| match &row.entry.change {
            Change::Comment { text, .. } => Some(text.clone()),
            _ => None,
        })
    };
    rows.iter()
        .filter_map(|row| match &row.entry.change {
            Change::Comment { reply_to, .. } => {
                let to = reply_to.as_ref().map(|to| match to {
                    ReplyTo::Entry(root) => text(*root).unwrap(),
                    ReplyTo::Remote(id) => format!("({id})"),
                });
                Some((text(row.n).unwrap(), to))
            }
            _ => None,
        })
        .collect()
}

fn thread(pairs: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    pairs.iter().map(|(text, to)| ((*text).to_owned(), to.map(str::to_owned))).collect()
}

fn say(hub: &Hub, role: Role, op: Op) -> Result<(), String> {
    let actor = crate::data::actor(&role);
    hub.apply(&actor, &TaskAction::new(role, op)).map(drop).map_err(|err| err.to_string())
}

fn number(hub: &Hub, id: TaskId, text: &str) -> u64 {
    let rows = hub.read(|read| crate::data::history_rows(read, id)).unwrap();
    rows.iter().find(|row| matches!(&row.entry.change, Change::Comment { text: said, .. } if said == text)).unwrap().n
}

fn reply(to: u64, op: Op) -> Op {
    Op::Reply { to, op: Box::new(op) }
}

fn creates(hub: &Hub) -> Vec<(ar_data::Effect, CommentCreate)> {
    let effects = hub.pending_effects("linear").unwrap().into_iter().filter(|effect| effect.kind == "comment.create");
    effects.map(|effect| (effect.clone(), serde_json::from_value(effect.payload).unwrap())).collect()
}

#[test]
fn pulled_replies_go_under_their_comment_in_whatever_order_a_page_has_them() {
    let (hub, id) = ticket_on_linear();
    pull(
        &hub,
        vec![said("r2", 30, Some("c1")), said("c2", 25, None), said("r1", 20, Some("c1")), said("c1", 10, None)],
    );
    let all = thread(&[("c1", None), ("r1", Some("c1")), ("c2", None), ("r2", Some("c1"))]);
    assert_eq!(threads(&hub, id), all);
    // Pulled again, nothing is written.
    let before = hub.read(|read| read.all::<HistoryEntry>()).unwrap();
    pull(&hub, vec![said("r2", 30, Some("c1")), said("c1", 10, None)]);
    assert_eq!(hub.read(|read| read.all::<HistoryEntry>()).unwrap(), before);
}

#[test]
fn a_reply_that_comes_before_its_comment_stands_alone_until_that_comes_with_what_was_said_to_it() {
    let (hub, id) = ticket_on_linear();
    pull(&hub, vec![said("r1", 20, Some("c1"))]);
    assert_eq!(threads(&hub, id), thread(&[("r1", Some("(c1)"))]));
    let r1 = number(&hub, id, "r1");
    say(&hub, Role::Operator, reply(r1, Op::Comment { id, text: "Mine".into() })).unwrap();
    // Linear wants the thread's first comment, whose id there is all that's known of it.
    let parent = |create: &CommentCreate| hub.read(|read| create.parent_there(read)).unwrap();
    let (_, create) = creates(&hub).remove(0);
    assert_eq!(parent(&create), Some(Some("c1".into())));
    pull(&hub, vec![said("c1", 10, None)]);
    let all = thread(&[("r1", Some("c1")), ("Mine", Some("c1")), ("c1", None)]);
    assert_eq!(threads(&hub, id), all);
    assert_eq!(parent(&create), Some(Some("c1".into())));
}

#[test]
fn replies_stored_before_they_were_read_as_such_find_their_place_when_read_again() {
    let (hub, id) = ticket_on_linear();
    pull(&hub, vec![said("c1", 10, None), said("r1", 20, None), said("c2", 30, None)]);
    assert_eq!(threads(&hub, id), thread(&[("c1", None), ("r1", None), ("c2", None)]));
    let mut again = page(Vec::new()).imported();
    again.comments = vec![said("c2", 30, None), said("r1", 20, Some("c1")), said("c1", 10, None)];
    store(&hub, again);
    assert_eq!(threads(&hub, id), thread(&[("c1", None), ("r1", Some("c1")), ("c2", None)]));
}

#[test]
fn a_reply_to_a_comment_on_its_way_is_sent_after_it_and_names_it_by_the_id_it_got() {
    let (hub, id) = ticket_on_linear();
    say(&hub, Role::Operator, Op::Comment { id, text: "First".into() }).unwrap();
    let first = number(&hub, id, "First");
    say(&hub, Role::Operator, reply(first, Op::Comment { id, text: "Second".into() })).unwrap();
    let sends = creates(&hub);
    let bodies: Vec<_> = sends.iter().map(|(_, create)| create.body.as_str()).collect();
    assert_eq!(bodies, ["First", "Second"]);
    let parent = |at: usize| hub.read(|read| sends[at].1.parent_there(read)).unwrap();
    // Not there: the first failed, or its answer hasn't come.
    assert_eq!((parent(0), parent(1)), (Some(None), None));
    let there = sends[0].1.remote_id(&sends[0].0).to_string();
    let remote = RemoteId { id: Some(there.clone()), url: None };
    hub.apply(&connector(), &LinearEditAction::CommentCreated { create: sends[0].1.clone(), remote }).unwrap();
    assert_eq!(parent(1), Some(Some(there.clone())));
    // Pulled back, neither is a second comment, though the answer to the reply was lost.
    let own = sends[1].1.remote_id(&sends[1].0).to_string();
    let back = |remote: &str, text: &str, parent: Option<&str>| PulledComment {
        author: Some("u-ada".into()),
        body: text.into(),
        ..said(remote, 40, parent)
    };
    // One of Grace's under it, from Linear.
    pull(&hub, vec![said("r1", 50, Some(&there)), back(&own, "Second", Some(&there)), back(&there, "First", None)]);
    let all = thread(&[("First", None), ("Second", Some("First")), ("r1", Some("First"))]);
    assert_eq!(threads(&hub, id), all);
}

#[test]
fn a_reply_in_a_private_thread_never_goes_out_and_one_in_a_public_one_goes_as_asked() {
    let (hub, id) = ticket_on_linear();
    let hubie = || Role::Bot { id: "hubie".into() };
    let comment = |text: &str| Op::Comment { id, text: text.into() };
    let posted = |text: &str| Op::CommentForOperator { id, text: text.into() };
    // A bot's comment stays here, and so does all that's said under it.
    say(&hub, hubie(), comment("Ours")).unwrap();
    let ours = number(&hub, id, "Ours");
    say(&hub, Role::Operator, reply(ours, comment("Ours too"))).unwrap();
    let refused = say(&hub, hubie(), reply(ours, posted("Post it"))).unwrap_err();
    assert_eq!(refused, format!("c{ours} is private: it's only in Agent Hub, so leave out for_operator"));
    assert_eq!(creates(&hub).len(), 0);
    // Under a teammate's: the operator's goes, a bot's stays unless it's for them.
    pull(&hub, vec![said("c1", 10, None)]);
    let theirs = number(&hub, id, "c1");
    say(&hub, hubie(), reply(theirs, comment("A bot's"))).unwrap();
    say(&hub, Role::Operator, reply(theirs, Op::Private(Box::new(comment("Kept"))))).unwrap();
    assert_eq!(creates(&hub).len(), 0);
    say(&hub, Role::Operator, reply(theirs, comment("Mine"))).unwrap();
    say(&hub, hubie(), reply(theirs, posted("For him"))).unwrap();
    // One named by a private reply is as private.
    say(&hub, Role::Operator, reply(number(&hub, id, "Kept"), comment("Kept too"))).unwrap();
    let sent: Vec<_> = creates(&hub).into_iter().map(|(_, create)| (create.body, create.parent)).collect();
    let parent = Some(HistoryEntry::key(id, theirs));
    assert_eq!(sent, [("Mine".to_owned(), parent.clone()), ("For him".to_owned(), parent)]);
    let private: Vec<_> = hub
        .read(|read| crate::data::history_rows(read, id))
        .unwrap()
        .into_iter()
        .filter_map(|row| match row.entry.change {
            Change::Comment { text, private: true, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(private, ["Ours", "Ours too", "A bot's", "Kept", "Kept too"]);
}
