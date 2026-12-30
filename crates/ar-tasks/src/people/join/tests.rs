use std::collections::BTreeSet;

use ar_data::Hub;
use ar_data::sync::RemoteField;
use ar_data::ui_state;
use ar_store::automation_pending::Pending;
use ar_store::automations::StoredAutomation;
use serde_json::json;

use super::*;
use crate::data::HistoryEntry;
use crate::documents::{DocVersion, Document};
use crate::history::Change;
use crate::inbox::InboxEntry;
use crate::model::{Party, Task};
use crate::people::{Former, PersonAccount};
use crate::plan::PlanRecord;
use crate::pull_request_git::MergeClaim;
use crate::remote::Host;
use crate::reviews::ReviewDraft;
use crate::{
    Actor as Who, Assignee, GitAuthor, GithubAuthor, Op, Project, ProjectUpdate, PullRequest, Role, TaskAction,
};

pub(in crate::people) type Write = Box<dyn Fn(&mut Tx<'_>)>;

/// Writes what a test needs, which no action of the app would.
pub(in crate::people) struct Put(pub(in crate::people) Vec<Write>);

impl Action for Put {
    fn name(&self) -> &'static str {
        "test.put"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.0.iter().for_each(|write| write(tx));
        Ok(())
    }
}

pub(in crate::people) fn put<T: Entity + 'static>(entity: T) -> Write {
    Box::new(move |tx| tx.put(&entity))
}

/// `body` as an entity, of which nothing is left out: every person in it is in a field there is.
// By value, as it's written in place.
#[allow(clippy::needless_pass_by_value)]
fn typed<T: Entity + 'static>(body: Value) -> Write {
    let entity: T = serde_json::from_value(body.clone()).unwrap_or_else(|err| panic!("{} {body}: {err}", T::KIND));
    let named = |body: &Value| body.to_string().matches(FORMER).count();
    let kept = serde_json::to_value(&entity).unwrap();
    assert_eq!(named(&kept), named(&body), "{}: {kept}", T::KIND);
    put(entity)
}

pub(in crate::people) const FORMER: &str = "ivy-2";
pub(in crate::people) const KEPT: &str = "ivy-larsen";

/// Ivy Larsen of Linear, and `kept`, who is her on GitHub: GitHub says so of a commit of hers.
pub(in crate::people) fn ivy(kept: &str) -> Vec<Write> {
    let account = |id: &str| PersonAccount { login: Some(id.into()), ..PersonAccount::new(id) };
    let mut known = if kept == OPERATOR { Person::operator() } else { Person::new(kept, "Ivy Larsen") };
    known.learn(Host::Linear, PersonAccount { email: Some("ivy@example.test".into()), ..account("l-ivy") });
    let mut former = Person::new(FORMER, "ivy");
    former.learn(Host::Github, account("ivylar"));
    let github = Some(GithubAuthor { login: "ivylar".into(), name: None, number: None });
    vec![put(known), put(former), put(GitAuthor { github, ..GitAuthor::new("ivy@example.test").unwrap() })]
}

/// The kinds that name people, each with every field that can filled with Ivy's former id, and with
/// the kept one beside it in the lists.
pub(in crate::people) fn everything(kept: &str) -> Vec<Write> {
    let ivy = json!({"type": "person", "id": FORMER});
    let both = json!([{"type": "person", "id": kept}, ivy, {"type": "bot", "id": "hubie"}]);
    let thread = json!({"repo": "/r", "id": "th"});
    let entry = |n: u64, change: Value| {
        typed::<HistoryEntry>(json!({"task": "t1", "n": n, "at": 5, "actor": ivy, "change": change}))
    };
    let file = json!({"id": "f", "name": "a.png", "size": 1, "media_type": "image/png", "added_by": ivy, "added": 1});
    let comment = json!({"by": ivy, "at": 5, "text": "Look"});
    let event = |what: Value| {
        let mut event = json!({"at": 5, "by": ivy});
        event.as_object_mut().unwrap().extend(what.as_object().unwrap().clone());
        event
    };
    let filters = json!({"by": format!("person:{FORMER}"), "author": format!("person:{FORMER}")});
    let mut waiting = json!({"event": "pull_request.waiting", "item": "pull_request:q1", "at": 5, "text": "It waits."});
    for field in ["by", "author", "assignee", "waiting_on"] {
        waiting[field] = json!(format!("person:{FORMER}"));
    }
    waiting["reviewers"] = json!([event_name(kept), format!("person:{FORMER}")]);
    vec![
        typed::<Task>(json!({
            "id": "t1", "title": "Bees", "created_by": ivy, "assignee": ivy, "delegate": ivy, "watchers": both,
            "asked": both, "answered": [ivy], "files": [file], "created": 1, "updated": 1,
        })),
        entry(1, json!({"type": "created"})),
        entry(2, json!({"type": "set", "field": "assignee", "from": ivy, "to": ivy})),
        entry(3, json!({"type": "watching", "watch": true, "party": ivy})),
        entry(
            4,
            json!({"type": "status", "from": "to_do", "to": "blocked", "cause": {"type": "waiting_on", "parties": both}}),
        ),
        entry(
            5,
            json!({"type": "status", "from": "blocked", "to": "to_do", "cause": {"type": "responded", "party": ivy}}),
        ),
        typed::<Project>(json!({"id": "p1", "name": "Hive", "lead": ivy, "created": 1, "updated": 1})),
        typed::<ProjectUpdate>(
            json!({"id": "pu1", "project": "p1", "author": ivy, "body": "Fine", "health": "on_track", "created": 1}),
        ),
        typed::<Document>(json!({
            "id": "DOC-1", "title": "Notes", "folder": null, "state": "active", "author": ivy, "created": 1,
            "updated": 1, "latest": 1,
        })),
        typed::<DocVersion>(json!({"document": "DOC-1", "n": 1, "text": "Notes", "author": ivy, "written": 1})),
        typed::<PlanRecord>(json!({
            "task": "t1", "document": "DOC-1",
            "versions": [{"n": 1, "state": "approved", "decided": {"by": ivy, "at": 1, "approved": true}}],
        })),
        typed::<PullRequest>(json!({
            "id": "q1", "title": "Bees", "on": {"type": "ticket", "ticket": "t1"}, "created_by": ivy,
            "created": 1, "updated": 1,
            "reviewers": [
                {"party": {"type": "person", "id": kept}, "note": "Please"},
                {"party": {"type": "bot", "id": "hubie"}, "added_by": ivy},
                {"party": ivy, "answer": {"type": "approved"}, "added_by": ivy},
            ],
            "request": {
                "threads": [{"id": 1, "path": "a.rs", "comments": [comment, comment]}],
                "timeline": [
                    event(json!({"event": "requested", "version": null})),
                    event(json!({"event": "reviewer_added", "party": ivy})),
                ],
            },
        })),
        typed::<ReviewDraft>(json!({"review": "q1", "draft": {"verdict": "approved", "to": [ivy]}})),
        typed::<MergeClaim>(json!({
            "id": "c1", "of": {"type": "work", "task": "t1"}, "commit": "abc", "by": ivy, "thread": thread,
            "folder": "/r", "at": 1,
        })),
        typed::<InboxEntry>(json!({
            "subject": "ticket:t1", "what": {"type": "commented"}, "by": ivy, "excerpt": "Look", "at": 5,
            "unread": true, "n": 1,
        })),
        typed::<OverrideNote>(json!({
            "effect_id": "1.1", "connector": "linear", "at": 1, "local": true, "remote": false,
            "target": {"entity_kind": "task", "entity_id": "t1", "field": format!("watcher:{FORMER}")},
        })),
        typed::<StoredAutomation>(json!({
            "bot": "hubie", "id": "a1", "name": "Hear", "created": 1, "action": {"type": "message", "text": "Look"},
            "trigger": {"type": "on", "event": "ticket.status", "filters": filters},
        })),
        typed::<Pending>(json!({"bot": "hubie", "automation": "a1", "events": [waiting]})),
        put(ui(FORMER, &filter_name(kept))),
        Box::new(waiting_effects),
    ]
}

/// How events and the filters of automations name `id`.
fn event_name(id: &str) -> String {
    if id == OPERATOR { OPERATOR.into() } else { format!("person:{id}") }
}

/// How the filters of views name `id`.
fn filter_name(id: &str) -> String {
    if id == OPERATOR { "me".into() } else { format!("person:{id}") }
}

/// The sections of the interface's state that name people.
#[derive(Serialize, Deserialize)]
struct Section {
    key: String,
    value: Value,
}

impl Entity for Section {
    const KIND: &'static str = ui_state::KIND;
    fn id(&self) -> String {
        self.key.clone()
    }
}

fn ui(id: &str, other: &str) -> Section {
    let clause = json!({"clauses": [{"field": "assignee", "values": [other, format!("person:{id}"), "none"]}]});
    let form = json!({"assignee": {"type": "person", "id": id}});
    let at = json!({"item": 0, "offset": 4.0});
    let columns = [format!("board-column-assignee-person-{id}"), format!("board-column-assignee-person-{id}:p1")];
    let value =
        json!({"tasks.board": clause, "form": form, "scroll": {(columns[0].clone()): at, (columns[1].clone()): at}});
    Section { key: "filters".into(), value }
}

/// What waits to be sent: a watcher, an assignee with what it was, and a reviewer.
fn waiting_effects(tx: &mut Tx<'_>) {
    let ivy = json!({"type": "person", "id": FORMER});
    let field = |name: &str| RemoteField::new::<Task>("t1", name);
    let watch = json!({"task": "t1", "issue": "i", "person": FORMER, "account": "l", "value": false, "was": true});
    tx.sync_field_effect("linear", "issue.unsubscribe", watch, field(&format!("watcher:{FORMER}")), json!(false));
    let edit = json!({"task": "t1", "issue": "i", "field": "assignee", "value": "l", "was": null, "previous": ivy,
        "local": ivy, "unknown_priority": false});
    tx.sync_field_effect("linear", "issue.update", edit, field("assignee"), json!("l"));
    let state = json!({"status": "blocked", "asked": [ivy], "answered": [ivy], "unblocks_to": null});
    let edit = json!({"task": "t1", "issue": "i", "field": "state", "value": "s", "was": "b", "previous": state,
        "local": "to_do", "unknown_priority": false});
    tx.sync_field_effect("linear", "issue.update", edit, field("status"), json!("s"));
    let target = json!({"review": "q1", "pr": "PR", "scope": "a/b", "number": 1});
    tx.effect("github", "pr.request_reviewer", json!({"target": target, "party": ivy, "login": "ivylar"}));
}

const KINDS: &[&str] = &[
    Task::KIND,
    HistoryEntry::KIND,
    Project::KIND,
    ProjectUpdate::KIND,
    Document::KIND,
    DocVersion::KIND,
    PlanRecord::KIND,
    PullRequest::KIND,
    ReviewDraft::KIND,
    MergeClaim::KIND,
    InboxEntry::KIND,
    OverrideNote::KIND,
    StoredAutomation::KIND,
    Pending::KIND,
    ui_state::KIND,
];

/// Every entity and unsent effect, by kind and id.
pub(in crate::people) fn stored(hub: &Hub) -> BTreeMap<(String, String), Value> {
    hub.read(|read| {
        let mut all = BTreeMap::new();
        for kind in KINDS {
            for row in EntityRow::matching(read, kind, "1", &[])? {
                all.insert(((*kind).to_owned(), row.id), row.body);
            }
        }
        for row in ["linear", "github"].map(|connector| read.unsent(connector)).into_iter().flat_map(Result::unwrap) {
            all.insert(("outbox".into(), row.effect.id.clone()), row.effect.payload);
        }
        Ok(all)
    })
    .unwrap()
}

fn join_people(hub: &Hub) -> ar_data::Applied {
    hub.apply(&Actor::App, &JoinPeople).unwrap()
}

/// Joins Ivy into `kept` among everything that can name her.
fn joined_into(kept: &str) -> (Hub, BTreeMap<(String, String), Value>) {
    let hub = Hub::in_memory().unwrap();
    crate::participants::store_bot(&hub, "hubie", "Hubie");
    hub.apply(&Actor::App, &Put(ivy(kept).into_iter().chain(everything(kept)).collect())).unwrap();
    crate::events::observe(&hub);
    let before = stored(&hub);
    let named: BTreeSet<&str> = before
        .iter()
        .filter(|(_, body)| body.to_string().contains(FORMER))
        .map(|((kind, _), _)| kind.as_str())
        .collect();
    assert_eq!(named, KINDS.iter().copied().chain(["outbox"]).collect(), "each names her before");
    let applied = join_people(&hub);
    assert_eq!(applied.effects, [], "nothing is sent");
    (hub, before)
}

/// `value` with Ivy's former id as `kept`: what a join leaves of it, but for the lists both were in.
fn renamed(value: &Value, kept: &str) -> Value {
    serde_json::from_str(&value.to_string().replace(&format!("\"{FORMER}\""), &format!("\"{kept}\""))).unwrap()
}

#[test]
fn everything_that_names_someone_joined_names_who_they_are() {
    for kept in [KEPT, OPERATOR] {
        let (hub, before) = joined_into(kept);
        let after = stored(&hub);
        assert_eq!(after.keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>());
        for (key, body) in &after {
            assert!(!body.to_string().contains(FORMER), "{key:?}: {body}");
        }
        let person = |id: &str| hub.read(|read| read.get::<Person>(id)).unwrap();
        assert_eq!(person(FORMER), None);
        let known = person(kept).unwrap();
        assert_eq!((known.aliases, known.accounts.len()), (vec![FORMER.to_owned()], 2));

        let get = |kind: &str, id: &str| after[&(kind.to_owned(), id.to_owned())].clone();
        let hubie = Party::Bot { id: "hubie".into() };
        let ivy = Party::Person { id: kept.into() };
        let actor = if kept == OPERATOR { Who::Operator } else { Who::Person { id: kept.into() } };
        let task: Task = serde_json::from_value(get("task", "t1")).unwrap();
        // The operator is written as an actor where one did something, and as a person elsewhere.
        assert_eq!(get("task", "t1")["created_by"], serde_json::to_value(&actor).unwrap());
        assert_eq!((&task.created_by, &task.files[0].added_by), (&actor, &actor));
        assert_eq!((&task.assignee, &task.delegate), (&Assignee::from(ivy.clone()), &Some(ivy.clone())));
        // One of each, where both were.
        let list = vec![ivy.clone(), hubie.clone()];
        assert_eq!((&task.watchers, &task.asked, &task.answered), (&list, &list, &vec![ivy.clone()]));

        let review: PullRequest = serde_json::from_value(get("review", "q1")).unwrap();
        let reviewers: Vec<_> =
            review.reviewers.iter().map(|reviewer| (&reviewer.party, reviewer.answer.is_some())).collect();
        assert_eq!(reviewers, [(&ivy, true), (&hubie, false)], "with the answer one of them gave");
        assert_eq!(review.reviewers[0].note.as_deref(), Some("Please"));
        assert_eq!((review.reviewers[1].added_by.as_ref(), &review.created_by), (Some(&actor), &actor));
        assert!(review.request.timeline.iter().all(|event| event.by == actor));
        assert!(review.request.threads[0].comments.iter().all(|comment| comment.by == actor));

        let filters = &get("automation", "hubie/a1")["trigger"]["filters"];
        assert_eq!((&filters["by"], &filters["author"]), (&json!(event_name(kept)), &json!(event_name(kept))));
        let events = &get("automation_pending", "hubie/a1")["events"];
        assert_eq!(events.as_array().unwrap().len(), 1, "and it's no news: {events}");
        assert_eq!(
            (&events[0]["waiting_on"], &events[0]["reviewers"]),
            (&json!(event_name(kept)), &json!([event_name(kept)]))
        );
        let mut views = ui(kept, &filter_name(kept)).value;
        views["tasks.board"]["clauses"][0]["values"] = json!([filter_name(kept), "none"]);
        assert_eq!(get("ui_state", "filters")["value"], views);

        // What waits to be sent says the same to the host, under the fields it is about now.
        let sent =
            |id: &str, name: &str| (get("outbox", id), renamed(&before[&("outbox".to_owned(), id.to_owned())], name));
        for (effect, connector) in
            hub.read(|read| Ok([(read.unsent("linear")?, "linear"), (read.unsent("github")?, "github")])).unwrap()
        {
            assert_eq!(effect.len(), if connector == "linear" { 3 } else { 1 });
            for row in effect {
                let (now, was) = sent(&row.effect.id, kept);
                assert_eq!(now, was);
            }
        }
        let watching = RemoteField::new::<Task>("t1", format!("watcher:{kept}"));
        let edits = std::cell::Cell::new(0);
        hub.apply(&Actor::App, &Look(&|tx| edits.set(tx.unsent_field_edits("linear", &watching).unwrap().len())))
            .unwrap();
        assert_eq!(edits.get(), 1);

        // Once: nothing is left to join.
        assert_eq!(join_people(&hub).changes.changes, []);
        assert_eq!(stored(&hub), after);
    }
}

struct Look<'a>(&'a dyn Fn(&Tx<'_>));

impl Action for Look<'_> {
    fn name(&self) -> &'static str {
        "test.look"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        (self.0)(tx);
        Ok(())
    }
}

#[test]
fn a_join_keeps_who_they_were_and_where_they_were_named() {
    let (hub, before) = joined_into(KEPT);
    let join = hub.read(|read| read.get::<PersonJoin>(FORMER)).unwrap().unwrap();
    assert_eq!((join.kept.as_str(), join.rule, join.by.as_str()), (KEPT, Rule::Commit, "ivy@example.test"));
    assert_eq!((join.former.name.as_str(), join.former.has_account(Host::Github, "ivylar")), ("ivylar", true));
    let changed: BTreeSet<_> = join.changed.iter().map(|changed| (changed.kind.clone(), changed.id.clone())).collect();
    let named =
        before.iter().filter(|(_, body)| body.to_string().contains(FORMER)).map(|(key, _)| key.clone()).collect();
    assert_eq!(changed, named);
    for Changed { kind, id, fields } in &join.changed {
        let was = &before[&(kind.clone(), id.clone())];
        for field in fields {
            // Each place named her, or was an entry of a list that she and the kept one were in.
            let there = was.pointer(&field.at).unwrap_or_else(|| panic!("{kind} {id} {}", field.at));
            assert!(
                field.was.as_ref().is_some_and(|was| was == there) || there.to_string().contains(FORMER),
                "{there}"
            );
        }
    }
    let of = |kind: &str| join.changed.iter().find(|changed| changed.kind == kind).unwrap();
    let places: Vec<_> = of("task").fields.iter().map(|field| (field.at.as_str(), field.was.is_some())).collect();
    assert_eq!(
        places.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            ("/created_by", false),
            ("/assignee", false),
            ("/delegate", false),
            ("/answered/0", false),
            ("/files/0/added_by", false),
            ("/watchers/0", true),
            ("/watchers/1", true),
            ("/asked/0", true),
            ("/asked/1", true),
        ])
    );
}

#[test]
fn a_former_id_still_finds_who_they_are() {
    let (hub, _) = joined_into(KEPT);
    let act = |op: Op| hub.apply(&Actor::Operator, &TaskAction::new(Role::Operator, op)).unwrap();
    let task = || hub.read(|read| read.get::<Task>("t1")).unwrap().unwrap();
    let id = task().id;
    let (former, kept) = (Party::Person { id: FORMER.into() }, Party::Person { id: KEPT.into() });
    act(Op::SetWatcher { id, party: former.clone(), watch: false });
    assert!(!task().watchers.contains(&kept));
    act(Op::Assign { id, assignee: Some(Assignee::Unassigned), agent: crate::AgentChange::Keep });
    act(Op::Assign { id, assignee: Some(former.clone().into()), agent: crate::AgentChange::Keep });
    assert_eq!(task().assignee, kept.clone().into());
    // A comment written before the join mentions who she is.
    act(Op::Comment { id, text: format!("{} look", crate::mentions::link(&former, "Ivy")) });
    let history = hub.read(|read| crate::data::history(read, id)).unwrap();
    let Some(Change::Comment { text, .. }) = history.last().map(|entry| &entry.change) else { panic!("{history:?}") };
    assert_eq!(*text, format!("{} look", crate::mentions::link(&kept, "Ivy")));
    assert!(task().asked.contains(&kept) && !task().asked.contains(&former));
    let known = hub.read(Former::read).unwrap();
    assert_eq!((known.current(FORMER), known.current("hubie")), (KEPT, "hubie"));
}

#[test]
fn a_profile_without_an_address_tells_nothing_and_stops_nothing() {
    let hub = Hub::in_memory().unwrap();
    let profile = |id: &str, body: Value| -> Write {
        let row = EntityRow { id: id.into(), body };
        Box::new(move |tx| row.put(tx, GitIdentity::KIND))
    };
    let profiles = [profile("/a", json!({"repo": "/a"})), profile("/b", json!({"profile": {"email": null}}))];
    hub.apply(&Actor::App, &Put(ivy(KEPT).into_iter().chain(profiles).collect())).unwrap();
    join_people(&hub);
    assert_eq!(hub.read(crate::people::all).unwrap().len(), 2, "she and the operator");
}
