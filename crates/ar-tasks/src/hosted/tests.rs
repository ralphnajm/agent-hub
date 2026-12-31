use ar_data::{Actor as DataActor, Hub};

use super::*;
use crate::connection::ConnectionAction;
use crate::history::Change;
use crate::model::Priority;
use crate::remote::Account;

const LINEAR: Host = Host::Linear;

fn connector() -> DataActor {
    DataActor::Connector { name: LINEAR.key().into() }
}

fn state(id: &str, name: &str, kind: &str) -> WorkflowState {
    WorkflowState { id: id.into(), name: name.into(), kind: kind.into(), color: Some("#888".into()) }
}

fn team_states() -> Vec<WorkflowState> {
    vec![
        state("s-back", "Backlog", "backlog"),
        state("s-todo", "Todo", "unstarted"),
        state("s-prog", "In Progress", "started"),
        state("s-rev", "In Review", "started"),
        state("s-qa", "QA", "started"),
        state("s-done", "Done", "completed"),
        state("s-cancel", "Canceled", "canceled"),
    ]
}

fn person(id: &str, name: &str, email: &str) -> PulledPerson {
    PulledPerson {
        active: true,
        app: false,
        github: None,
        id: id.into(),
        name: name.into(),
        login: Some(name.to_lowercase()),
        email: Some(email.into()),
        avatar: None,
        url: None,
    }
}

fn ticket(id: &str, key: &str, state_id: &str) -> PulledTicket {
    PulledTicket {
        id: id.into(),
        key: key.into(),
        url: Some(format!("https://linear.app/example/issue/{key}")),
        team: "team-ww".into(),
        title: format!("Title of {key}"),
        description: "Why".into(),
        state: team_states().into_iter().find(|state| state.id == state_id),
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

fn comment(id: &str, issue: &str, author: Option<&str>, body: &str) -> PulledComment {
    PulledComment {
        parent: None,
        id: id.into(),
        issue: issue.into(),
        url: None,
        author: author.map(str::to_owned),
        body: body.into(),
        created: 1_500,
    }
}

/// A hub with Linear connected and the team `team-ww` chosen, as the Settings do.
fn hub() -> Hub {
    let hub = Hub::in_memory().unwrap();
    hub.apply(&DataActor::App, &ConnectionAction::TokenSaved { host: LINEAR }).unwrap();
    enable_team(&hub);
    hub
}

fn disable_team(hub: &Hub) {
    let pick = ConnectionAction::SetTeam { host: LINEAR, team: "team-ww".into(), on: false };
    hub.apply(&DataActor::Operator, &pick).unwrap();
}

fn page(tickets: Vec<PulledTicket>) -> Pulled {
    let mut pulled = Pulled::new(LINEAR);
    pulled.teams = vec![PulledTeam { id: "team-ww".into(), states: team_states() }];
    pulled.viewer = Some(person("u-ada", "Ada", "ada@example.test"));
    pulled.people =
        vec![person("u-ada", "Ada", "ada@example.test"), person("u-grace", "Grace Hopper", "grace@example.test")];
    pulled.tickets = tickets;
    pulled
}

fn store(hub: &Hub, pulled: Pulled) -> ar_data::Applied {
    hub.apply(&connector(), &HostedAction::store(pulled)).unwrap()
}

fn task_of(hub: &Hub, remote: &str) -> Task {
    hub.read(|read| task_by_remote(read, LINEAR, remote)).unwrap().unwrap()
}

fn history(hub: &Hub, task: &Task) -> Vec<Entry> {
    hub.read(|read| crate::data::history(read, task.id)).unwrap()
}

/// Writes rows the way a test needs them, which no action of the app would.
#[derive(Debug)]
struct Put {
    connection: Option<Connection>,
    task: Option<Task>,
    people: Vec<Person>,
}

impl Put {
    fn connection(connection: Connection) -> Self {
        Self { connection: Some(connection), task: None, people: Vec::new() }
    }

    fn task(task: Task) -> Self {
        Self { connection: None, task: Some(task), people: Vec::new() }
    }

    fn people(people: Vec<Person>) -> Self {
        Self { connection: None, task: None, people }
    }
}

impl Action for Put {
    fn name(&self) -> &'static str {
        "test.put"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if let Some(connection) = &self.connection {
            tx.put(connection);
        }
        if let Some(task) = &self.task {
            tx.put(task);
        }
        for person in &self.people {
            tx.put(person);
        }
        Ok(())
    }
}

#[test]
fn the_default_map_follows_linears_state_types() {
    let hub = hub();
    store(&hub, page(Vec::new()));
    let conn = hub.read(|read| connection(read, LINEAR)).unwrap().unwrap();
    let map = &conn.states["team-ww"];
    let status = |id: &str| map.into[id];
    assert_eq!(
        ["s-back", "s-todo", "s-prog", "s-rev", "s-qa", "s-done", "s-cancel"].map(status),
        [
            Status::Backlog,
            Status::ToDo,
            Status::InDevelopment,
            Status::InReview,
            Status::InDevelopment,
            Status::Done,
            Status::Cancelled
        ]
    );
    let out = |status: Status| map.out.iter().find(|(has, _)| *has == status).map(|(_, id)| id.as_str());
    assert_eq!(out(Status::InDevelopment), Some("s-prog"));
    assert_eq!(out(Status::InReview), Some("s-rev"));
    assert_eq!(out(Status::Blocked), None);
}

#[test]
fn a_team_without_a_review_state_sends_in_review_nowhere_and_a_chosen_map_stays() {
    let hub = hub();
    let mut pulled = page(Vec::new());
    pulled.teams[0].states.retain(|state| state.id != "s-rev");
    store(&hub, pulled);
    let conn = hub.read(|read| connection(read, LINEAR)).unwrap().unwrap();
    assert!(conn.states["team-ww"].out.iter().all(|(status, _)| *status != Status::InReview));

    // The user's own choice for a state isn't rewritten by the next pull; a new state joins.
    let mut chosen = conn.clone();
    chosen.states.get_mut("team-ww").unwrap().into.insert("s-qa".into(), Status::InReview);
    hub.apply(&DataActor::App, &Put::connection(chosen)).unwrap();
    let mut again = page(Vec::new());
    again.teams[0].states.retain(|state| state.id != "s-rev");
    again.teams[0].states.push(state("s-new", "Triage", "triage"));
    store(&hub, again);
    let map = hub.read(|read| connection(read, LINEAR)).unwrap().unwrap().states["team-ww"].clone();
    assert_eq!(map.into["s-qa"], Status::InReview);
    assert_eq!(map.into["s-new"], Status::Backlog);
}

#[test]
fn a_ticket_is_stored_as_a_hosted_one_with_what_linear_says_of_it() {
    let hub = hub();
    let mut issue = ticket("i-1", "WW-1", "s-qa");
    issue.assignee = Some("u-grace".into());
    issue.creator = Some("u-grace".into());
    issue.subscribers = vec!["u-ada".into(), "u-grace".into()];
    issue.priority = 1;
    issue.previous_keys = vec!["OLD-4".into(), "WW-1".into()];
    store(&hub, page(vec![issue]));

    let task = task_of(&hub, "i-1");
    assert!(task.id.is_hosted());
    assert_eq!(task.key(), "WW-1");
    assert_eq!((task.title.as_str(), task.purpose.as_str()), ("Title of WW-1", "Why"));
    assert_eq!(task.status, Status::InDevelopment);
    assert_eq!(task.remote_state.as_ref().map(|state| state.name.as_str()), Some("QA"));
    assert_eq!(task.priority, Priority::Urgent);
    assert_eq!(task.assignee, Assignee::Person { id: "grace-hopper".into() });
    assert_eq!(task.created_by, Actor::Person { id: "grace-hopper".into() });
    assert_eq!(task.watchers, [Party::operator(), Party::Person { id: "grace-hopper".into() }]);
    assert_eq!(task.aliases, ["OLD-4"]);
    assert_eq!(task.repo, None);
    let remote = task.remote.clone().unwrap();
    assert_eq!((remote.scope.as_deref(), remote.connection.as_str()), (Some("team-ww"), "linear"));
    assert_eq!(remote.id.as_deref(), Some("i-1"));
    let log = history(&hub, &task);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].change, Change::Created);
    assert_eq!(log[0].actor, Actor::Person { id: "grace-hopper".into() });
}

#[test]
fn a_read_older_than_what_is_stored_is_ignored() {
    let hub = hub();
    let mut newer = ticket("i-1", "WW-1", "s-done");
    newer.updated = 5_000;
    store(&hub, page(vec![newer]));
    let older = ticket("i-1", "WW-1", "s-todo");
    let applied = store(&hub, page(vec![older]));
    assert!(applied.changes.changes.is_empty(), "{:?}", applied.changes);
    assert_eq!(task_of(&hub, "i-1").status, Status::Done);
}

#[test]
fn priority_none_is_normal() {
    let hub = hub();
    let mut issue = ticket("i-1", "WW-1", "s-todo");
    issue.priority = 0;
    store(&hub, page(vec![issue]));
    assert_eq!(task_of(&hub, "i-1").priority, Priority::Normal);
}

#[test]
fn storing_a_page_again_changes_nothing() {
    let hub = hub();
    let mut issue = ticket("i-1", "WW-1", "s-todo");
    issue.assignee = Some("u-ada".into());
    let mut pulled = page(vec![issue]);
    pulled.comments = vec![comment("c-1", "i-1", Some("u-grace"), "Hello")];
    store(&hub, pulled.clone());
    let again = store(&hub, pulled);
    assert!(again.changes.changes.is_empty(), "{:?}", again.changes);
}

#[test]
fn a_change_there_is_stored_with_history_by_the_host() {
    let hub = hub();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let mut moved = ticket("i-1", "WW-1", "s-qa");
    moved.title = "Renamed".into();
    moved.updated = 3_000;
    store(&hub, page(vec![moved]));
    let task = task_of(&hub, "i-1");
    assert_eq!((task.status, task.title.as_str(), task.updated), (Status::InDevelopment, "Renamed", 3_000));
    let log = history(&hub, &task);
    let host = Actor::Host { host: LINEAR };
    assert_eq!(log.len(), 3);
    assert!(log[1..].iter().all(|entry| entry.actor == host && entry.at == 3_000));
    assert!(matches!(&log[1].change, Change::Set { field: Field::Title, .. }));
    assert!(matches!(&log[2].change, Change::Status { from: Status::ToDo, to: Status::InDevelopment, .. }));
}

#[test]
fn a_status_set_here_stands_until_the_state_there_changes() {
    let hub = hub();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-prog")]));
    let mut task = task_of(&hub, "i-1");
    task.status = Status::Blocked;
    hub.apply(&DataActor::App, &Put::task(task)).unwrap();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-prog")]));
    assert_eq!(task_of(&hub, "i-1").status, Status::Blocked);
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-done")]));
    assert_eq!(task_of(&hub, "i-1").status, Status::Done);
}

#[test]
fn parents_and_blockers_resolve_across_a_page_and_from_the_store() {
    let hub = hub();
    store(&hub, page(vec![ticket("i-3", "WW-3", "s-todo")]));
    let mut child = ticket("i-2", "WW-2", "s-todo");
    child.parent = Some("i-1".into());
    child.blocked_by = vec!["i-3".into(), "i-unknown".into()];
    store(&hub, page(vec![child, ticket("i-1", "WW-1", "s-todo")]));
    let task = task_of(&hub, "i-2");
    assert_eq!(task.parent, Some(task_of(&hub, "i-1").id));
    assert_eq!(task.blocked_by, [task_of(&hub, "i-3").id]);
    // Hosted rows are numbered on their own: no local number is used up.
    let local = hub.read(|read| read.get::<crate::data::Counter>("next")).unwrap();
    assert_eq!(local, None);
}

#[test]
fn archived_there_is_archived_here_and_restores() {
    let hub = hub();
    let mut issue = ticket("i-1", "WW-1", "s-todo");
    store(&hub, page(vec![issue.clone()]));
    issue.archived = true;
    issue.updated = 2_500;
    store(&hub, page(vec![issue.clone()]));
    let task = task_of(&hub, "i-1");
    assert!(task.deleted);
    assert_eq!(history(&hub, &task).last().unwrap().change, Change::Deleted);
    issue.archived = false;
    issue.updated = 2_600;
    store(&hub, page(vec![issue]));
    let task = task_of(&hub, "i-1");
    assert!(!task.deleted);
    assert_eq!(history(&hub, &task).last().unwrap().change, Change::Restored);
}

#[test]
fn what_the_host_no_longer_returns_is_archived_never_deleted() {
    let hub = hub();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo"), ticket("i-2", "WW-2", "s-todo")]));
    let mut gone = Pulled::new(LINEAR);
    gone.missing = vec!["i-1".into(), "i-nope".into()];
    store(&hub, gone);
    assert!(task_of(&hub, "i-1").deleted);
    assert!(!task_of(&hub, "i-2").deleted);
    let open = hub.read(|read| open_remote_ids(read, LINEAR)).unwrap();
    assert_eq!(open.len(), 1);
}

#[test]
fn comments_are_stored_once_by_their_authors_and_an_edit_replaces_the_text() {
    let hub = hub();
    let mut pulled = page(vec![ticket("i-1", "WW-1", "s-todo")]);
    pulled.comments = vec![
        comment("c-1", "i-1", Some("u-grace"), "From Grace"),
        comment("c-2", "i-1", Some("u-ada"), "From the viewer"),
        comment("c-3", "i-1", None, "From nobody known"),
        comment("c-4", "i-elsewhere", Some("u-grace"), "On an issue not stored"),
    ];
    store(&hub, pulled.clone());
    let task = task_of(&hub, "i-1");
    let said = |log: &[Entry]| -> Vec<(Actor, String)> {
        log.iter()
            .filter_map(|entry| match &entry.change {
                Change::Comment { text, .. } => Some((entry.actor.clone(), text.clone())),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        said(&history(&hub, &task)),
        [
            (Actor::Person { id: "grace-hopper".into() }, "From Grace".to_owned()),
            (Actor::Operator, "From the viewer".to_owned()),
            (Actor::Host { host: LINEAR }, "From nobody known".to_owned()),
        ]
    );
    pulled.comments[0].body = "From Grace, edited".into();
    store(&hub, pulled);
    let log = history(&hub, &task);
    assert_eq!(said(&log).len(), 3);
    assert_eq!(said(&log)[0].1, "From Grace, edited");
    let Change::Comment { remote: Some(remote), .. } = &log[1].change else { panic!("{:?}", log[1]) };
    assert_eq!(remote.id.as_deref(), Some("c-1"));
}

#[test]
fn the_viewer_is_the_operator_and_a_shared_address_is_one_person() {
    let hub = hub();
    // The operator has a name and email of their own; a local person shares Grace's email.
    let operator = Person { name: "Ralph".into(), emails: vec!["ralph@example.test".into()], ..Person::operator() };
    let local = Person { emails: vec!["GRACE@example.test".into()], ..Person::new("gh", "G. Hopper") };
    hub.apply(&DataActor::App, &Put::people(vec![operator, local])).unwrap();
    store(&hub, page(Vec::new()));
    let people = hub.read(crate::people::all).unwrap();
    let operator = people.iter().find(|person| person.is_operator()).unwrap();
    assert_eq!((operator.name.as_str(), operator.account(LINEAR).unwrap().id.as_str()), ("Ralph", "u-ada"));
    assert_eq!(operator.emails, ["ralph@example.test", "ada@example.test"], "the viewer's address is theirs");
    assert_eq!(people.len(), 2, "the viewer isn't a person of their own: {people:?}");
    // Joined by email: the one with a Linear account is kept, and the other's id stays theirs.
    let grace = people.iter().find(|person| person.id == "grace-hopper").unwrap();
    assert_eq!((grace.name.as_str(), grace.account(LINEAR).unwrap().id.as_str()), ("Grace Hopper", "u-grace"));
    assert_eq!(grace.aliases, ["gh"]);
}

#[test]
fn new_people_get_their_own_unused_ids() {
    let hub = hub();
    let mut pulled = page(Vec::new());
    pulled.viewer = None;
    pulled.people = vec![
        person("u-1", "Grace Hopper", "g1@example.test"),
        person("u-2", "Grace Hopper", "g2@example.test"),
        person("u-3", "Operator", "o@example.test"),
    ];
    store(&hub, pulled);
    let ids: Vec<String> = hub.read(crate::people::all).unwrap().into_iter().map(|person| person.id).collect();
    assert_eq!(ids, ["operator", "grace-hopper", "grace-hopper-2", "operator-2"]);
}

#[test]
fn a_deactivated_member_is_kept_inactive_and_a_new_picture_replaces_the_old() {
    let hub = hub();
    let mut pulled = page(Vec::new());
    pulled.viewer = None;
    let mut linus = person("u-linus", "Linus Torvalds", "linus@example.test");
    let root = if cfg!(windows) { "C:" } else { "" };
    let (one, two) = (format!("{root}/pictures/one.img"), format!("{root}/pictures/two.img"));
    linus.avatar = Some(one.clone());
    pulled.people = vec![linus.clone(), person("u-grace", "Grace Hopper", "g@example.test")];
    store(&hub, pulled);
    let found = |hub: &Hub, id: &str| hub.read(crate::people::all).unwrap().into_iter().find(|p| p.id == id).unwrap();
    assert!(found(&hub, "linus-torvalds").active);
    assert_eq!(found(&hub, "linus-torvalds").picture(), Some(std::path::Path::new(&one)));

    // Linear deactivates them and they changed their picture; a person without one keeps theirs.
    linus.active = false;
    linus.avatar = Some(two.clone());
    let mut next = page(Vec::new());
    next.viewer = None;
    next.people = vec![linus, person("u-grace", "Grace Hopper", "g@example.test")];
    store(&hub, next);
    let linus = found(&hub, "linus-torvalds");
    assert!(!linus.active);
    assert_eq!(linus.avatar, Some(two));
    assert!(found(&hub, "grace-hopper").active);
}

/// What a pull says of people alone, from either host.
#[derive(Debug)]
struct Said(Host, Vec<PulledPerson>, Option<PulledPerson>);

impl Action for Said {
    fn name(&self) -> &'static str {
        "test.said"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        store_people(tx, self.0, &self.1, self.2.as_ref()).map(|_| ())
    }
}

#[test]
fn someone_on_both_hosts_reads_the_same_whichever_synced_last() {
    let linus = PulledPerson {
        active: false,
        avatar: Some("/linear/linus.img".into()),
        github: Some(1),
        ..person("u-linus", "Linus Torvalds", "linus@example.test")
    };
    let penguin = PulledPerson {
        login: Some("penguin".into()),
        avatar: Some("/github/linus.png".into()),
        github: Some(1),
        ..person("U_linus", "penguin", "LINUS@example.test")
    };
    let said = [Said(LINEAR, vec![linus], None), Said(Host::Github, vec![penguin], None)];
    for order in [[0, 1, 0, 1], [1, 0, 1, 0], [0, 1, 1, 0], [1, 0, 0, 1]] {
        let hub = hub();
        let seen: Vec<_> = order
            .into_iter()
            .map(|at: usize| {
                hub.apply(&DataActor::App, &said[at]).unwrap();
                let people = hub.read(crate::people::all).unwrap();
                assert_eq!(people.len(), 2, "one person: {people:?}");
                (people[1].name.clone(), people[1].avatar.clone(), people[1].active)
            })
            .collect();
        let settled = ("Linus Torvalds".to_owned(), Some("/linear/linus.img".to_owned()), false);
        assert!(seen[1..].iter().all(|seen| *seen == settled), "{order:?}: {seen:?}");
        // Nothing said that wasn't known writes nothing.
        let again = hub.apply(&DataActor::App, &said[1]).unwrap();
        assert_eq!(again.changes.changes.len(), 0);
    }
}

#[test]
fn a_shared_address_never_joins_two_members_or_an_app_and_a_human() {
    let hub = hub();
    let apply = |host, people: Vec<PulledPerson>| {
        hub.apply(&DataActor::App, &Said(host, people, None)).unwrap();
        hub.read(crate::people::all).unwrap().split_off(1)
    };
    let one = person("u-1", "Sam One", "team@example.test");
    let two = person("u-2", "Sam Two", "team@example.test");
    assert_eq!(apply(LINEAR, vec![one, two]).len(), 2);
    let bot = person("BOT_1", "build", "ann@example.test");
    let mut ann = person("u-3", "Ann", "ann@example.test");
    apply(Host::Github, vec![bot]);
    let people = apply(LINEAR, vec![ann.clone()]);
    assert_eq!(people.len(), 4);
    assert!(people.iter().any(|person| person.id == "build" && person.app && !person.can_be_picked()));
    // A member whose account was closed and made again is the same person, with both.
    let mut sam = person("u-4", "Sam", "sam@example.test");
    sam.active = false;
    ann.active = false;
    assert_eq!(apply(LINEAR, vec![ann, sam]).len(), 5);
    let people = apply(LINEAR, vec![person("u-5", "Sam Once", "SAM@example.test")]);
    let sam = people.iter().find(|person| person.id == "sam").unwrap();
    assert_eq!((people.len(), sam.name.as_str(), sam.active), (5, "Sam Once", true));
    assert_eq!(sam.accounts[&LINEAR].iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["u-5", "u-4"]);
    assert_eq!(sam.aliases, ["sam-once"]);
}

#[test]
fn the_operator_keeps_a_deactivated_account_given_to_them() {
    let hub = hub();
    let mut operator = Person::operator();
    let old = PersonAccount { active: false, ..PersonAccount::new("u-old") };
    operator.accounts.insert(LINEAR, vec![old]);
    hub.apply(&DataActor::App, &Put::people(vec![operator])).unwrap();
    let mut issue = ticket("i-1", "WW-1", "s-todo");
    issue.assignee = Some("u-old".into());
    let mut pulled = page(vec![issue]);
    pulled.people.push(PulledPerson { active: false, ..person("u-old", "Ada (old)", "old@example.test") });
    pulled.viewer.as_mut().unwrap().avatar = Some("/ada.img".into());
    store(&hub, pulled);
    let operator = hub.read(crate::people::all).unwrap().remove(0);
    assert!(operator.has_account(LINEAR, "u-old") && operator.active);
    assert_eq!(operator.account(LINEAR).unwrap().id, "u-ada", "what's sent out is the key's account");
    assert_eq!(operator.avatar.as_deref(), Some("/ada.img"));
    assert!(operator.has_email("ada@example.test") && operator.has_email("old@example.test"));
    assert_eq!(task_of(&hub, "i-1").assignee, Assignee::operator());
}

#[test]
fn an_account_the_user_says_is_theirs_stays_so_until_they_say_it_isnt() {
    use crate::people::by_hand::{PersonAction, Someone};
    use crate::people::matching::Identity;
    let hub = hub();
    let assigned = |id: &str, key: &str, to: &str, updated: i64| PulledTicket {
        assignee: Some(to.into()),
        updated,
        ..ticket(id, key, "s-todo")
    };
    let pull = |tickets: Vec<PulledTicket>| {
        let mut pulled = page(tickets);
        pulled.people.push(PulledPerson { active: false, ..person("u-old", "Ada (old)", "old@example.test") });
        assert_eq!(store(&hub, pulled).effects, []);
    };
    let say = |said: PersonAction| assert_eq!(hub.apply(&DataActor::Operator, &said).unwrap().effects, []);
    let of = |issue: &str| task_of(&hub, issue).assignee;
    let old = Assignee::Person { id: "ada-old".into() };
    let first = || vec![assigned("i-1", "WW-1", "u-old", 2_000), assigned("i-2", "WW-2", "u-ada", 2_000)];
    pull(first());
    assert_eq!((of("i-1"), of("i-2")), (old.clone(), Assignee::operator()));

    say(PersonAction::Same(Someone::Person("operator".into()), Someone::Person("ada-old".into())));
    pull(first());
    // One it gets while they're one, and one that goes from it to the user's own.
    pull(vec![assigned("i-3", "WW-3", "u-old", 3_000)]);
    assert_eq!([of("i-1"), of("i-2"), of("i-3")], [Assignee::operator(), Assignee::operator(), Assignee::operator()]);
    assert_eq!(hub.read(crate::people::all).unwrap().len(), 2, "the user and Grace");
    pull(vec![assigned("i-1", "WW-1", "u-ada", 4_000)]);

    let what = Identity::Account { host: LINEAR, id: "u-old".into() };
    say(PersonAction::NotThem { person: "operator".into(), what });
    let apart = [Assignee::operator(), Assignee::operator(), old];
    assert_eq!([of("i-1"), of("i-2"), of("i-3")], apart, "each has the tickets Linear says are theirs");
    pull(first());
    assert_eq!([of("i-1"), of("i-2"), of("i-3")], apart);
    assert_eq!(hub.read(crate::people::all).unwrap().len(), 3);
}

#[test]
fn only_the_hosts_connector_stores_and_a_disconnected_host_keeps_nothing_new() {
    let hub = hub();
    let pulled = page(vec![ticket("i-1", "WW-1", "s-todo")]);
    let store = HostedAction::store(pulled);
    assert!(hub.apply(&DataActor::App, &store).is_err());
    assert!(hub.apply(&DataActor::Connector { name: "github".into() }, &store).is_err());
    hub.apply(&DataActor::Operator, &ConnectionAction::Disconnect { host: LINEAR }).unwrap();
    hub.apply(&connector(), &store).unwrap();
    assert!(hub.read(|read| task_by_remote(read, LINEAR, "i-1")).unwrap().is_none());
}

#[test]
fn a_refresh_request_is_answered_by_a_read_that_started_after_it() {
    let hub = hub();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let task = task_of(&hub, "i-1");
    // Local tickets have nothing to read again.
    hub.apply(&DataActor::App, &HostedAction::Refresh { task: TaskId(1) }).unwrap();
    assert_eq!(hub.read(requests).unwrap().len(), 0);
    assert!(hub.apply(&connector(), &HostedAction::Refresh { task: task.id }).is_err());
    hub.apply(&DataActor::App, &HostedAction::Refresh { task: task.id }).unwrap();
    let asked = hub.read(requests).unwrap();
    assert_eq!(asked.len(), 1);
    let at = asked[0].at;
    let mut early = Pulled::new(LINEAR);
    early.asked_at = Some(at - 1);
    early.asked = vec!["i-1".into()];
    store(&hub, early);
    assert_eq!(hub.read(requests).unwrap().len(), 1, "a read from before it doesn't answer it");
    let mut late = Pulled::new(LINEAR);
    late.asked_at = Some(at);
    late.asked = vec!["i-1".into()];
    store(&hub, late);
    assert_eq!(hub.read(requests).unwrap().len(), 0);
}

#[test]
fn a_read_answers_the_requests_for_what_it_asked_and_the_rest_of_the_queue_waits() {
    let hub = hub();
    let ids: Vec<String> = (1..=101).map(|n| format!("i-{n:03}")).collect();
    store(&hub, page(ids.iter().zip(1..).map(|(id, n)| ticket(id, &format!("WW-{n}"), "s-todo")).collect()));
    for id in &ids {
        hub.apply(&DataActor::App, &HostedAction::Refresh { task: task_of(&hub, id).id }).unwrap();
    }
    assert_eq!(hub.read(requests).unwrap().len(), 101);
    let at = hub.read(requests).unwrap().iter().map(|request| request.at).max().unwrap();
    // A read of 100 ids (the most a request names) answers 100 requests, not 101.
    let mut read = Pulled::new(LINEAR);
    read.asked_at = Some(at);
    read.asked = ids[..100].to_vec();
    store(&hub, read);
    let left = hub.read(requests).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].task, task_of(&hub, "i-101").id);
}

#[test]
fn a_team_turned_off_is_no_longer_stored_nor_read_by_id() {
    let hub = hub();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let before = task_of(&hub, "i-1");
    // Opened while the team was on: a request is waiting for a read.
    hub.apply(&DataActor::App, &HostedAction::Refresh { task: before.id }).unwrap();
    assert_eq!(hub.read(requests).unwrap().len(), 1);
    disable_team(&hub);
    enable_other_team(&hub);

    // What the running import fetched of the team before it was turned off isn't stored: not
    // a change to a ticket it had, not a new ticket, and not a comment.
    let mut changed = ticket("i-1", "WW-1", "s-todo");
    changed.title = "Edited there".into();
    changed.updated = 3_000;
    let mut new = ticket("i-2", "WW-2", "s-todo");
    new.updated = 3_000;
    let mut other = ticket("i-3", "OPS-1", "s-todo");
    other.team = "team-ops".into();
    let mut pulled = page(vec![changed, new, other]);
    pulled.comments = vec![comment("c-1", "i-1", None, "late")];
    store(&hub, pulled);
    assert_eq!(task_of(&hub, "i-1"), before);
    assert!(hub.read(|read| task_by_remote(read, LINEAR, "i-2")).unwrap().is_none());
    assert!(task_of(&hub, "i-3").remote.is_some_and(|remote| remote.scope.as_deref() == Some("team-ops")));
    assert!(history(&hub, &before).iter().all(|entry| !matches!(entry.change, Change::Comment { .. })));

    // And opening it asks for nothing: no refresh request is made for a team that's off, and one
    // made before is dropped by the next read.
    hub.apply(&DataActor::App, &HostedAction::Refresh { task: before.id }).unwrap();
    let mut read = Pulled::new(LINEAR);
    read.asked_at = Some(i64::MAX);
    store(&hub, read);
    assert_eq!(hub.read(requests).unwrap().len(), 0);
    let task = task_of(&hub, "i-3").id;
    hub.apply(&DataActor::App, &HostedAction::Refresh { task }).unwrap();
    assert_eq!(hub.read(requests).unwrap().len(), 1, "a ticket of a team that's on is asked for");
}

fn enable_other_team(hub: &Hub) {
    let pick = ConnectionAction::SetTeam { host: LINEAR, team: "team-ops".into(), on: true };
    hub.apply(&DataActor::Operator, &pick).unwrap();
}

#[test]
fn the_operator_keeps_the_account_when_the_key_is_switched_to_a_teammates() {
    let hub = hub();
    // Zora was imported as a teammate, with her issue and a comment of hers.
    let mut zora = person("u-zora", "Zora Neale", "zora@example.test");
    zora.name = "Zora".into();
    let mut first = page(vec![{
        let mut mine = ticket("i-1", "WW-1", "s-todo");
        mine.assignee = Some("u-zora".into());
        mine
    }]);
    first.people.push(zora);
    first.comments = vec![comment("c-1", "i-1", Some("u-zora"), "from Zora")];
    store(&hub, first);
    let zora_id = hub.read(crate::people::all).unwrap().into_iter().find(|person| person.name == "Zora").unwrap().id;
    assert_eq!(task_of(&hub, "i-1").assignee, Assignee::Person { id: zora_id.clone() });

    // The key is switched to hers: the viewer is Zora now.
    let mut second = page(vec![{
        let mut mine = ticket("i-2", "WW-2", "s-todo");
        mine.assignee = Some("u-zora".into());
        mine
    }]);
    second.viewer = Some(person("u-zora", "Zora Neale", "zora@example.test"));
    second.people =
        vec![person("u-zora", "Zora Neale", "zora@example.test"), person("u-ada", "Ada", "ada@example.test")];
    second.comments = vec![comment("c-2", "i-2", Some("u-zora"), "new from the account")];
    store(&hub, second);
    let people = hub.read(crate::people::all).unwrap();
    let carrying: Vec<_> = people.iter().filter(|person| person.has_account(LINEAR, "u-zora")).collect();
    assert_eq!(carrying.len(), 1, "an account is one person's: {people:?}");
    assert!(carrying[0].is_operator());
    // The account the key had is Ada's own, with its address: the operator has only the new one.
    assert_eq!(carrying[0].accounts[&LINEAR].len(), 1);
    assert_eq!(carrying[0].emails, ["zora@example.test"]);
    assert!(people.iter().any(|person| !person.is_operator() && person.has_account(LINEAR, "u-ada")));
    // Her own issues, and her new comments, are the operator's.
    assert_eq!(task_of(&hub, "i-2").assignee, Assignee::operator());
    let entry =
        history(&hub, &task_of(&hub, "i-2")).into_iter().find(|entry| matches!(entry.change, Change::Comment { .. }));
    assert_eq!(entry.map(|entry| entry.actor), Some(Actor::Operator));
    // And when the page that follows doesn't name a viewer, the lookup is the same.
    let mut third = page(vec![{
        let mut mine = ticket("i-3", "WW-3", "s-todo");
        mine.assignee = Some("u-zora".into());
        mine
    }]);
    third.viewer = None;
    store(&hub, third);
    assert_eq!(task_of(&hub, "i-3").assignee, Assignee::operator());
}

/// A pulled change never notifies, routes work or starts an agent: those follow a `TaskAction`'s
/// `Applied`, and storing writes only tickets, their history, people and the connection.
#[test]
fn a_pull_of_a_ticket_for_the_operator_or_a_bot_starts_nothing_and_tells_no_one() {
    let allowed = ["task", "task_entry", "person", "connection", "hosted_task_counter", "linear_issue_baseline"];
    let hub = hub();
    let mut mine = ticket("i-1", "WW-1", "s-prog");
    mine.assignee = Some("u-ada".into());
    let mut pulled = page(vec![mine, ticket("i-2", "WW-2", "s-todo")]);
    pulled.comments = vec![comment("c-1", "i-1", Some("u-grace"), "@operator please look")];
    let applied = store(&hub, pulled);
    assert!(applied.effects.is_empty(), "{:?}", applied.effects);
    let wrote = applied.changes.kinds();
    assert!(wrote.iter().all(|kind| allowed.contains(kind)), "{wrote:?}");
    assert_eq!(hub.pending_effects("linear").unwrap().len(), 0);
    let task = task_of(&hub, "i-1");
    assert_eq!(task.assignee, Assignee::operator());
    assert_eq!((task.threads.clone(), task.agent.clone(), task.idle), (TaskThreads::default(), None, false));

    // A ticket a bot has: Linear's assignee wins (the bot is a local delegate, later), and
    // storing it changes the ticket alone.
    let mut bots = task_of(&hub, "i-2");
    bots.assignee = Assignee::Bot { id: "hubie".into() };
    hub.apply(&DataActor::App, &Put::task(bots)).unwrap();
    let mut renamed = ticket("i-2", "WW-2", "s-prog");
    renamed.title = "Changed there".into();
    let applied = store(&hub, page(vec![renamed]));
    assert!(applied.effects.is_empty(), "{:?}", applied.effects);
    assert!(applied.changes.kinds().iter().all(|kind| allowed.contains(kind)));
    let task = task_of(&hub, "i-2");
    assert_eq!((task.threads.clone(), task.agent.clone()), (TaskThreads::default(), None));
}

fn enable_team(hub: &Hub) {
    let pick = ConnectionAction::SetTeam { host: LINEAR, team: "team-ww".into(), on: true };
    hub.apply(&DataActor::Operator, &pick).unwrap();
}

fn edit(hub: &Hub, id: TaskId, edit: crate::Edit) -> ar_data::Applied {
    hub.apply(&DataActor::Operator, &crate::TaskAction::new(crate::Role::Operator, crate::Op::Edit { id, edit }))
        .unwrap()
}

#[test]
fn fields_queue_together_and_conflict_independently_against_the_first_unsent_edit() {
    use ar_data::sync::OverrideNote;

    let hub = hub();
    enable_team(&hub);
    let mut issue = ticket("i-1", "WW-1", "s-todo");
    issue.priority = 0;
    store(&hub, page(vec![issue.clone()]));
    let id = task_of(&hub, "i-1").id;
    let first = edit(
        &hub,
        id,
        crate::Edit {
            title: Some("Local title".into()),
            purpose: Some("Local description".into()),
            priority: Some(Priority::High),
            ..crate::Edit::default()
        },
    );
    let second = edit(&hub, id, crate::Edit { title: Some("Latest title".into()), ..crate::Edit::default() });
    assert_eq!(first.effects.len(), 3);
    assert_eq!(second.effects[0].payload["was"], "Local title");
    assert_eq!(first.effects[2].payload["was"], 0);
    store(&hub, page(vec![issue.clone()]));
    assert_eq!(task_of(&hub, "i-1").title, "Latest title");
    assert_eq!(hub.pending_effects("linear").unwrap().len(), 4);
    issue.updated += 1;
    issue.title = "Linear title".into();
    issue.priority = 3;
    store(&hub, page(vec![issue]));
    let task = task_of(&hub, "i-1");
    assert_eq!(
        (task.title.as_str(), task.purpose.as_str(), task.priority),
        ("Linear title", "Local description", Priority::Normal)
    );
    assert_eq!(hub.pending_effects("linear").unwrap(), vec![first.effects[1].clone()]);
    #[allow(clippy::redundant_closure_for_method_calls)] // the method path isn't general over the reader's lifetime
    let notes = hub.read(|read| read.all::<OverrideNote>()).unwrap();
    assert_eq!(notes.len(), 3);
    assert!(notes.iter().any(|note| note.target.field == "title" && note.local == "Latest title"));
}

#[test]
fn discard_restores_the_original_value_when_two_edits_are_discarded_in_queue_order() {
    use super::linear_edits::LinearEditAction;
    let hub = hub();
    enable_team(&hub);
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let id = task_of(&hub, "i-1").id;
    let first = edit(&hub, id, crate::Edit { title: Some("First edit".into()), ..crate::Edit::default() });
    let last = edit(&hub, id, crate::Edit { title: Some("Last edit".into()), ..crate::Edit::default() });
    let discard = |effect: &ar_data::Effect| {
        hub.apply(&DataActor::Operator, &LinearEditAction::Discard { id: effect.id.clone() }).unwrap();
    };
    discard(&first.effects[0]);
    assert_eq!(task_of(&hub, "i-1").title, "Last edit");
    assert_eq!(hub.pending_effects("linear").unwrap()[0].payload["was"], "Title of WW-1");
    discard(&last.effects[0]);
    assert_eq!(task_of(&hub, "i-1").title, "Title of WW-1");
    assert_eq!(hub.pending_effects("linear").unwrap(), [] as [ar_data::Effect; 0]);
}

#[test]
fn an_explicit_local_status_survives_reference_refresh_and_never_queues() {
    let hub = hub();
    enable_team(&hub);
    let issue = ticket("i-1", "WW-1", "s-todo");
    store(&hub, page(vec![issue.clone()]));
    let id = task_of(&hub, "i-1").id;
    hub.apply(
        &DataActor::Operator,
        &ConnectionAction::SetStateOut { team: "team-ww".into(), status: Status::InDevelopment, state: None },
    )
    .unwrap();
    store(&hub, page(vec![issue.clone()]));
    let action = crate::TaskAction::new(
        crate::Role::Operator,
        crate::Op::SetStatus { id, status: Status::InDevelopment, comment: None },
    );
    assert_eq!(hub.apply(&DataActor::Operator, &action).unwrap().effects, [] as [ar_data::Effect; 0]);
    assert_eq!(action.take().unwrap().0.start, [] as [TaskId; 0]);
    store(&hub, page(vec![issue]));
    assert_eq!(task_of(&hub, "i-1").status, Status::InDevelopment);
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-done")]));
    assert_eq!(task_of(&hub, "i-1").status, Status::Done);
}

/// Moves the hosted ticket `id` (given a repo, which its planner reads) to Planning as its owner does:
/// the effects the move queued, and what the app starts.
fn plan(hub: &Hub, id: TaskId) -> (Vec<ar_data::Effect>, Vec<TaskId>) {
    use crate::{Op, Role, TaskAction};
    let repo = Some(Some(std::path::PathBuf::from("/work/demo")));
    edit(hub, id, crate::Edit { repo, ..crate::Edit::default() });
    let action = TaskAction::new(Role::Operator, Op::SetStatus { id, status: Status::Planning, comment: None });
    let applied = hub.apply(&DataActor::Operator, &action).unwrap();
    (applied.effects, action.take().unwrap().0.plan)
}

#[test]
fn moving_a_hosted_ticket_to_planning_queues_the_teams_first_started_state_without_one_named_for_it() {
    let hub = hub();
    enable_team(&hub);
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let id = task_of(&hub, "i-1").id;
    let (effects, plans) = plan(&hub, id);
    assert_eq!(plans, [id]);
    let sent: Vec<_> = effects.iter().filter(|effect| effect.payload["field"] == "state").collect();
    assert_eq!(sent.len(), 1, "{effects:?}");
    assert_eq!((sent[0].kind.as_str(), &sent[0].payload["value"]), ("issue.update", &serde_json::json!("s-prog")));
    // Linear's state is the one sent, yet the ticket stays in Planning when Linear's next read says the same.
    assert_eq!(task_of(&hub, "i-1").status, Status::Planning);
    let mut issue = ticket("i-1", "WW-1", "s-prog");
    issue.updated = 3_000;
    store(&hub, page(vec![issue]));
    assert_eq!(task_of(&hub, "i-1").status, Status::Planning);
}

#[test]
fn moving_a_hosted_ticket_to_planning_queues_the_teams_planning_state_when_it_has_one() {
    let hub = hub();
    enable_team(&hub);
    let mut pulled = page(vec![ticket("i-1", "WW-1", "s-todo")]);
    pulled.teams[0].states.insert(3, state("s-plan", "Planning", "started"));
    store(&hub, pulled);
    let conn = hub.read(|read| connection(read, LINEAR)).unwrap().unwrap();
    assert_eq!(conn.states["team-ww"].into["s-plan"], Status::Planning);
    let id = task_of(&hub, "i-1").id;
    let (effects, _) = plan(&hub, id);
    let sent: Vec<_> = effects.iter().filter(|effect| effect.payload["field"] == "state").collect();
    assert_eq!(sent.len(), 1, "{effects:?}");
    assert_eq!(sent[0].payload["value"], "s-plan");
}

#[test]
fn bot_and_agent_comments_for_the_operator_are_unprefixed_and_a_lost_ack_does_not_duplicate_a_comment() {
    use super::linear_edits::{CommentCreate, LinearEditAction};
    use crate::{Op, Role, TaskAction, ThreadRef};

    let hub = hub();
    enable_team(&hub);
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let id = task_of(&hub, "i-1").id;
    let roles = [
        Role::Bot { id: "hubie".into() },
        Role::Agent { thread: ThreadRef { id: "test-agent".into(), repo: "/work/demo".into() } },
    ];
    for role in roles {
        let actor = crate::data::actor(&role);
        let post = TaskAction::new(role, Op::CommentForOperator { id, text: "Plain comment".into() });
        let result = hub.apply(&actor, &post).unwrap();
        let effect = &result.effects[0];
        assert_eq!(effect.kind, "comment.create");
        let create: CommentCreate = serde_json::from_value(effect.payload.clone()).unwrap();
        assert_eq!(create.body, "Plain comment");
        let remote_id = create.remote_id(effect);
        assert_eq!(remote_id.get_version_num(), 4);
        let mut pulled = page(Vec::new());
        pulled.comments.push(comment(&remote_id.to_string(), "i-1", Some("u-ada"), "Plain comment"));
        store(&hub, pulled);
        let row = hub.read(|read| read.get::<HistoryEntry>(&create.entry)).unwrap().unwrap();
        assert!(matches!(row.entry.actor, Actor::Agent { .. } | Actor::Bot { .. }));
        // Pulled back, it stays the bot's or agent's and keeps its mark.
        assert!(matches!(row.entry.change, Change::Comment { remote: Some(ref remote), for_operator: true, .. }
            if remote.id.as_deref() == Some(remote_id.to_string().as_str())));
        let change = LinearEditAction::EditComment { task: id, n: row.n, body: "Changed comment".into() };
        let result = hub.apply(&DataActor::Operator, &change).unwrap();
        assert_eq!(result.effects[0].kind, "comment.update");
        assert_eq!(result.effects[0].payload["comment"], remote_id.to_string());
        assert_eq!(result.effects[0].payload["was"], "Plain comment");
    }
    let task = task_of(&hub, "i-1");
    assert_eq!(history(&hub, &task).iter().filter(|entry| matches!(entry.change, Change::Comment { .. })).count(), 2);
}

#[test]
fn bot_and_agent_comments_stay_local_unless_posted_for_the_operator() {
    use crate::{Op, Role, TaskAction, ThreadRef};

    let hub = hub();
    enable_team(&hub);
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let id = task_of(&hub, "i-1").id;
    let agent = Role::Agent { thread: ThreadRef { id: "test-agent".into(), repo: "/work/demo".into() } };
    let say = |role: Role, op: Op| {
        let actor = crate::data::actor(&role);
        hub.apply(&actor, &TaskAction::new(role, op)).unwrap()
    };
    let comment = |text: &str| Op::Comment { id, text: text.into() };
    let for_operator = |text: &str| Op::CommentForOperator { id, text: text.into() };
    let bot = || Role::Bot { id: "hubie".into() };

    // Their own comments queue nothing and carry no link.
    for role in [bot(), agent.clone(), Role::App] {
        let applied = say(role, comment("Local only"));
        assert_eq!(applied.effects.len(), 0);
    }
    // The operator's go, flag or not; the flag isn't stored for them.
    assert_eq!(say(Role::Operator, comment("Mine")).effects[0].kind, "comment.create");
    let own = say(Role::Operator, for_operator("Mine too"));
    assert_eq!(own.effects[0].kind, "comment.create");
    // Asked for, theirs go too, as the operator.
    for role in [bot(), agent] {
        assert_eq!(say(role, for_operator("Post this")).effects[0].kind, "comment.create");
    }
    let task = task_of(&hub, "i-1");
    let rows: Vec<_> = history(&hub, &task)
        .into_iter()
        .filter_map(|entry| match entry.change {
            Change::Comment { text, for_operator, remote, .. } => {
                Some((entry.actor, text, for_operator, remote.is_some()))
            }
            _ => None,
        })
        .collect();
    let flags: Vec<_> = rows.iter().map(|(_, text, flag, _)| (text.as_str(), *flag)).collect();
    assert_eq!(
        flags,
        [
            ("Local only", false),
            ("Local only", false),
            ("Local only", false),
            ("Mine", false),
            ("Mine too", false),
            ("Post this", true),
            ("Post this", true),
        ]
    );
    assert!(matches!(rows[5].0, Actor::Bot { .. }) && matches!(rows[6].0, Actor::Agent { .. }));
    assert!(rows.iter().all(|(_, _, _, linked)| !linked), "nothing is linked before Linear answers");
    assert_eq!(hub.pending_effects("linear").unwrap().len(), 4);
}

#[test]
fn a_comment_without_the_flag_reads_as_local_and_the_flag_is_written_only_when_set() {
    let mut json = serde_json::to_value(Change::Comment {
        text: "Hi".into(),
        remote: None,
        for_operator: true,
        private: false,
        reply_to: None,
    })
    .unwrap();
    assert_eq!(json["for_operator"], true);
    json.as_object_mut().unwrap().remove("for_operator");
    let old: Change = serde_json::from_value(json).unwrap();
    assert_eq!(
        old,
        Change::Comment { text: "Hi".into(), remote: None, for_operator: false, private: false, reply_to: None }
    );
    let plain = serde_json::to_string(&old).unwrap();
    assert!(!plain.contains("for_operator"), "{plain}");
    let marked = serde_json::to_string(&Change::Comment {
        text: "Hi".into(),
        remote: None,
        for_operator: true,
        private: false,
        reply_to: None,
    })
    .unwrap();
    assert!(marked.contains("\"for_operator\":true"), "{marked}");
}

#[test]
fn hosted_edits_refuse_disconnected_teams() {
    use crate::tasks::{AgentChange, Edit, Op};
    use crate::{AgentSpec, Role, TaskAction};
    let hub = hub();
    store(&hub, page(vec![ticket("i-1", "WW-1", "s-todo")]));
    let id = task_of(&hub, "i-1").id;
    disable_team(&hub);
    let run = |op| hub.apply(&DataActor::Operator, &TaskAction::new(Role::Operator, op));
    let rename = Op::Edit { id, edit: Edit { title: Some("Edited".into()), ..Edit::default() } };
    assert!(run(rename.clone()).is_err());
    let claude = AgentSpec { kind: ar_agents::AgentKind::Claude, model: None, effort: None };
    assert!(run(Op::Assign { id, assignee: None, agent: AgentChange::Set(Some(claude)) }).is_ok());
    enable_team(&hub);
    assert!(run(rename).is_ok());
    // A bot is handed the ticket here.
    crate::participants::store_bot(&hub, "hubie", "Hubie");
    assert!(
        run(Op::Assign { id, assignee: Some(Assignee::Bot { id: "hubie".into() }), agent: AgentChange::Keep }).is_ok()
    );
}

mod create;
mod documents;
mod github_push;
mod labels;
mod milestones;
mod private_comments;
mod projects;
mod publish;
mod relations;
mod replies;
mod triage;

/// Drops the records of images, as texts stored before there were any have none.
#[derive(Debug)]
struct Forget(Vec<String>);

impl Action for Forget {
    fn name(&self) -> &'static str {
        "test.forget"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.0.iter().for_each(|url| tx.delete::<files::HostedFile>(url));
        Ok(())
    }
}

#[test]
fn a_pull_marks_the_images_of_open_items_and_stored_texts_are_scanned_once() {
    use crate::hosted::files::{HostedFileAction, HostedFiles};
    use crate::hosted::images;
    let url = |n: u8| format!("https://uploads.linear.app/w/{n}");
    let hub = hub();
    let mut open = ticket("iss-1", "WW-1", "s-prog");
    open.description = format!("![a]({})", url(1));
    let mut done = ticket("iss-2", "WW-2", "s-done");
    done.description = format!("![b]({})", url(2));
    let mut pulled = page(vec![open, done]);
    pulled.comments = vec![
        comment("c-1", "iss-1", None, &format!("<img src=\"{}\">", url(3))),
        comment("c-2", "iss-2", None, &format!("![d]({})", url(4))),
    ];
    store(&hub, pulled);
    let wanted = |hub: &Hub| {
        let files = hub.read(HostedFiles::read).unwrap();
        (1..=4).filter(|n| files.get(&url(*n)).is_some_and(|file| file.fetch.is_some())).collect::<Vec<_>>()
    };
    assert_eq!(wanted(&hub), [1, 3]);

    // What was stored before is found by the scan, of open items only.
    hub.apply(&DataActor::App, &Forget(vec![url(1), url(3)])).unwrap();
    let texts = hub.read(images::open_texts).unwrap();
    let scan = HostedFileAction::Want { host: LINEAR, texts };
    hub.apply(&DataActor::Connector { name: "linear-images".into() }, &scan).unwrap();
    assert_eq!(wanted(&hub), [1, 3]);
}

#[test]
fn a_teammates_github_key_makes_them_the_operator_unless_they_are_two_members() {
    let github = |id: &str, login: &str, number| PulledPerson {
        login: Some(login.into()),
        github: Some(number),
        email: None,
        ..person(id, login, "")
    };
    let people = |hub: &Hub| hub.read(crate::people::all).unwrap();
    // Zora is known from GitHub by a node id; the key's own account comes with its number for one.
    let hub = hub();
    let apply = |hub: &Hub, said: Said| hub.apply(&DataActor::App, &said).unwrap();
    let ada = github("1", "ada", 1);
    apply(&hub, Said(Host::Github, vec![github("U_zora", "zora", 2)], Some(ada.clone())));
    assert_eq!(people(&hub).len(), 2);
    apply(&hub, Said(Host::Github, vec![github("U_ada", "ada", 1)], Some(github("2", "zora", 2))));
    let now = people(&hub);
    assert_eq!((now.len(), now[0].aliases.as_slice()), (2, ["zora".to_owned()].as_slice()));
    assert!(now[0].has_account(Host::Github, "U_zora") && now[1].has_account(Host::Github, "U_ada"));

    // With a Linear account of her own beside the operator's, she isn't them: only the account moves.
    let hub = Hub::in_memory().unwrap();
    let zora = PulledPerson { github: Some(2), ..person("u-zora", "Zora", "zora@example.test") };
    apply(&hub, Said(LINEAR, vec![zora], Some(person("u-ada", "Ada", "ada@example.test"))));
    apply(&hub, Said(Host::Github, vec![github("U_zora", "zora", 2)], Some(ada)));
    assert_eq!(people(&hub).len(), 2);
    apply(&hub, Said(Host::Github, Vec::new(), Some(github("2", "zora", 2))));
    let now = people(&hub);
    assert_eq!((now.len(), now[1].name.as_str()), (2, "Zora"));
    assert!(now[0].has_account(Host::Github, "2") && now[1].account(Host::Github).is_none());
    assert!(now[0].has_account(LINEAR, "u-ada") && now[1].has_account(LINEAR, "u-zora"));
}
