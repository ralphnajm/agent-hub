use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use ar_data::sync::Engine;
use ar_data::{Actor, Hub};
use ar_tasks::connection::ConnectionAction;
use ar_tasks::data::HistoryEntry;
use ar_tasks::documents::{self, DocAction, DocId, DocState, Op as DocOp, Place};
use ar_tasks::history::Change;
use ar_tasks::hosted::files::HostedFiles;
use ar_tasks::hosted::linear_edits::LinearEditAction;
use ar_tasks::hosted::{document_by_remote, open_project_ids, open_remote_ids, project_by_remote};
use ar_tasks::{Assignee, Edit, FileStore, Op, Role, Status, TaskAction};

use super::*;

fn answer(file: &str, status: u16) -> Response {
    let path = format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"));
    Response::new(status, std::fs::read_to_string(path).unwrap())
}

fn data(file: &str) -> Value {
    answer(file, 200).json().unwrap()["data"].clone()
}

#[test]
fn the_viewer_and_the_teams_come_from_the_answer() {
    let workspace = parse(&answer("viewer_and_teams.json", 200), "lin_api_x").unwrap();
    assert_eq!(workspace.viewer.login.as_deref(), Some("ada"));
    assert_eq!(workspace.viewer.id, "7a1c0f3e-5d2b-4e8a-9c61-0b2f4d8e1a35");
    let keys: Vec<_> = workspace.teams.iter().map(|team| team.key.as_str()).collect();
    assert_eq!(keys, ["WW", "OPS"]);
}

#[test]
fn a_refused_key_is_rejected_and_other_failures_are_not() {
    for status in [400, 401] {
        let refused = parse(&answer("not_authenticated.json", status), "lin_api_x");
        assert!(matches!(&refused, Err(Failure::Rejected(message)) if message.contains("not authenticated")));
    }
    let down = parse(&Response::new(503, "upstream down"), "lin_api_x");
    assert!(matches!(down, Err(Failure::Failed(_))));
    // A malformed query is a 400 too, but it isn't the key's fault.
    let bad =
        Response::new(400, r#"{"errors":[{"message":"Syntax Error","extensions":{"code":"GRAPHQL_PARSE_FAILED"}}]}"#);
    assert!(matches!(parse(&bad, "lin_api_x"), Err(Failure::Failed(_))));
}

#[test]
fn the_rate_limit_is_a_failure_to_try_again_not_a_refused_key() {
    let limited = parse(&answer("ratelimited.json", 400), "lin_api_x");
    assert!(matches!(&limited, Err(Failure::Failed(message)) if message.contains("rate limit")), "{limited:?}");
}

#[test]
fn what_linear_echoes_of_the_key_never_reaches_the_message() {
    let response = Response::new(401, r#"{"errors":[{"message":"bad key lin_api_SECRET"}]}"#);
    let Err(Failure::Rejected(message)) = parse(&response, "lin_api_SECRET") else { panic!("not rejected") };
    assert!(!message.contains("SECRET"), "{message}");
}

#[test]
fn it_has_no_status_to_report_without_a_key() {
    let without = LinearConnector::new(Arc::new(|| None));
    assert_eq!(without.status(), ConnectorStatus::NeedsSignIn);
    let with = LinearConnector::new(Arc::new(|| Some("k".into())));
    assert!(matches!(with.status(), ConnectorStatus::Synced { .. }));
    assert_eq!(with.name(), "linear");
}

#[test]
fn the_reference_data_gives_each_teams_states_in_linears_order() {
    let found = wire::reference(&data("reference.json"));
    assert_eq!(found.viewer.as_ref().and_then(|viewer| viewer.login.as_deref()), Some("ada"));
    let states = wire::states(&data("states.json"));
    assert_eq!(states.next, None);
    let teams = wire::teams(states.found);
    let ww = teams.iter().find(|team| team.id == WW).unwrap();
    let names: Vec<_> = ww.states.iter().map(|state| state.name.as_str()).collect();
    assert_eq!(names, ["Backlog", "Todo", "In Progress", "In Review", "QA", "Done", "Canceled"]);
    assert_eq!(found.users.len(), 4);
    assert_eq!(found.users[1].avatar.as_deref(), Some("https://example.test/grace.png"));
    assert_eq!(found.next_users, None);
}

#[test]
fn a_user_is_active_unless_linear_says_deactivated() {
    let found = wire::reference(&data("reference.json"));
    let active: Vec<_> = found.users.iter().map(|user| (user.login.as_deref().unwrap(), user.active)).collect();
    assert_eq!(active, [("ada", true), ("grace", true), ("linus", false), ("codey", true)]);
    // The viewer has no such field: they're the one using the key.
    assert!(found.viewer.unwrap().active);
    assert!(wire::person(&serde_json::json!({"id": "u", "name": "Old"})).unwrap().active);
}

#[test]
fn a_user_says_whether_its_an_app_and_which_github_account_is_linked() {
    let found = wire::reference(&data("reference.json"));
    let read: Vec<_> = found.users.iter().map(|user| (user.app, user.github)).collect();
    assert_eq!(read, [(false, Some(583_231)), (false, Some(5_550_199)), (false, None), (true, None)]);
    assert_eq!(found.viewer.unwrap().github, Some(583_231));
}

#[test]
fn an_issue_is_read_with_its_comments_and_what_it_refers_to() {
    let page = wire::issues(&data("issues_page1.json"));
    assert_eq!(page.next.as_deref(), Some("cursor-1"));
    let (one, two) = (&page.tickets[0], &page.tickets[1]);
    assert_eq!(
        (one.key.as_str(), one.priority, one.previous_keys.as_slice()),
        ("WW-1", 2, ["OPS-7".to_owned()].as_slice())
    );
    assert_eq!(one.state.as_ref().map(|state| state.name.as_str()), Some("In Progress"));
    assert_eq!(one.updated - one.created, 9 * 24 * 60 * 60 + 60 * 60);
    let said = wire::comments(&data("issue_comments.json"));
    assert_eq!(said.comments.len(), 2);
    assert_eq!(said.comments[0].issue, "iss-1");
    // Only a `blocks` relation blocks; a related issue doesn't.
    assert_eq!((two.parent.as_deref(), two.blocked_by.as_slice()), (Some("iss-1"), ["iss-3".to_owned()].as_slice()));
    assert_eq!(two.description, "");
    let last = wire::issues(&data("issues_page2.json"));
    assert_eq!(last.next, None);
    assert!(last.tickets[1].archived && !last.tickets[0].archived);
    let changed = wire::comments(&data("comments.json"));
    assert_eq!((changed.comments[0].issue.as_str(), changed.newest.is_some()), ("iss-3", true));
}

#[test]
fn queries_name_their_operations_and_the_key_stays_out_of_them() {
    let request = queries::import_page(&["t1".into()], "2026-09-15T00:00:00Z", Some("c1"), "lin_api_SECRET");
    let shown = format!("{request:?}");
    assert!(!shown.contains("SECRET"), "{shown}");
    assert_eq!(wire::iso(1_797_000_000), "2026-12-11T14:40:00Z");
}

/// A `curl` that answers as `scripts/fake-curl.sh` does, with Linear in `stage` (what the
/// recorded answers say), and keeps what it was asked in `state`.
fn linear(dir: &Path, stage: &str) -> Http {
    let folder = dir.join("state");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("linear-stage"), stage).unwrap();
    let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/fake-curl.sh");
    let program = dir.join("curl");
    std::fs::write(
        &program,
        format!("#!/bin/sh\nexport XDG_STATE_HOME='{}'\nexec '{}' \"$@\"\n", folder.display(), fake.display()),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    Http::with_curl(program)
}

fn asked(dir: &Path) -> Vec<String> {
    let ops = std::fs::read_to_string(dir.join("state/fake-curl.ops")).unwrap_or_default();
    ops.lines().map(str::to_owned).collect()
}

const KEY: &str = "lin_api_good";
const WW: &str = "3f0d8c2a-1b64-4c1e-8a57-9e2d6b4f7c10";
const NOW: i64 = 1_797_000_000;

/// A hub with Linear connected and team WW chosen, as the Settings do.
fn connected() -> Hub {
    let hub = Hub::in_memory().unwrap();
    hub.apply(&Actor::App, &ConnectionAction::TokenSaved { host: Host::Linear }).unwrap();
    hub.apply(&Actor::Operator, &ConnectionAction::SetTeam { host: Host::Linear, team: WW.into(), on: true }).unwrap();
    hub
}

/// One pull as the connector makes it, with the app's side read from `hub`: what it returns is
/// applied as the connector, and the cursor comes back.
fn pull(hub: &Hub, http: &Http, cursor: Cursor, now: i64, fresh: Vec<String>) -> Result<Cursor, Failure> {
    pull_paced(&Pacer::new(Duration::ZERO), hub, http, cursor, now, fresh)
}

/// What the requests asked, the question without the key: one entry for each.
fn bodies(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("state/fake-curl.bodies")).unwrap_or_default();
    text.split("\n--\n").filter(|body| !body.trim().is_empty()).map(str::to_owned).collect()
}

/// [`pull`] through `pacer`, which is kept from one pull to the next as the connector's is.
fn pull_paced(
    pacer: &Pacer,
    hub: &Hub,
    http: &Http,
    cursor: Cursor,
    now: i64,
    fresh: Vec<String>,
) -> Result<Cursor, Failure> {
    let linked = hub.read(|read| connection(read, Host::Linear)).unwrap().unwrap();
    let stored = |id: &str| hub.read(|read| task_by_remote(read, Host::Linear, id)).unwrap().is_some();
    let open = || hub.read(|read| open_remote_ids(read, Host::Linear)).unwrap().into_iter().map(|(_, id)| id).collect();
    let stored_project = |id: &str| hub.read(|read| project_by_remote(read, Host::Linear, id)).unwrap().is_some();
    let open_projects = || hub.read(|read| open_project_ids(read, Host::Linear)).unwrap();
    let open_milestones =
        |projects: &[String]| hub.read(|read| open_milestone_ids(read, Host::Linear, projects)).unwrap();
    let open_documents = || hub.read(|read| open_document_ids(read, Host::Linear)).unwrap();
    let mut env = Env {
        now,
        connection: &linked,
        cursor,
        stored: &stored,
        fresh,
        open: &open,
        stored_project: &stored_project,
        open_projects: &open_projects,
        open_milestones: &open_milestones,
        open_documents: &open_documents,
    };
    let actions = run(&Net { http, pacer, key: KEY, avatars: None }, &mut env)?;
    let connector = Actor::Connector { name: "linear".into() };
    for action in actions {
        hub.apply(&connector, &*action).unwrap();
    }
    Ok(env.cursor)
}

fn task(hub: &Hub, remote: &str) -> Option<Task> {
    hub.read(|read| task_by_remote(read, Host::Linear, remote)).unwrap()
}

#[test]
fn the_import_goes_page_by_page_then_follows_changes_and_archives_what_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();

    // The first pull checks the key, reads the reference data (users, then states) and one page of issues.
    let http = linear(dir.path(), "");
    let cursor = pull(&hub, &http, Cursor::default(), NOW, Vec::new()).unwrap();
    assert_eq!(
        asked(dir.path()),
        ["Workspace", "Reference", "States", "Labels", "ProjectStatuses", "Issues", "ProjectsById", "IssuesById"]
    );
    assert_eq!(cursor.import.as_ref().and_then(|import| import.after.as_deref()), Some("cursor-1"));
    assert!(cursor.teams.is_empty(), "the import isn't done");
    let one = task(&hub, "iss-1").unwrap();
    assert_eq!((one.key().as_str(), one.status), ("WW-1", Status::InDevelopment));
    assert_eq!(one.labels.iter().map(|label| label.0.as_str()).collect::<Vec<_>>(), ["label-bug", "label-design"]);
    let labels = hub.read(ar_tasks::labels::all).unwrap();
    // The group isn't a label to put on a ticket; the archived one isn't offered.
    assert_eq!((labels.len(), labels.iter().filter(|label| label.archived).count()), (5, 1));
    let linked = hub.read(|read| connection(read, Host::Linear)).unwrap().unwrap();
    assert_eq!(linked.viewer.as_ref().and_then(|viewer| viewer.login.as_deref()), Some("ada"));
    assert_eq!(linked.states[WW].states.len(), 7);
    // The assignee is the viewer, so the operator; its creator a teammate made a person.
    assert_eq!(one.assignee, Assignee::operator());
    assert_eq!(one.created_by, ar_tasks::Actor::Person { id: "grace-hopper".into() });
    // The blocker it refers to was fetched before it, though it isn't on this page.
    let two = task(&hub, "iss-2").unwrap();
    assert_eq!((two.parent, two.blocked_by.clone()), (Some(one.id), vec![task(&hub, "iss-3").unwrap().id]));

    // The comments of that page are read next, apart from its issues; mid-import the key isn't
    // asked about again.
    let cursor = pull(&hub, &http, cursor, NOW + 1, Vec::new()).unwrap();
    assert_eq!(&asked(dir.path())[8..], ["IssueComments"]);
    assert!(cursor.import.as_ref().is_some_and(|import| import.comments.is_none()));
    // Then the next page of issues, and its comments finish the import.
    let cursor = pull(&hub, &http, cursor, NOW + 2, Vec::new()).unwrap();
    assert_eq!(&asked(dir.path())[9..], ["Issues"]);
    assert!(cursor.import.as_ref().is_some_and(|import| import.issues_done && import.comments.is_some()));
    let cursor = pull(&hub, &http, cursor, NOW + 3, Vec::new()).unwrap();
    assert_eq!(&asked(dir.path())[10..], ["IssueComments"]);
    assert!(cursor.import.is_none() && cursor.teams.contains(WW) && cursor.issues_after.is_some());
    // WW-1's project came by id with it, so the ticket is in a project already.
    let project = hub.read(|read| project_by_remote(read, Host::Linear, "proj-1")).unwrap().unwrap();
    assert_eq!(task(&hub, "iss-1").unwrap().project, Some(project.id));
    let four = task(&hub, "iss-4").unwrap();
    assert!(four.deleted && four.status == Status::Done, "archived and done there");
    let people = hub.read(ar_tasks::people::all).unwrap();
    let names: Vec<_> = people.iter().map(|person| person.name.as_str()).collect();
    assert_eq!(names, ["You", "Codey", "Grace Hopper", "Linus Torvalds"], "the viewer is the operator, not a person");
    let history = hub.read(|read| ar_tasks::data::history(read, one.id)).unwrap();
    assert_eq!(history.iter().filter(|entry| matches!(entry.change, Change::Comment { .. })).count(), 2);

    // The projects come next, a page of them and a page of their updates at a time.
    let mut cursor = cursor;
    let before = asked(dir.path()).len();
    for step in 4..8 {
        cursor = pull(&hub, &http, cursor, NOW + step, Vec::new()).unwrap();
    }
    assert_eq!(&asked(dir.path())[before..], ["Projects", "ProjectUpdates", "Projects", "ProjectUpdates"]);
    assert!(cursor.milestones_after.is_none(), "the milestones come after the projects");
    // Then every milestone of their projects, which the tickets in them were waiting for.
    cursor = pull(&hub, &http, cursor, NOW + 8, Vec::new()).unwrap();
    assert_eq!(asked(dir.path()).last().map(String::as_str), Some("ProjectMilestones"));
    assert!(cursor.milestones_import.is_none() && cursor.milestones_after.is_some());
    // And their documents, in a folder for each project.
    cursor = pull(&hub, &http, cursor, NOW + 9, Vec::new()).unwrap();
    assert_eq!(asked(dir.path()).last().map(String::as_str), Some("Documents"));
    assert!(cursor.documents_import.is_none() && cursor.documents_after.is_some());
    let plan = || hub.read(|read| document_by_remote(read, Host::Linear, "doc-1")).unwrap().unwrap();
    assert_eq!((plan().title.as_str(), plan().latest), ("Launch plan", 1));
    let folders = hub.read(documents::folders).unwrap();
    let names: Vec<_> = folders.iter().map(|folder| folder.name.as_str()).collect();
    assert_eq!(names, ["Linear", "Website relaunch", "Mobile app"]);
    let editor = hub
        .read(|read| ar_tasks::milestones::by_remote(read, Host::Linear, "ms-1"))
        .unwrap()
        .expect("the milestone is stored");
    assert_eq!(
        (editor.name.as_str(), editor.target.map(|date| date.to_string())),
        ("Document editor", Some("2027-01-31".into()))
    );
    let one = task(&hub, "iss-1").unwrap();
    assert_eq!((one.estimate, one.milestone), (Some(2), Some(editor.id)), "WW-1: S in Document editor");
    assert_eq!(task(&hub, "iss-3").unwrap().milestone, None);
    assert!(cursor.projects_import.is_none() && cursor.projects_after.is_some() && cursor.updates_after.is_some());
    #[allow(clippy::redundant_closure_for_method_calls)]
    let by_name = |name: &str| {
        hub.read(|read| read.all::<ar_tasks::Project>()).unwrap().into_iter().find(|project| project.name == name)
    };
    let website = by_name("Website relaunch").unwrap();
    assert_eq!(website.status, ar_tasks::ProjectStatus::Started);
    assert_eq!(website.description, "Relaunch the **marketing** site.");
    assert_eq!(website.lead, Some(ar_tasks::model::Party::Person { id: "grace-hopper".into() }));
    // A project without content has its summary; an archived one is archived.
    assert_eq!(by_name("Mobile app").unwrap().description, "A first version for phones");
    assert!(by_name("Old experiment").unwrap().archived);
    let updates = hub.read(|read| ar_tasks::project_updates::updates(read, website.id)).unwrap();
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0].health, ar_tasks::Health::AtRisk);
    assert!(
        updates[0].edited.is_some()
            && updates[1].author == ar_tasks::model::Party::Person { id: "grace-hopper".into() }
    );
    let conn = hub.read(|read| connection(read, Host::Linear)).unwrap().unwrap();
    assert_eq!(conn.project_status_id(ar_tasks::ProjectStatus::Paused), Some("ps-paused"));

    // Nothing changed: the poll asks and stores nothing new.
    let before = asked(dir.path()).len();
    let still = pull(&hub, &http, cursor.clone(), NOW + 60, Vec::new()).unwrap();
    assert_eq!(
        &asked(dir.path())[before..],
        [
            "Workspace",
            "Issues",
            "Comments",
            "ChangedProjects",
            "ChangedProjectUpdates",
            "ChangedProjectMilestones",
            "ChangedDocuments"
        ]
    );
    assert_eq!(still.issues_after, cursor.issues_after);

    // Linear changed WW-1 and a comment came in.
    let http = linear(dir.path(), "updated");
    let cursor = pull(&hub, &http, still, NOW + 120, Vec::new()).unwrap();
    let one = task(&hub, "iss-1").unwrap();
    assert_eq!(
        (one.status, one.remote_state.as_ref().map(|state| state.name.as_str())),
        (Status::InDevelopment, Some("QA"))
    );
    assert_eq!(cursor.issues_after, Some(wire::seconds(&Value::from("2026-12-12T08:00:00.000Z")).unwrap()));
    let said = |id: TaskId| {
        hub.read(|read| ar_tasks::data::history(read, id))
            .unwrap()
            .iter()
            .filter(|entry| matches!(entry.change, Change::Comment { .. }))
            .count()
    };
    assert_eq!((said(one.id), said(task(&hub, "iss-3").unwrap().id)), (3, 1));
    // The project was renamed there and a new update was written on it.
    assert!(by_name("Website relaunch (live)").is_some() && by_name("Website relaunch").is_none());
    assert_eq!(hub.read(|read| ar_tasks::project_updates::updates(read, website.id)).unwrap().len(), 3);
    // And a milestone was renamed there.
    let renamed = hub.read(|read| ar_tasks::milestones::milestone(read, editor.id)).unwrap().unwrap();
    assert_eq!(renamed.name, "Document editor (v2)");
    // And a line was written in a document there.
    assert_eq!(plan().latest, 2);

    // A quarter of an hour on, the open tickets are asked for: WW-2 isn't returned any more.
    let http = linear(dir.path(), "");
    let before = asked(dir.path()).len();
    let cursor = pull(&hub, &http, cursor, NOW + 20 * 60, Vec::new()).unwrap();
    assert!(asked(dir.path())[before..].contains(&"IssuesById".to_owned()));
    assert_eq!(cursor.archive_at, NOW + 20 * 60);
    assert!(asked(dir.path())[before..].contains(&"ProjectsById".to_owned()));
    assert!(asked(dir.path())[before..].contains(&"MilestoneIds".to_owned()), "the stored milestones are checked too");
    assert_eq!(cursor.archive_projects_at, NOW + 20 * 60);
    assert!(asked(dir.path())[before..].contains(&"DocumentsById".to_owned()));
    assert_eq!(cursor.archive_documents_at, NOW + 20 * 60);
    assert!(task(&hub, "iss-2").unwrap().deleted, "gone from Linear is archived here");
    assert!(!task(&hub, "iss-1").unwrap().deleted && !task(&hub, "iss-3").unwrap().deleted);
}

#[test]
fn the_ticket_on_screen_is_read_again_and_answers_the_request_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let http = linear(dir.path(), "");
    let mut cursor = Cursor::default();
    for step in 0..4 {
        cursor = pull(&hub, &http, cursor, NOW + step, Vec::new()).unwrap();
    }
    assert!(cursor.import.is_none(), "imported");
    let id = task(&hub, "iss-1").unwrap().id;
    hub.apply(&Actor::App, &HostedAction::Refresh { task: id }).unwrap();
    assert_eq!(hub.read(requests).unwrap().len(), 1);
    let before = asked(dir.path()).len();
    // The hub stamps a request with the real time, so the read that answers it starts after that.
    let later = jiff::Timestamp::now().as_second() + 1;
    pull(&hub, &http, cursor, later, vec!["iss-1".into()]).unwrap();
    assert!(asked(dir.path())[before..].contains(&"IssuesById".to_owned()));
    assert_eq!(hub.read(requests).unwrap().len(), 0);
}

#[test]
fn nothing_is_pulled_until_a_team_is_chosen_and_a_chosen_one_is_imported_alone() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::in_memory().unwrap();
    hub.apply(&Actor::App, &ConnectionAction::TokenSaved { host: Host::Linear }).unwrap();
    let http = linear(dir.path(), "");
    let cursor = pull(&hub, &http, Cursor::default(), NOW, Vec::new()).unwrap();
    assert_eq!(asked(dir.path()), ["Workspace"], "only the key is checked");
    assert_eq!(cursor, Cursor { issue_fields: ISSUE_FIELDS_VERSION, ..Cursor::default() });
    assert_eq!(hub.read(ar_tasks::people::all).unwrap().len(), 1);
}

#[test]
fn a_rate_limit_and_a_refused_key_are_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let limited = linear(dir.path(), "ratelimited");
    let error = pull(&hub, &limited, Cursor::default(), NOW, Vec::new()).unwrap_err();
    assert!(matches!(&error, Failure::Failed(message) if message.contains("rate limit")), "{error:?}");
    let http = linear(dir.path(), "");
    let refused = run(
        &Net { http: &http, pacer: &Pacer::new(Duration::ZERO), key: "lin_api_bad", avatars: None },
        &mut Env {
            now: NOW,
            connection: &Connection::new(Host::Linear),
            cursor: Cursor::default(),
            stored: &|_| false,
            fresh: Vec::new(),
            open: &Vec::<String>::new,
            stored_project: &|_| false,
            open_projects: &Vec::<String>::new,
            open_milestones: &|_| Vec::new(),
            open_documents: &Vec::<String>::new,
        },
    );
    assert!(matches!(refused, Err(Failure::Rejected(_))));
}

#[test]
fn the_cursor_round_trips_and_a_team_dropped_from_the_scope_stops_being_followed() {
    let mut cursor = Cursor::default();
    cursor.teams.insert("a".into());
    cursor.issues_after = Some(5);
    cursor.projects_after = Some(5);
    cursor.milestones_after = Some(5);
    cursor.documents_after = Some(5);
    let json = serde_json::to_value(&cursor).unwrap();
    assert_eq!(Cursor::of(Some(&json)), cursor);
    assert_eq!(Cursor::of(None), Cursor::default());
    let wanted: BTreeSet<String> = ["a".to_owned()].into();
    assert!(!cursor.busy(&wanted));
    let unread = Cursor { projects_after: None, ..cursor.clone() };
    assert!(unread.busy(&wanted), "the projects of the teams aren't read yet");
    let unread = Cursor { milestones_after: None, ..cursor.clone() };
    assert!(unread.busy(&wanted), "the milestones of the projects aren't read yet");
    let unread = Cursor { documents_after: None, ..cursor.clone() };
    assert!(unread.busy(&wanted), "the documents of the projects aren't read yet");
    let more: BTreeSet<String> = ["a".to_owned(), "b".to_owned()].into();
    assert!(cursor.busy(&more), "a team just chosen is imported at once");
    cursor.comments_page = Some("p".into());
    assert!(cursor.busy(&wanted), "a page to go is pulled at once");
}

/// The pulls an import takes (its pages, and their comments), the cursor at the end.
fn imported(dir: &Path, hub: &Hub, http: &Http) -> Cursor {
    let mut cursor = Cursor::default();
    for step in 0..10 {
        cursor = pull(hub, http, cursor, NOW + step, Vec::new()).unwrap();
    }
    assert!(
        cursor.import.is_none() && cursor.projects_import.is_none() && cursor.documents_after.is_some(),
        "imported: {:?}",
        asked(dir)
    );
    cursor
}

/// A quarter of Linear's cap of 10,000 points a query.
const COMPLEXITY_BUDGET: f64 = 2_500.0;

// Linear's complexity formula: a property is 0.1 point, an object 1, and a connection multiplies
// what it holds by its page size (50 without one).
#[derive(Debug)]
struct Field {
    name: String,
    first: Option<f64>,
    children: Vec<Field>,
}

fn tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut at) = (Vec::new(), 0);
    while at < chars.len() {
        match chars[at] {
            '{' | '}' => {
                out.push(chars[at].to_string());
                at += 1;
            }
            '(' => {
                let (start, mut depth) = (at, 0);
                loop {
                    depth += i32::from(chars[at] == '(') - i32::from(chars[at] == ')');
                    if depth == 0 {
                        break;
                    }
                    at += 1;
                }
                out.push(chars[start..=at].iter().collect());
                at += 1;
            }
            c if c.is_whitespace() || c == ',' => at += 1,
            _ => {
                let start = at;
                while at < chars.len() && !matches!(chars[at], '{' | '}' | '(' | ',') && !chars[at].is_whitespace() {
                    at += 1;
                }
                out.push(chars[start..at].iter().collect());
            }
        }
    }
    out
}

fn selection(tokens: &[String], at: &mut usize) -> Vec<Field> {
    let mut fields = Vec::new();
    while tokens[*at] != "}" {
        let name = tokens[*at].clone();
        *at += 1;
        let mut first = None;
        if tokens[*at].starts_with('(') {
            let args = &tokens[*at];
            first = args
                .split("first:")
                .nth(1)
                .and_then(|rest| rest.trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse::<f64>().ok());
            *at += 1;
        }
        let mut children = Vec::new();
        if tokens[*at] == "{" {
            *at += 1;
            children = selection(tokens, at);
        }
        fields.push(Field { name, first, children });
    }
    *at += 1;
    fields
}

fn points(fields: &[Field]) -> f64 {
    fields
        .iter()
        .map(|field| {
            if field.children.is_empty() {
                return 0.1;
            }
            let connection = field.children.iter().any(|child| child.name == "nodes");
            if !connection {
                return 1.0 + points(&field.children);
            }
            let size = field.first.unwrap_or(50.0);
            field
                .children
                .iter()
                .map(|child| {
                    if child.name == "nodes" {
                        size * (1.0 + points(&child.children))
                    } else {
                        1.0 + points(&child.children)
                    }
                })
                .sum()
        })
        .sum()
}

/// What Linear would make of `query`: fragments spread, then the formula, rounded up.
fn complexity(query: &str) -> f64 {
    let (operation, fragments) = query.split_once("fragment ").unwrap_or((query, ""));
    let mut operation = operation.to_owned();
    if let (Some(start), Some(end)) = (fragments.find('{'), fragments.rfind('}')) {
        let name = fragments.split_whitespace().next().unwrap();
        operation = operation.replace(&format!("...{name}"), &fragments[start + 1..end]);
    }
    let tokens = tokens(&operation);
    let mut at = tokens.iter().position(|token| token == "{").unwrap() + 1;
    points(&selection(&tokens, &mut at)).ceil()
}

#[test]
fn every_query_stays_under_a_quarter_of_linears_complexity_cap() {
    let key = "k";
    let teams = vec!["t".to_owned()];
    let ids: Vec<String> = (0..queries::IDS_PER_REQUEST).map(|n| format!("id-{n}")).collect();
    let asked = [
        queries::workspace(key),
        queries::reference(Some("c"), key),
        queries::states(Some("c"), key),
        queries::labels(Some("c"), key),
        queries::import_page(&teams, "2026-09-15T00:00:00Z", Some("c"), key),
        queries::changed_issues(&teams, "2026-09-15T00:00:00Z", Some("c"), key),
        queries::changed_comments(&teams, "2026-09-15T00:00:00Z", Some("c"), key),
        queries::issue_comments(&ids, Some("c"), key),
        queries::issues_by_id(&ids, None, key),
        queries::issues_by_id(&ids, Some(&teams), key),
        queries::project_statuses(Some("c"), key),
        queries::import_projects(&teams, Some("c"), key),
        queries::changed_projects(&teams, "2026-09-15T00:00:00Z", Some("c"), key),
        queries::projects_by_id(&ids, key),
        queries::project_updates(&ids, Some("c"), key),
        queries::changed_project_updates(&teams, "2026-09-15T00:00:00Z", Some("c"), key),
        // The lookup a relation's delete (or a duplicate create) makes.
        Request::post_json(
            API,
            &serde_json::json!({"operationName": "IssueRelations", "query": push::RELATIONS, "variables": {"id": "i"}}),
        ),
        queries::import_milestones(&teams, Some("c"), key),
        queries::changed_project_milestones(&teams, "2026-09-15T00:00:00Z", Some("c"), key),
        queries::milestone_ids(&ids, key),
        queries::import_documents(&teams, Some("c"), key),
        queries::changed_documents(&teams, "2026-09-15T00:00:00Z", Some("c"), key),
        queries::documents_by_id(&ids, key),
    ];
    for request in asked {
        let body: Value = serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
        let (name, query) = (body["operationName"].as_str().unwrap(), body["query"].as_str().unwrap());
        let cost = complexity(query);
        assert!(cost <= COMPLEXITY_BUDGET, "{name} costs {cost} points");
        assert!(cost > 1.0, "{name} is estimated");
    }
    // The check bites: the first reference query (250 teams with 100 states each) was far over
    // the cap of 10,000.
    let old = "query Reference($after: String) {
  viewer { id name }
  teams(first: 250) { nodes { id key name states(first: 100) { nodes { id name type color position } } } }
}";
    assert!(complexity(old) > 10_000.0, "{}", complexity(old));
}

#[test]
fn an_answer_with_errors_is_not_stored_and_does_not_move_the_cursor() {
    let partial = answer("issues_partial_error.json", 200);
    assert!(partial.json().unwrap()["data"]["issues"]["nodes"][0]["description"].is_null());
    let refused = answered(&partial, KEY);
    assert!(matches!(&refused, Err(Failure::Failed(message)) if message.contains("Failed to load")), "{refused:?}");

    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let cursor = imported(dir.path(), &hub, &linear(dir.path(), ""));
    let before = task(&hub, "iss-1").unwrap();
    assert_eq!(before.purpose, "The board should follow Linear.");

    // The changes come with errors: nothing is stored, the description stays.
    let http = linear(dir.path(), "partial");
    let linked = hub.read(|read| connection(read, Host::Linear)).unwrap().unwrap();
    let mut env = Env {
        now: NOW + 60,
        connection: &linked,
        cursor: cursor.clone(),
        stored: &|_| true,
        fresh: Vec::new(),
        open: &Vec::<String>::new,
        stored_project: &|_| true,
        open_projects: &Vec::<String>::new,
        open_milestones: &|_| Vec::new(),
        open_documents: &Vec::<String>::new,
    };
    let result = run(&Net { http: &http, pacer: &Pacer::new(Duration::ZERO), key: KEY, avatars: None }, &mut env);
    assert!(matches!(&result, Err(Failure::Failed(_))), "{:?}", result.map(|actions| actions.len()));
    assert_eq!(env.cursor, cursor, "the cursor stays where it was");
    assert_eq!(task(&hub, "iss-1").unwrap(), before);
}

#[test]
fn a_rate_limited_import_waits_and_resumes_from_its_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let http = linear(dir.path(), "limit-once");
    let pacer = Pacer::new(Duration::ZERO);
    let first = pull_paced(&pacer, &hub, &http, Cursor::default(), NOW, Vec::new()).unwrap();
    let cursor = pull_paced(&pacer, &hub, &http, first, NOW + 1, Vec::new()).unwrap();
    assert_eq!(cursor.import.as_ref().and_then(|import| import.after.as_deref()), Some("cursor-1"));

    // The second page of issues is answered with HTTP 429 and a Retry-After: the pull fails,
    // and the pacer holds back.
    let limited = pull_paced(&pacer, &hub, &http, cursor.clone(), NOW + 2, Vec::new()).unwrap_err();
    assert!(matches!(&limited, Failure::Failed(message) if message.contains("rate limit")), "{limited:?}");
    let until = pacer.held_until().expect("held after the limit");
    let wait = until.saturating_duration_since(Instant::now());
    assert!(wait > Duration::ZERO && wait <= Duration::from_secs(2), "{wait:?}");
    assert!(task(&hub, "iss-4").is_none(), "nothing of the page that was refused is stored");

    // While it's held, nothing is sent.
    let sent = asked(dir.path()).len();
    assert!(pull_paced(&pacer, &hub, &http, cursor.clone(), NOW + 3, Vec::new()).is_err());
    assert_eq!(asked(dir.path()).len(), sent);

    // When it ends the import resumes at the page it was at, not at the first.
    pacer.release();
    let resumed = pull_paced(&pacer, &hub, &http, cursor, NOW + 4, Vec::new()).unwrap();
    assert!(task(&hub, "iss-4").is_some());
    assert!(resumed.import.as_ref().is_some_and(|import| import.issues_done));
    let pages: Vec<String> = bodies(dir.path()).into_iter().filter(|body| body.contains("query Issues(")).collect();
    assert_eq!(pages.len(), 3, "the first page, the refused one, and its retry");
    assert!(!pages[0].contains("cursor-1") && pages[1].contains("cursor-1") && pages[2].contains("cursor-1"));
}

#[test]
fn an_issue_with_more_comments_than_a_page_has_them_all() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let http = linear(dir.path(), "many-comments");
    let mut cursor = pull(&hub, &http, Cursor::default(), NOW, Vec::new()).unwrap();
    // The comments are read after the issues, a page at a time, before the next page of issues.
    cursor = pull(&hub, &http, cursor, NOW + 1, Vec::new()).unwrap();
    let step = cursor.import.as_ref().and_then(|import| import.comments.as_ref()).expect("a page of comments to go");
    assert_eq!(step.after.as_deref(), Some("comments-2"));
    cursor = pull(&hub, &http, cursor, NOW + 2, Vec::new()).unwrap();
    let import = cursor.import.as_ref().unwrap();
    assert!(import.comments.is_none() && import.after.as_deref() == Some("cursor-1"));
    let one = task(&hub, "iss-1").unwrap();
    let said = hub
        .read(|read| ar_tasks::data::history(read, one.id))
        .unwrap()
        .iter()
        .filter(|entry| matches!(entry.change, Change::Comment { .. }))
        .count();
    assert_eq!(said, 35, "all of them, not the first page");
}

#[test]
fn a_team_turned_off_mid_import_is_not_fetched_any_more() {
    const OPS: &str = "b84e1d7c-62a9-4f30-a1d5-3c7e90f2b684";
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    hub.apply(&Actor::Operator, &ConnectionAction::SetTeam { host: Host::Linear, team: OPS.into(), on: true }).unwrap();
    let http = linear(dir.path(), "");
    let cursor = pull(&hub, &http, Cursor::default(), NOW, Vec::new()).unwrap();
    let first = bodies(dir.path()).into_iter().find(|body| body.contains("query Issues(")).unwrap();
    assert!(first.contains(WW) && first.contains(OPS));

    hub.apply(&Actor::Operator, &ConnectionAction::SetTeam { host: Host::Linear, team: OPS.into(), on: false })
        .unwrap();
    let cursor = pull(&hub, &http, cursor, NOW + 1, Vec::new()).unwrap();
    let import = cursor.import.as_ref().unwrap();
    assert_eq!(import.teams, [WW]);
    let asked_now = bodies(dir.path());
    let last = asked_now.last().unwrap();
    // It starts again for the team that's left: its page cursor was for the question about both.
    assert!(last.contains("query Issues(") && last.contains(WW), "{last}");
    assert!(!last.contains(OPS) && !last.contains("cursor-1"), "{last}");
}

/// A stored ticket of team WW, remote id `id`.
fn stored_ticket(id: &str, n: u32) -> PulledTicket {
    PulledTicket {
        id: id.into(),
        key: format!("WW-{n}"),
        url: None,
        team: WW.into(),
        title: format!("Ticket {n}"),
        description: String::new(),
        state: None,
        assignee: None,
        creator: None,
        subscribers: Vec::new(),
        priority: 3,
        parent: None,
        blocked_by: Vec::new(),
        previous_keys: Vec::new(),
        project: None,
        milestone: None,
        estimate: None,
        labels: Vec::new(),
        created: 1_000,
        updated: 2_000,
        archived: false,
    }
}

/// `count` tickets `t-01`.. stored as a pull stores them.
fn store_tickets(hub: &Hub, count: u32) -> Vec<String> {
    let ids: Vec<String> = (1..=count).map(|n| format!("t-{n:02}")).collect();
    let mut page = Pulled::new(Host::Linear);
    page.tickets = ids.iter().zip(1..).map(|(id, n)| stored_ticket(id, n)).collect();
    hub.apply(&Actor::Connector { name: "linear".into() }, &HostedAction::store(page)).unwrap();
    ids
}

/// A cursor of an import that's done, whose times are `at`.
fn following(at: i64) -> Cursor {
    Cursor {
        teams: [WW.to_owned()].into(),
        issues_after: Some(at),
        comments_after: Some(at),
        reference_at: at,
        archive_at: at,
        projects_after: Some(at),
        updates_after: Some(at),
        archive_projects_at: at,
        milestones_after: Some(at),
        documents_after: Some(at),
        archive_documents_at: at,
        issue_fields: ISSUE_FIELDS_VERSION,
        ..Cursor::default()
    }
}

#[test]
fn a_batch_of_refreshes_answers_only_the_requests_it_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let http = linear(dir.path(), "");
    let ids = store_tickets(&hub, 26);
    for id in &ids {
        hub.apply(&Actor::App, &HostedAction::Refresh { task: task(&hub, id).unwrap().id }).unwrap();
    }
    assert_eq!(hub.read(requests).unwrap().len(), 26);
    // The hub stamps a request with the real time, so a read that starts after that answers it.
    let later = jiff::Timestamp::now().as_second() + 1;
    // A read names at most a batch of ids: the rest of the queue is left.
    let cursor = pull(&hub, &http, following(later), later, ids.clone()).unwrap();
    let left = hub.read(requests).unwrap();
    assert_eq!(left.len(), 1, "{}", ids.len());
    assert_eq!(left[0].task, task(&hub, "t-26").unwrap().id);
    // The next read has it.
    pull(&hub, &http, cursor, later + 1, vec!["t-26".into()]).unwrap();
    assert_eq!(hub.read(requests).unwrap().len(), 0);
}

#[test]
fn the_archive_pass_goes_on_where_it_was_though_the_tickets_it_archived_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let http = linear(dir.path(), "");
    let ids = store_tickets(&hub, 30);
    let later = jiff::Timestamp::now().as_second() + 1;
    // Linear returns none of the first batch of 25 (it answers about other issues): archived.
    let cursor = pull(&hub, &http, Cursor { archive_at: 0, ..following(later) }, later, Vec::new()).unwrap();
    assert!(ids[..25].iter().all(|id| task(&hub, id).unwrap().deleted));
    assert!(ids[25..].iter().all(|id| !task(&hub, id).unwrap().deleted), "not asked about yet");
    assert_eq!(cursor.archive_after.as_deref(), Some("t-25"));
    // The next batch starts after the last id asked about, not 25 rows into what's left.
    let cursor = pull(&hub, &http, cursor, later + 1, Vec::new()).unwrap();
    let batch = bodies(dir.path()).into_iter().rfind(|body| body.contains("query IssuesById(")).unwrap();
    assert!(batch.contains("t-26") && batch.contains("t-30") && !batch.contains("t-25"), "{batch}");
    assert!(ids.iter().all(|id| task(&hub, id).unwrap().deleted), "all checked");
    assert_eq!((cursor.archive_after, cursor.archive_at), (None, later + 1));
}

#[test]
fn projects_statuses_and_updates_are_read_from_their_answers() {
    let statuses = wire::project_statuses(&data("project_statuses.json"));
    let kinds: Vec<_> = statuses.found.iter().map(|status| status.kind.as_str()).collect();
    assert_eq!(kinds, ["backlog", "planned", "started", "paused", "completed", "canceled"]);
    assert_eq!(statuses.found[2].position, 2);

    let first = wire::projects(&data("projects_page1.json"));
    assert_eq!(first.next.as_deref(), Some("cursor-p1"));
    let (website, mobile) = (&first.projects[0], &first.projects[1]);
    assert_eq!((website.start.as_deref(), website.target.as_deref()), (Some("2026-12-01"), Some("2027-02-28")));
    assert_eq!((website.team.as_deref(), website.archived), (Some(WW), false));
    // The summary stands in for content that's empty; no lead is none.
    assert_eq!((mobile.description.as_str(), mobile.lead.clone()), ("A first version for phones", None));
    let last = wire::projects(&data("projects_page2.json"));
    assert!(last.next.is_none() && last.projects[0].archived);
    assert!(first.newest.is_some());

    let updates = wire::project_updates(&data("project_updates.json"));
    assert_eq!(updates.updates.len(), 2);
    assert_eq!(updates.updates[1].health, ar_tasks::Health::AtRisk);
    assert!(updates.updates[1].edited.is_some() && updates.updates[0].edited.is_none());
    assert_eq!(updates.updates[0].project, "proj-1");

    let made = wire::project(&data("project_create.json")["projectCreate"]["project"]).unwrap();
    assert_eq!(made.name, "New project");
    let duplicate = Response::new(400, include_str!("../tests/fixtures/project_create_duplicate.json"));
    assert!(matches!(push::failure(&duplicate, "key"), Ok(Outcome::Rejected { .. })));
}

#[test]
fn a_cursor_from_before_projects_loads_and_starts_their_import() {
    let old = serde_json::json!({
        "teams": [WW], "issues_after": 5, "comments_after": 5, "reference_at": 5, "issue_fields": ISSUE_FIELDS_VERSION,
    });
    let cursor = Cursor::of(Some(&old));
    assert_eq!((cursor.projects_after, cursor.projects_import.clone(), cursor.updates_after), (None, None, None));
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let next =
        pull(&hub, &linear(dir.path(), ""), Cursor { reference_at: NOW, archive_at: NOW, ..cursor }, NOW, Vec::new())
            .unwrap();
    assert!(next.projects_import.is_some_and(|step| step.after.as_deref() == Some("cursor-p1")));
}

#[test]
fn the_teams_scales_and_the_issues_estimate_and_milestone_are_read_from_their_answers() {
    let workspace = parse(&answer("viewer_and_teams.json", 200), KEY).unwrap();
    let scale = |key: &str| workspace.teams.iter().find(|team| team.key == key).unwrap().estimates;
    assert_eq!(scale("WW").kind, ar_tasks::EstimateKind::TShirt);
    assert!(!scale("OPS").is_used());

    let page = wire::issues(&data("issues_page1.json"));
    assert_eq!((page.tickets[0].estimate, page.tickets[0].milestone.as_deref()), (Some(2), Some("ms-1")));
    assert_eq!((page.tickets[1].estimate, page.tickets[1].milestone.clone()), (None, None));

    let found = wire::project_milestones(&data("project_milestones.json"));
    let names: Vec<_> = found.milestones.iter().map(|milestone| milestone.name.as_str()).collect();
    assert_eq!(names, ["Document editor", "Review flow"]);
    assert_eq!(found.milestones[0].project, "proj-1");
    assert_eq!((found.milestones[0].target.as_deref(), found.milestones[1].sort_order), (Some("2027-01-31"), 1.0));
    assert!(found.next.is_none() && found.newest.is_some());
    assert_eq!(wire::milestone_ids(&data("milestone_ids.json")), (vec!["ms-1".to_owned(), "ms-2".to_owned()], false));
}

/// [`linear`], with all it says dated today.
fn linear_today(dir: &Path, stage: &str, now: i64) -> Http {
    linear(dir, stage);
    let day = jiff::Timestamp::from_second(now).unwrap().strftime("%Y-%m-%d").to_string();
    let (inner, program) = (dir.join("curl-recorded"), dir.join("curl"));
    std::fs::rename(&program, &inner).unwrap();
    let script =
        format!("#!/bin/sh\n'{}' \"$@\" | sed -E 's/\"2026-[0-9]{{2}}-[0-9]{{2}}T/\"{day}T/g'\n", inner.display());
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    Http::with_curl(program)
}

#[test]
fn an_import_sets_no_automation_off_and_what_changes_after_it_does() {
    use ar_store::automation_events::TICKET_EVENTS;
    use ar_store::automations::{Action as Does, AutomationStore, parse_trigger};

    let dir = tempfile::tempdir().unwrap();
    let hub = Arc::new(connected());
    let bot = serde_json::from_value(serde_json::json!({
        "version": 3, "id": "hubie", "name": "Hubie", "agent": "claude", "access": "all", "thread": "t", "created": 0
    }));
    hub.apply(&Actor::App, &StoreBot(bot.unwrap())).unwrap();
    for event in TICKET_EVENTS {
        let trigger = parse_trigger(&format!("on {}", event.replace('.', " ")), &jiff::tz::TimeZone::UTC).unwrap();
        let does = Does::Message { text: "Look".into() };
        AutomationStore::new(hub.clone(), "hubie").add(event, trigger, does, None, 1).unwrap();
    }
    ar_tasks::events::observe(&hub);
    let told = || -> Vec<String> {
        let waiting = hub.read(ar_store::automation_pending::waiting).unwrap();
        waiting.into_iter().flat_map(|pending| pending.events).map(|event| event.text).collect()
    };
    let now = hub.now();
    let http = linear_today(dir.path(), "", now);
    let mut cursor = Cursor::default();
    for step in 0..10 {
        cursor = pull(&hub, &http, cursor, now + step, Vec::new()).unwrap();
        assert_eq!(told(), [""; 0], "pull {step} of the import");
    }
    assert!(cursor.import.is_none() && cursor.projects_import.is_none() && cursor.documents_after.is_some());
    let http = linear_today(dir.path(), "updated", now);
    pull(&hub, &http, cursor, now + 60, Vec::new()).unwrap();
    let told = told();
    let commented = |key: &str| told.iter().filter(|text| text.contains(&format!(" commented on {key} "))).count();
    assert_eq!((commented("WW-1"), commented("WW-3")), (1, 1), "{told:?}");
}

struct StoreBot(ar_store::bots::Bot);

impl Action for StoreBot {
    fn name(&self) -> &'static str {
        "test.store_bot"
    }

    fn apply(&self, tx: &mut ar_data::Tx<'_>) -> Result<(), ar_data::Refused> {
        tx.put(&self.0);
        Ok(())
    }
}

#[test]
fn a_cursor_from_before_milestones_reads_every_milestone_once_and_imports_the_issues_again_once() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let http = linear(dir.path(), "");
    let done = imported(dir.path(), &hub, &http);
    let issues = |dir: &Path| asked(dir).iter().filter(|op| *op == "Issues").count();
    let first = issues(dir.path());

    // What was stored before milestones existed: the cursor says its issues were read with fewer fields.
    let old = Cursor { issue_fields: 0, milestones_after: None, ..done };
    let mut cursor =
        pull(&hub, &http, Cursor { reference_at: NOW + 9, archive_at: NOW + 9, ..old }, NOW + 10, Vec::new()).unwrap();
    assert_eq!(cursor.issue_fields, ISSUE_FIELDS_VERSION);
    assert!(cursor.import.is_some() && cursor.teams.is_empty(), "every team is imported again, page by page");
    for step in 11..40 {
        if cursor.import.is_none() && cursor.teams.contains(WW) && cursor.milestones_after.is_some() {
            break;
        }
        cursor = pull(&hub, &http, cursor, NOW + step, Vec::new()).unwrap();
    }
    assert!(cursor.import.is_none() && cursor.teams.contains(WW) && cursor.milestones_after.is_some());
    assert_eq!(issues(dir.path()) - first, 2, "the import's two pages of issues, once");
    let reads = |dir: &Path| asked(dir).iter().filter(|op| *op == "ProjectMilestones").count();
    assert_eq!(reads(dir.path()), 2, "the first import's read, and this one's");
    // Settled: the next pull asks only for changes.
    let before = asked(dir.path()).len();
    pull(&hub, &http, cursor, NOW + 100, Vec::new()).unwrap();
    assert!(!asked(dir.path())[before..].iter().any(|op| op == "ProjectMilestones" || op == "Projects"));
}

#[test]
fn documents_are_read_from_their_answers() {
    let page = wire::documents(&data("documents.json"));
    assert!(page.next.is_none() && page.newest.is_some());
    let (one, two) = (&page.documents[0], &page.documents[1]);
    assert_eq!((one.title.as_str(), one.project.as_deref()), ("Launch plan", Some("proj-1")));
    assert!(one.content.contains("* Write the copy") && !one.archived);
    assert_ne!(one.creator, two.creator);
    assert!(one.updated > two.updated && one.updated > one.created);
    let answer = |file: &str, name: &str, field: &str| wire::document(&data(file)[name][field]).unwrap();
    assert_eq!(answer("document_create.json", "documentCreate", "document").title, "Untitled");
    assert_eq!(answer("document_update.json", "documentUpdate", "document").id, "doc-1");
    assert!(answer("document_delete.json", "documentDelete", "entity").archived);
    assert!(!answer("document_unarchive.json", "documentUnarchive", "entity").archived);
    let duplicate = answer_of_a_duplicate();
    assert!(matches!(push::failure(&duplicate, "key"), Ok(Outcome::Rejected { .. })));
}

fn answer_of_a_duplicate() -> Response {
    answer("document_create_duplicate.json", 400)
}

#[test]
fn a_cursor_from_before_documents_reads_them_once() {
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let http = linear(dir.path(), "");
    let mut old = serde_json::to_value(following(NOW)).unwrap();
    for field in ["documents_import", "documents_after", "documents_page", "documents_newest"] {
        old.as_object_mut().unwrap().remove(field);
    }
    let mut cursor = Cursor::of(Some(&old));
    assert_eq!((cursor.documents_after, cursor.milestones_after), (None, Some(NOW)));
    for step in 0..3 {
        cursor = pull(&hub, &http, cursor, NOW + step, Vec::new()).unwrap();
    }
    let reads = asked(dir.path());
    assert_eq!(reads.iter().filter(|op| *op == "Documents").count(), 1);
    // The projects they're in weren't stored: they were asked for first.
    assert!(reads.contains(&"ProjectsById".to_owned()));
    assert_eq!(hub.read(|read| open_document_ids(read, Host::Linear)).unwrap(), ["doc-1", "doc-2"]);
}

/// A hub that syncs with the fake Linear, with its documents in.
fn writing(dir: &Path) -> Arc<Hub> {
    let hub = Arc::new(connected());
    imported(dir, &hub, &linear(dir, ""));
    hub
}

fn write_document(hub: &Hub, op: DocOp) -> DocId {
    let action = DocAction::new(Role::Operator, op);
    hub.apply(&Actor::Operator, &action).unwrap();
    match action.take() {
        Some(documents::Applied::Document { key, .. }) => key,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_documents_edits_are_sent_and_come_back_as_no_change() {
    let dir = tempfile::tempdir().unwrap();
    let hub = writing(dir.path());
    let sending = Sending { dir, hub, ticket: TaskId(1) };
    let stored = |key| sending.hub.read(|read| documents::document(read, key)).unwrap().unwrap();
    let key = sending.hub.read(|read| document_by_remote(read, Host::Linear, "doc-1")).unwrap().unwrap().id;
    let engine = sending.start();
    write_document(&sending.hub, DocOp::Update { key, text: "- Mine\n".into(), note: None, base: Some(1) });
    write_document(&sending.hub, DocOp::Rename { key, title: "Plan".into() });
    write_document(&sending.hub, DocOp::Archive { key });
    assert_eq!(sending.drained().len(), 0);
    let ops: Vec<_> = asked(sending.dir.path()).into_iter().filter(|op| op.starts_with("Document")).collect();
    assert!(ops.contains(&"DocumentUpdate".to_owned()) && ops.contains(&"DocumentDelete".to_owned()), "{ops:?}");
    write_document(&sending.hub, DocOp::Restore { key });
    assert_eq!(sending.drained().len(), 0);
    engine.shutdown();
    assert_eq!(sending.count("DocumentUnarchive"), 1);
    // Linear has it with its own bullets.
    let http = linear(sending.dir.path(), "");
    pull(&sending.hub, &http, following(sending.hub.now()), sending.hub.now(), Vec::new()).unwrap();
    let doc = stored(key);
    assert_eq!((doc.title.as_str(), doc.latest, doc.state), ("Plan", 2, DocState::Active));
}

#[test]
fn a_new_document_whose_answer_was_lost_is_found_by_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let hub = writing(dir.path());
    let sending = Sending { dir, hub, ticket: TaskId(1) };
    let project = sending.hub.read(|read| project_by_remote(read, Host::Linear, "proj-1")).unwrap().unwrap().id;
    let create =
        DocOp::Create { title: "Notes".into(), place: Place::Linear(project), text: "One".into(), ticket: None };
    let key = write_document(&sending.hub, create);
    sending.mode("lose-ack");
    let engine = sending.start();
    let until = Instant::now() + Duration::from_secs(20);
    // Written once Linear has it: what's asked is logged before the mode is read.
    let made = sending.dir.path().join("state/linear-documents.json");
    while !made.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    sending.mode("");
    assert_eq!(sending.drained().len(), 0);
    engine.shutdown();
    assert_eq!((sending.count("DocumentCreate"), sending.count("FindDocument")), (2, 1));
    let doc = sending.hub.read(|read| documents::document(read, key)).unwrap().unwrap();
    assert!(doc.remote.unwrap().url.is_some());
    assert_eq!(sending.hub.read(|read| open_document_ids(read, Host::Linear)).unwrap().len(), 3);
}

#[test]
fn a_document_with_a_file_of_this_computer_is_refused_unsent() {
    let dir = tempfile::tempdir().unwrap();
    let hub = writing(dir.path());
    let sending = Sending { dir, hub, ticket: TaskId(1) };
    let key = sending.hub.read(|read| document_by_remote(read, Host::Linear, "doc-1")).unwrap().unwrap().id;
    let engine = sending.start();
    let path = sending.dir.path().join("curl");
    for text in [SHOT.to_owned(), format!("[it]({})", path.display())] {
        write_document(&sending.hub, DocOp::Update { key, text, note: None, base: None });
        let left = sending.drained();
        assert!(left[0].failed && left[0].error.as_deref().unwrap().contains("is a file on this computer"));
    }
    engine.shutdown();
    assert_eq!((sending.count("DocumentUpdate"), sending.count("FileUpload")), (0, 0));
}

// ---- the files a text embeds ----

const SHOT: &str = "![shot](files/ab12/shot.png)";
const HOSTED: &str = "https://uploads.linear.app/fixture/1/shot.png";

/// Linear imported, `shot.png` kept with WW-1, and the fake Linear answering sends as `mode`.
struct Sending {
    dir: tempfile::TempDir,
    hub: Arc<Hub>,
    ticket: TaskId,
}

impl Sending {
    fn new(bytes: &[u8]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(connected());
        imported(dir.path(), &hub, &linear(dir.path(), ""));
        let ticket = task(&hub, "iss-1").unwrap().id;
        let sending = Self { dir, hub, ticket };
        let folder = sending.files().task_dir(ticket).join("files/ab12");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("shot.png"), bytes).unwrap();
        sending
    }

    fn files(&self) -> FileStore {
        FileStore::new(self.dir.path().join("tasks"))
    }

    fn mode(&self, mode: &str) {
        std::fs::write(self.dir.path().join("state/linear-send-mode"), mode).unwrap();
    }

    fn say(&self, op: Op) {
        let actor = ar_tasks::data::actor(&Role::Operator);
        self.hub.apply(&actor, &TaskAction::new(Role::Operator, op)).unwrap();
    }

    fn start(&self) -> Engine {
        let connector = LinearConnector::new(Arc::new(|| Some(KEY.into())))
            .with_http(linear(self.dir.path(), ""))
            .with_files(self.files());
        Engine::start(&self.hub, vec![Box::new(connector)]).unwrap()
    }

    /// Waits until nothing in the outbox is left to try.
    fn drained(&self) -> Vec<ar_data::sync::Unsent> {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let left = self.hub.read(|read| read.unsent("linear")).unwrap();
            if left.iter().all(|row| row.failed) || Instant::now() > until {
                return left;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn mutations(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("state/linear-mutations.jsonl")).unwrap_or_default()
    }

    fn count(&self, operation: &str) -> usize {
        asked(self.dir.path()).iter().filter(|op| *op == operation).count()
    }

    fn puts(&self) -> usize {
        std::fs::read_to_string(self.dir.path().join("state/linear-puts")).unwrap_or_default().lines().count()
    }
}

#[test]
fn an_image_is_uploaded_once_and_linked_by_linears_address_though_the_send_is_retried() {
    let sending = Sending::new(b"png");
    sending.say(Op::Comment { id: sending.ticket, text: SHOT.into() });
    sending.mode("reject");
    let engine = sending.start();
    let left = sending.drained();
    assert_eq!((left.len(), left[0].failed), (1, true));
    sending.mode("");
    sending.hub.apply(&Actor::Operator, &LinearEditAction::Retry { id: left[0].effect.id.clone() }).unwrap();
    assert_eq!(sending.drained().len(), 0);
    engine.shutdown();
    // The stand-in refuses a put that carries the key.
    assert_eq!((sending.count("FileUpload"), sending.puts()), (1, 1));
    let sent = sending.mutations();
    assert!(sent.contains(HOSTED) && !sent.contains("](files/"), "{sent}");
    let hosted = sending.hub.read(HostedFiles::read).unwrap();
    assert_eq!(std::fs::read(hosted.path(HOSTED, &sending.files()).unwrap()).unwrap(), b"png");
    let kept = sending.hub.read(|read| Ok(format!("{:?}", read.all::<HistoryEntry>()?))).unwrap();
    assert!(kept.contains(HOSTED));
}

#[test]
fn a_private_comments_image_is_never_uploaded_nor_its_words_sent() {
    let sending = Sending::new(b"png");
    let id = sending.ticket;
    let private = |text: &str| Op::Private(Box::new(Op::Comment { id, text: text.into() }));
    sending.say(private(&format!("Plumage {SHOT}")));
    sending.mode("reject");
    let engine = sending.start();
    // What's public goes, is refused and goes again; what's private never does.
    sending.say(Op::Comment { id, text: "For everyone".into() });
    let left = sending.drained();
    assert_eq!((left.len(), left[0].failed), (1, true));
    sending.mode("");
    sending.hub.apply(&Actor::Operator, &LinearEditAction::Retry { id: left[0].effect.id.clone() }).unwrap();
    assert_eq!(sending.drained().len(), 0);
    engine.shutdown();
    assert_eq!((sending.count("FileUpload"), sending.puts()), (0, 0));
    let sent = sending.mutations();
    assert!(sent.contains("For everyone") && !sent.contains("Plumage") && !sent.contains("shot.png"), "{sent}");
}

/// The number of the comment of `sending`'s ticket that says `text`.
fn said(sending: &Sending, text: &str) -> u64 {
    let rows = sending.hub.read(|read| ar_tasks::data::history_rows(read, sending.ticket)).unwrap();
    let says = |row: &&HistoryEntry| matches!(&row.entry.change, Change::Comment { text: said, .. } if said == text);
    rows.iter().find(says).unwrap().n
}

/// What was sent as new comments: their text and the comment they reply to.
fn sent_comments(sending: &Sending) -> Vec<(String, Option<String>)> {
    let lines = sending.mutations();
    let sent = lines.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
    sent.filter(|sent| sent["operation"] == "CommentCreate")
        .map(|sent| {
            let input = &sent["variables"]["input"];
            (input["body"].as_str().unwrap().to_owned(), input["parentId"].as_str().map(str::to_owned))
        })
        .collect()
}

#[test]
fn a_reply_goes_under_the_first_comment_of_its_thread_though_an_answer_was_lost() {
    let sending = Sending::new(b"png");
    let id = sending.ticket;
    let reply = |to: u64, text: &str| Op::Reply { to, op: Box::new(Op::Comment { id, text: text.into() }) };
    // To one pulled, to that reply, and to one that's still to be sent itself.
    sending.say(reply(said(&sending, "Started on this."), "Which branch?"));
    sending.say(reply(said(&sending, "Which branch?"), "The export one?"));
    sending.say(Op::Comment { id, text: "And the docs?".into() });
    sending.say(reply(said(&sending, "And the docs?"), "Later"));
    sending.mode("lose-ack");
    let engine = sending.start();
    let until = Instant::now() + Duration::from_secs(20);
    while sent_comments(&sending).is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    sending.mode("");
    assert_eq!(sending.drained().len(), 0);
    engine.shutdown();
    let mut sent = sent_comments(&sending);
    sent.dedup();
    let row = sending.hub.read(|read| ar_tasks::data::history_rows(read, id)).unwrap();
    let docs = row.iter().find_map(|row| match &row.entry.change {
        Change::Comment { text, remote, .. } if text == "And the docs?" => remote.as_ref()?.id.clone(),
        _ => None,
    });
    assert!(docs.is_some());
    let under = |text: &str, parent: Option<String>| (text.to_owned(), parent);
    assert_eq!(
        sent,
        [
            under("Which branch?", Some("cm-1".into())),
            under("The export one?", Some("cm-1".into())),
            under("And the docs?", None),
            under("Later", docs),
        ]
    );
}

#[test]
fn a_reply_to_a_comment_linear_refused_waits_with_the_reason_and_never_goes_loose() {
    let sending = Sending::new(b"png");
    let id = sending.ticket;
    sending.say(Op::Comment { id, text: "First".into() });
    sending.say(Op::Reply { to: said(&sending, "First"), op: Box::new(Op::Comment { id, text: "Second".into() }) });
    sending.mode("reject");
    let engine = sending.start();
    let left = sending.drained();
    assert_eq!(left.len(), 2);
    assert_eq!(left[1].error.as_deref(), Some("The comment it replies to isn't in Linear"));
    // Once the first is there, so is what the second needs.
    sending.mode("");
    for row in &left {
        sending.hub.apply(&Actor::Operator, &LinearEditAction::Retry { id: row.effect.id.clone() }).unwrap();
        assert!(sending.drained().iter().all(|left| left.effect.id != row.effect.id));
    }
    engine.shutdown();
    let sent = sent_comments(&sending);
    assert!(sent.iter().all(|(text, parent)| parent.is_some() == (text == "Second")), "{sent:?}");
    assert_eq!(sent.last().unwrap().0, "Second");
}

#[test]
fn replies_are_read_with_their_comment_and_an_older_cursor_reads_them_once_without_news() {
    let page = wire::comments(&data("issue_comments_replies.json"));
    let parents: Vec<_> = page.comments.iter().map(|said| said.parent.as_deref()).collect();
    assert_eq!(parents, [Some("cm-1"), Some("cm-1"), None, None]);

    // Stored flat, as they were before replies were read.
    let dir = tempfile::tempdir().unwrap();
    let hub = connected();
    let done = imported(dir.path(), &hub, &linear(dir.path(), ""));
    let id = task(&hub, "iss-1").unwrap().id;
    let mut flat = page.comments;
    for said in &mut flat {
        said.parent = None;
    }
    let mut pulled = Pulled::new(Host::Linear);
    pulled.comments = flat;
    hub.apply(&Actor::Connector { name: "linear".into() }, &HostedAction::store(pulled)).unwrap();
    let replies = || {
        let rows = hub.read(|read| ar_tasks::data::history_rows(read, id)).unwrap();
        let replied = rows.iter().filter(|row| ar_tasks::replies::root(row).is_some_and(|root| root != row.n));
        (rows.len(), replied.count())
    };
    let (count, none) = replies();
    assert_eq!(none, 0);
    let news = || hub.read(ar_tasks::inbox::load).unwrap().entries.len();
    let before = news();
    let http = linear(dir.path(), "replies");
    let mut cursor = Cursor { issue_fields: ISSUE_FIELDS_VERSION - 1, ..done };
    for step in 0..12 {
        cursor = pull(&hub, &http, cursor, NOW + 10 + step, Vec::new()).unwrap();
    }
    assert!(cursor.import.is_none() && cursor.issue_fields == ISSUE_FIELDS_VERSION);
    assert_eq!((replies(), news()), ((count, 2), before));
}

#[test]
fn a_refused_upload_or_an_empty_file_leaves_the_text_unsent_with_the_reason() {
    for (bytes, mode, why) in
        [(&b"png"[..], "reject-upload", "Linear refused shot.png: "), (b"", "", "shot.png is empty")]
    {
        let sending = Sending::new(bytes);
        sending.say(Op::Edit { id: sending.ticket, edit: Edit { purpose: Some(SHOT.into()), ..Edit::default() } });
        sending.mode(mode);
        let engine = sending.start();
        let left = sending.drained();
        engine.shutdown();
        assert!(left[0].failed && left[0].error.as_deref().unwrap().starts_with(why), "{:?}", left[0].error);
        assert!(!sending.mutations().contains("IssueUpdate"));
        assert_eq!(task(&sending.hub, "iss-1").unwrap().purpose, SHOT);
    }
}
