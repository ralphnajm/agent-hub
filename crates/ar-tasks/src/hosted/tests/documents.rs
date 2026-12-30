//! Linear's documents: pulled into the library and pushed back through the outbox.
#![allow(clippy::redundant_closure_for_method_calls)]

use ar_data::sync::OverrideNote;
use serde_json::json;

use super::projects::{act, connected, effects, kinds, project_of, pulled_project, with_projects};
use super::*;
use crate::Role;
use crate::documents::{self, Applied, DocAction, DocId, DocState, DocVersion, Document, Folder, Op, Place};
use crate::hosted::linear_documents::{DocCreate, DocFieldEdit, LinearDocumentAction};
use crate::hosted::linear_edits::LinearEditAction;
use crate::projects::{Op as ProjectOp, Project, ProjectEdit};

const KEY: DocId = DocId(1);

fn pulled(id: &str, project: &str, content: &str, updated: i64) -> PulledDocument {
    PulledDocument {
        id: id.into(),
        url: Some(format!("https://linear.app/example/document/{id}")),
        title: "Launch plan".into(),
        content: content.into(),
        project: Some(project.into()),
        creator: Some("u-ada".into()),
        updated_by: Some("u-grace".into()),
        created: 1_000,
        updated,
        archived: false,
    }
}

fn with(documents: Vec<PulledDocument>) -> Pulled {
    Pulled { documents, ..with_projects(Vec::new()) }
}

/// Linear connected, with the project Website and its document `doc-1`, DOC-1 here.
fn bench() -> Hub {
    let hub = connected();
    let projects = with_projects(vec![pulled_project("pr-1", "Website"), pulled_project("pr-2", "App")]);
    store(&hub, Pulled { documents: vec![pulled("doc-1", "pr-1", "* One\n* Two", 2_000)], ..projects });
    hub
}

fn try_write(hub: &Hub, op: Op) -> Result<DocId, Error> {
    let action = DocAction::new(Role::Operator, op);
    hub.apply(&DataActor::Operator, &action)?;
    match action.take() {
        Some(Applied::Document { key, .. }) => Ok(key),
        _ => Ok(KEY),
    }
}

fn write(hub: &Hub, op: Op) -> DocId {
    try_write(hub, op).unwrap()
}

fn text(text: &str) -> Op {
    text_from(text, None)
}

fn text_from(text: &str, base: Option<u32>) -> Op {
    Op::Update { key: KEY, text: text.into(), note: None, base }
}

fn rename(title: &str) -> Op {
    Op::Rename { key: KEY, title: title.into() }
}

fn new_in(hub: &Hub, project: &str) -> DocId {
    let place = Place::Linear(project_of(hub, project).id);
    write(hub, Op::Create { title: "Untitled".into(), place, text: String::new(), ticket: None })
}

fn doc(hub: &Hub, key: DocId) -> Document {
    hub.read(|read| documents::document(read, key)).unwrap().unwrap()
}

fn history(hub: &Hub, key: DocId) -> Vec<DocVersion> {
    hub.read(|read| documents::versions(read, key)).unwrap()
}

fn texts(hub: &Hub) -> Vec<String> {
    history(hub, KEY).into_iter().map(|version| version.text).collect()
}

fn folder_names(hub: &Hub) -> Vec<String> {
    hub.read(documents::folders).unwrap().into_iter().map(|folder| folder.name).collect()
}

fn folder_of(hub: &Hub, key: DocId) -> Folder {
    let folder = doc(hub, key).folder.unwrap();
    hub.read(|read| read.get::<Folder>(&folder.0.to_string())).unwrap().unwrap()
}

fn overridden(hub: &Hub) -> usize {
    hub.read(|read| read.all::<OverrideNote>()).unwrap().len()
}

/// Linear's answer to the first change that waits, as the connector commits it: `answer` says what the document
/// is there then.
struct Answer(ar_data::Effect, LinearDocumentAction);

impl Action for Answer {
    fn name(&self) -> &'static str {
        "test.answer"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        assert!(tx.cancel_unsent("linear", &self.0.id));
        self.1.apply(tx)
    }
}

fn answer(hub: &Hub, document: PulledDocument) {
    answer_as(hub, document, false);
}

fn answer_as(hub: &Hub, document: PulledDocument, found: bool) {
    let effect = hub.pending_effects("linear").unwrap().remove(0);
    let action = if effect.kind == "document.create" {
        let create: DocCreate = serde_json::from_value(effect.payload.clone()).unwrap();
        LinearDocumentAction::Created { create, document, found }
    } else {
        let edit: DocFieldEdit = serde_json::from_value(effect.payload.clone()).unwrap();
        LinearDocumentAction::Sent { id: effect.id.clone(), edit, document: Some(document) }
    };
    hub.apply(&connector(), &Answer(effect, action)).unwrap();
}

/// The fields and values that wait to be sent.
fn waiting(hub: &Hub) -> Vec<(String, Value)> {
    effects(hub, "document.update")
        .into_iter()
        .map(|payload| (payload["field"].as_str().unwrap().to_owned(), payload["value"].clone()))
        .collect()
}

#[test]
fn a_document_comes_into_its_projects_folder_once_with_its_writers() {
    let hub = bench();
    let found = doc(&hub, KEY);
    assert_eq!((found.title.as_str(), found.latest, &found.author), ("Launch plan", 1, &Actor::Operator));
    assert_eq!((found.created, found.updated), (1_000, 2_000));
    let remote = found.remote.clone().unwrap();
    assert_eq!((remote.host, remote.remote_updated), (LINEAR, Some(2_000)));
    let first = &history(&hub, KEY)[0];
    assert_eq!((&first.author, first.written), (&Actor::Person { id: "grace-hopper".into() }, 2_000));
    let folder = folder_of(&hub, KEY);
    assert_eq!((folder.name.as_str(), folder.host), ("Website", Some(LINEAR)));
    assert_eq!(folder.project, Some(project_of(&hub, "pr-1").id));
    // The project without documents has no folder.
    assert_eq!(folder_names(&hub), ["Linear", "Website"]);

    let again = store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Two", 2_000)]));
    let kinds = [Document::KIND, DocVersion::KIND, Folder::KIND, "linear_document_baseline"];
    assert!(again.changes.changes.iter().all(|change| !kinds.contains(&change.kind)), "{:?}", again.changes);
    // One that's archived there, or in no project that's stored, isn't brought in.
    let archived = PulledDocument { archived: true, ..pulled("doc-2", "pr-1", "Old", 2_000) };
    let teams = PulledDocument { project: None, ..pulled("doc-3", "pr-1", "Of a team", 2_000) };
    store(&hub, with(vec![archived, teams, pulled("doc-4", "pr-9", "Unknown", 2_000)]));
    assert_eq!(hub.read(|read| read.all::<Document>()).unwrap().len(), 1);
}

#[test]
fn a_users_own_folder_of_the_same_name_is_left_alone() {
    let hub = connected();
    write(&hub, Op::CreateFolder { name: "Linear".into(), parent: None });
    let projects = with_projects(vec![pulled_project("pr-1", "Website")]);
    store(&hub, Pulled { documents: vec![pulled("doc-1", "pr-1", "One", 2_000)], ..projects });
    assert_eq!(folder_names(&hub), ["Linear", "Linear", "Website"]);
    let top = folder_of(&hub, KEY).parent.unwrap();
    assert_ne!(top.0, 1);
}

#[test]
fn a_change_in_linear_is_one_version_by_whoever_made_it() {
    let hub = bench();
    store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Two\n* Three", 3_000)]));
    let versions = history(&hub, KEY);
    assert_eq!(versions.len(), 2);
    assert_eq!((versions[1].written, &versions[1].author), (3_000, &Actor::Person { id: "grace-hopper".into() }));
    // Somebody Linear doesn't name.
    let nobody = PulledDocument { updated_by: None, ..pulled("doc-1", "pr-1", "Four", 4_000) };
    store(&hub, with(vec![nobody]));
    assert_eq!(history(&hub, KEY)[2].author, Actor::Host { host: LINEAR });
    // A new title is no version, and an older read is stale.
    let renamed = PulledDocument { title: "Launch".into(), ..pulled("doc-1", "pr-1", "Four", 5_000) };
    store(&hub, with(vec![renamed]));
    store(&hub, with(vec![pulled("doc-1", "pr-1", "Stale", 4_500)]));
    assert_eq!((doc(&hub, KEY).title.as_str(), doc(&hub, KEY).latest), ("Launch", 3));
    assert_eq!(kinds(&hub), [""; 0]);
}

#[test]
fn linears_writing_of_our_own_text_is_no_version_also_with_a_second_edit_waiting() {
    let hub = bench();
    write(&hub, text("- One\n- Mine\n"));
    assert_eq!(waiting(&hub), [("content".to_owned(), json!("- One\n- Mine\n"))]);
    // Its answer may still have the text from before.
    answer(&hub, pulled("doc-1", "pr-1", "* One\n* Two", 3_000));
    write(&hub, text("- One\n- Mine\n- More\n"));
    store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Mine", 3_001)]));
    assert_eq!((doc(&hub, KEY).latest, overridden(&hub)), (3, 0));
    assert_eq!(waiting(&hub), [("content".to_owned(), json!("- One\n- Mine\n- More\n"))]);
    // And once that one is there too.
    answer(&hub, pulled("doc-1", "pr-1", "* One\n* Mine\n* More", 3_002));
    store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Mine\n* More", 3_002)]));
    assert_eq!((doc(&hub, KEY).latest, kinds(&hub).len()), (3, 0));
    // Linear going back to the text it had before ours is a change of its own.
    store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Two", 3_003)]));
    store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Mine\n* More", 3_004)]));
    assert_eq!(doc(&hub, KEY).latest, 5);
}

#[test]
fn a_text_that_reached_linear_though_its_answer_was_lost_is_known_as_ours() {
    let hub = bench();
    write(&hub, text("Mine"));
    // Replaced before it's sent again.
    write(&hub, text("Mine too"));
    store(&hub, with(vec![pulled("doc-1", "pr-1", "Mine\n", 3_000)]));
    assert_eq!((doc(&hub, KEY).latest, overridden(&hub), waiting(&hub).len()), (3, 0, 1));
}

#[test]
fn a_conflict_keeps_both_texts_with_linears_as_the_current_one() {
    let hub = bench();
    write(&hub, text("Mine"));
    store(&hub, with(vec![pulled("doc-1", "pr-1", "Theirs", 3_000)]));
    assert_eq!(texts(&hub), ["* One\n* Two", "Mine", "Theirs"]);
    assert_eq!((kinds(&hub).len(), overridden(&hub)), (0, 1));
    // The same for a title, on its own.
    write(&hub, rename("Mine"));
    store(&hub, with(vec![pulled("doc-1", "pr-1", "Theirs", 4_000)]));
    assert_eq!((doc(&hub, KEY).title.as_str(), waiting(&hub).len()), ("Mine", 1));
    let theirs = PulledDocument { title: "Theirs".into(), ..pulled("doc-1", "pr-1", "Theirs", 5_000) };
    store(&hub, with(vec![theirs]));
    assert_eq!((doc(&hub, KEY).title.as_str(), waiting(&hub).len(), overridden(&hub)), ("Theirs", 0, 2));
}

#[test]
fn what_was_typed_while_linear_changed_the_text_isnt_written_over_it() {
    let hub = bench();
    store(&hub, with(vec![pulled("doc-1", "pr-1", "Theirs", 3_000)]));
    write(&hub, text_from("Typed over the first", Some(1)));
    assert_eq!(texts(&hub), ["* One\n* Two", "Theirs", "Typed over the first", "Theirs"]);
    let versions = history(&hub, KEY);
    assert_eq!((&versions[2].author, &versions[3].author), (&Actor::Operator, &versions[1].author));
    assert_eq!((kinds(&hub).len(), overridden(&hub)), (0, 1));
    // Written from what's current, it's sent.
    write(&hub, text_from("Theirs, and mine", Some(4)));
    assert_eq!((doc(&hub, KEY).latest, waiting(&hub).len()), (5, 1));
}

#[test]
fn a_save_replaces_the_one_that_waits_and_one_undone_sends_nothing() {
    let hub = bench();
    for n in 0..5 {
        write(&hub, text(&format!("Draft {n}")));
    }
    assert_eq!(waiting(&hub), [("content".to_owned(), json!("Draft 4"))]);
    write(&hub, text("- One\n- Two"));
    write(&hub, rename("Other"));
    write(&hub, rename("Launch plan"));
    write(&hub, Op::Archive { key: KEY });
    assert_eq!(waiting(&hub), [("archived".to_owned(), json!(true))]);
    write(&hub, Op::Restore { key: KEY });
    assert_eq!(kinds(&hub), [""; 0]);
}

#[test]
fn an_emptied_text_isnt_sent_and_stays_empty_until_linear_changes_it() {
    let hub = bench();
    write(&hub, text("Mine"));
    write(&hub, text("\n"));
    assert_eq!(kinds(&hub), [""; 0]);
    store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Two", 2_500)]));
    assert_eq!(texts(&hub).last().unwrap(), "\n");
    store(&hub, with(vec![pulled("doc-1", "pr-1", "New", 3_000)]));
    assert_eq!(texts(&hub).last().unwrap(), "New");
}

#[test]
fn a_new_document_is_made_with_what_was_written_before_it_went() {
    let hub = bench();
    let key = new_in(&hub, "pr-2");
    assert_eq!(folder_of(&hub, key).name, "App");
    write(&hub, Op::Rename { key, title: "Notes".into() });
    write(&hub, Op::Update { key, text: "First words".into(), note: None, base: Some(1) });
    assert_eq!(kinds(&hub), ["document.create"]);
    let create = effects(&hub, "document.create").remove(0);
    let sent = (&create["title"], &create["content"], &create["project"]);
    assert_eq!(sent, (&json!("Notes"), &json!("First words"), &json!("pr-2")));
    let id = create["id"].as_str().unwrap().to_owned();
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);

    // A pull that finds it first waits for the answer.
    let made = PulledDocument { title: "Notes".into(), ..pulled(&id, "pr-2", "First words", 3_000) };
    store(&hub, with(vec![made.clone()]));
    assert_eq!((doc(&hub, key).latest, doc(&hub, key).remote.unwrap().remote_updated), (2, None));
    answer(&hub, made.clone());
    assert_eq!(doc(&hub, key).remote.unwrap().url, made.url);
    store(&hub, with(vec![made]));
    assert_eq!((doc(&hub, key).latest, kinds(&hub).len()), (2, 0));
    assert_eq!(hub.read(|read| read.all::<Document>()).unwrap().len(), 2);
}

#[test]
fn a_document_made_by_an_earlier_send_gets_what_was_written_since() {
    let hub = bench();
    let key = new_in(&hub, "pr-1");
    write(&hub, Op::Update { key, text: "First words".into(), note: None, base: None });
    let id = doc(&hub, key).remote.unwrap().id.unwrap();
    // Made as it was at first.
    let made = PulledDocument { title: "Untitled".into(), ..pulled(&id, "pr-1", "", 3_000) };
    answer_as(&hub, made, true);
    assert_eq!(waiting(&hub), [("content".to_owned(), json!("First words"))]);
}

#[test]
fn a_creation_given_up_keeps_the_document_here() {
    let hub = bench();
    let key = new_in(&hub, "pr-2");
    write(&hub, Op::Archive { key });
    write(&hub, Op::Restore { key });
    write(&hub, Op::Archive { key });
    assert_eq!(kinds(&hub), ["document.create", "document.update"]);
    let id = hub.pending_effects("linear").unwrap().remove(0).id;
    hub.apply(&DataActor::Operator, &LinearEditAction::KeepLocal { id }).unwrap();
    let kept = doc(&hub, key);
    assert_eq!((kept.remote, kept.folder), (None, None));
    assert_eq!((kinds(&hub).len(), folder_names(&hub)), (0, vec!["Linear".to_owned(), "Website".to_owned()]));
}

#[test]
fn a_project_whose_creation_is_given_up_is_kept_here_too() {
    let hub = connected();
    let (id, _) = projects::linear_project(&hub, "Site");
    let effect = hub.pending_effects("linear").unwrap().remove(0).id;
    hub.apply(&DataActor::Operator, &LinearEditAction::KeepLocal { id: effect }).unwrap();
    assert_eq!(projects::project(&hub, id).remote, None);
}

#[test]
fn a_discarded_change_puts_back_what_linear_has() {
    let hub = bench();
    write(&hub, text("Mine"));
    write(&hub, rename("Mine"));
    write(&hub, Op::Archive { key: KEY });
    for effect in hub.pending_effects("linear").unwrap() {
        hub.apply(&DataActor::Operator, &LinearEditAction::Discard { id: effect.id }).unwrap();
    }
    let back = doc(&hub, KEY);
    assert_eq!((back.title.as_str(), back.state, back.latest), ("Launch plan", DocState::Active, 3));
    assert_eq!(texts(&hub), ["* One\n* Two", "Mine", "* One\n* Two"]);
    assert_eq!(kinds(&hub), [""; 0]);
}

#[test]
fn only_the_sync_changes_the_folders_it_keeps() {
    let hub = bench();
    let (kept, project) = (folder_of(&hub, KEY).id, project_of(&hub, "pr-1").id);
    write(&hub, Op::CreateFolder { name: "Mine".into(), parent: None });
    let mine = hub.read(documents::folders).unwrap().into_iter().find(|f| f.name == "Mine").unwrap().id;
    let place = Place::Folder(None);
    let local = write(&hub, Op::Create { title: "Local".into(), place, text: "x".into(), ticket: None });
    for (op, why) in [
        (Op::Move { key: KEY, folder: None }, "stays in its project's folder"),
        (Op::Move { key: local, folder: Some(kept) }, "only holds what's in Linear"),
        (Op::MoveFolder { id: mine, parent: Some(kept) }, "only holds what's in Linear"),
        (Op::CreateFolder { name: "In".into(), parent: Some(kept) }, "only holds what's in Linear"),
        (Op::RenameFolder { id: kept, name: "Other".into() }, "is kept as it is in Linear"),
        (Op::MoveFolder { id: kept, parent: None }, "is kept as it is in Linear"),
        (Op::DeleteFolder { id: kept }, "is kept as it is in Linear"),
        (
            Op::Create { title: "In".into(), place: Place::Folder(Some(kept)), text: String::new(), ticket: None },
            "name the project to create it in Linear",
        ),
    ] {
        let refused = try_write(&hub, op).unwrap_err().to_string();
        assert!(refused.contains(why), "{refused}");
    }
    // Moving it to where it is changes nothing.
    write(&hub, Op::Move { key: KEY, folder: Some(kept) });
    // A local project has no documents in Linear.
    let new = crate::NewProject { name: "Local".into(), ..crate::NewProject::default() };
    let own = act(&hub, ProjectOp::Create(new)).unwrap();
    let place = Place::Linear(own);
    assert!(try_write(&hub, Op::Create { title: "In".into(), place, text: String::new(), ticket: None }).is_err());
    // The folder is named as the project is, wherever that was changed.
    let edit = ProjectEdit { name: Some("Site".into()), ..ProjectEdit::default() };
    act(&hub, ProjectOp::Update { id: project, edit }).unwrap();
    assert_eq!(folder_of(&hub, KEY).name, "Site");
    store(&hub, with_projects(vec![PulledProject { updated: 9_000, ..pulled_project("pr-1", "Portal") }]));
    assert_eq!(folder_of(&hub, KEY).name, "Portal");
}

#[test]
fn a_document_follows_its_project_and_is_archived_when_it_leaves_them() {
    let hub = bench();
    store(&hub, with(vec![pulled("doc-1", "pr-2", "* One\n* Two", 3_000)]));
    assert_eq!((folder_of(&hub, KEY).name.as_str(), folder_names(&hub).len()), ("App", 2));
    let of_team = PulledDocument { project: None, ..pulled("doc-1", "pr-2", "* One\n* Two", 4_000) };
    store(&hub, with(vec![of_team]));
    assert_eq!(doc(&hub, KEY).state, DocState::Archived);
    store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Two", 5_000)]));
    assert_eq!((doc(&hub, KEY).state, folder_of(&hub, KEY).name.as_str()), (DocState::Active, "Website"));
    // Gone from Linear, and back.
    store(&hub, Pulled { missing_documents: vec!["doc-1".into()], ..with(Vec::new()) });
    assert_eq!(doc(&hub, KEY).state, DocState::Archived);
    store(&hub, with(vec![pulled("doc-1", "pr-1", "* One\n* Two", 5_000)]));
    assert_eq!(doc(&hub, KEY).state, DocState::Active);
    assert_eq!((doc(&hub, KEY).latest, kinds(&hub).len()), (1, 0));
}

#[test]
fn nothing_is_changed_while_linear_is_off() {
    let hub = bench();
    hub.apply(&DataActor::Operator, &ConnectionAction::Disconnect { host: LINEAR }).unwrap();
    let place = Place::Linear(project_of(&hub, "pr-1").id);
    let create = Op::Create { title: "New".into(), place, text: String::new(), ticket: None };
    for op in [text("Mine"), rename("Mine"), Op::Archive { key: KEY }, create] {
        assert!(matches!(try_write(&hub, op), Err(Error::Refused(Refused::NotAllowed(_)))));
    }
    assert_eq!((doc(&hub, KEY).latest, doc(&hub, KEY).state), (1, DocState::Active));
    assert_eq!(hub.read(|read| read.all::<Project>()).unwrap().len(), 2);
}
