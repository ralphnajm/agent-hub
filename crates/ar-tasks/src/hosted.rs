//! What a host's connector pulled, and how it's stored: the neutral side of
//! Linear (and later GitHub), written once. A provider crate turns its JSON
//! into [`Pulled`] and returns [`HostedAction::Store`]; the rules that matter
//! (how a state maps to a status, who an assignee is, which row an id is) live
//! here and are tested without a network.
//!
//! Storing is an upsert by the item's `remote.id`, so a page pulled twice
//! changes nothing. It writes the rows directly, never through [`TaskAction`]:
//! a pulled change must not route work, start an agent or tell anyone. History
//! entries are the host's (`Actor::Host`), or its person's.
//!
//! [`TaskAction`]: crate::TaskAction

mod documents;
pub mod files;
pub mod github_edits;
pub mod images;
pub mod linear_documents;
pub mod linear_edits;
pub mod linear_projects;
pub mod linear_relations;
mod projects;
pub use documents::{document_by_remote, open_document_ids};
pub mod publish;
pub use projects::{open_milestone_ids, open_project_ids, project_by_remote};
pub mod pull_requests;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use ar_data::{Action, Actor as DataActor, Entity, Error, Reader, Refused, Tx};

use crate::connection::{Connection, ProjectStatusDef, WorkflowState, connection};
use crate::data::{HistoryEntry, append_history, invalid};
use crate::history::{Change, Entry, Field, ReplyTo};
use crate::keys::next_hosted_task;
use crate::labels::{Label, LabelId};
use crate::milestones;
use crate::model::{Actor, Assignee, Party, Priority, RemoteState, Status, Task, TaskId, TaskThreads};
use crate::people::{Person, PersonAccount, is_app_account, join};
use crate::remote::{Host, Remote, RemoteId};

pub(crate) use linear_edits::issues_held_by;
use linear_edits::{IssueBaseline, IssueField, apply_comment_body, apply_issue_field, pending_comment_entries};

/// A workspace's team and its workflow states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledTeam {
    pub id: String,
    /// In Linear's order.
    pub states: Vec<WorkflowState>,
}

/// A person of the host, as a pull saw them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledPerson {
    /// Their account id there.
    pub id: String,
    pub name: String,
    /// Their handle: Linear's display name.
    pub login: Option<String>,
    pub email: Option<String>,
    /// A file of their picture the connector kept, when it fetched one.
    pub avatar: Option<String>,
    pub url: Option<String>,
    /// False for a member the host has deactivated.
    pub active: bool,
    /// An app's or bot's account, not a human's.
    pub app: bool,
    /// The number of their GitHub account: on GitHub their own, on Linear the one linked to it.
    pub github: Option<u64>,
}

/// An issue, as a pull saw it. Others are named by their remote ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledTicket {
    pub id: String,
    /// `WW-9514`.
    pub key: String,
    pub url: Option<String>,
    /// The team's id.
    pub team: String,
    pub title: String,
    pub description: String,
    pub state: Option<WorkflowState>,
    /// Account ids.
    pub assignee: Option<String>,
    pub creator: Option<String>,
    pub subscribers: Vec<String>,
    /// Linear's: 1 urgent, 2 high, 3 normal, 4 low, 0 none.
    pub priority: u8,
    pub parent: Option<String>,
    /// The issues that block it.
    pub blocked_by: Vec<String>,
    /// The identifiers it had before it moved teams.
    pub previous_keys: Vec<String>,
    /// The project it's in (its remote id).
    pub project: Option<String>,
    /// The milestone of that project it's in (its remote id).
    pub milestone: Option<String>,
    /// Its estimate, a whole number.
    pub estimate: Option<u32>,
    /// Its labels (their remote ids).
    pub labels: Vec<String>,
    /// Unix seconds.
    pub created: i64,
    pub updated: i64,
    /// Archived or trashed there.
    pub archived: bool,
}

/// A project's milestone, as a pull saw it.
#[derive(Debug, Clone, PartialEq)]
pub struct PulledMilestone {
    pub id: String,
    /// The project's remote id.
    pub project: String,
    pub name: String,
    pub description: String,
    /// `2027-01-15`.
    pub target: Option<String>,
    pub sort_order: f64,
    /// Unix seconds.
    pub created: i64,
    pub updated: i64,
    /// Archived there.
    pub archived: bool,
}

// The sort order is a number from JSON, never NaN.
impl Eq for PulledMilestone {}

/// A label of a team or of the whole workspace, as a pull saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledLabel {
    pub id: String,
    pub name: String,
    /// `#eb5757`.
    pub color: String,
    /// Its team's id; none for one of the workspace.
    pub team: Option<String>,
    /// Archived or retired there.
    pub archived: bool,
}

/// A project's status, as a pull saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledProjectStatus {
    pub id: String,
    /// Linear's type: `started`.
    pub kind: String,
}

/// A project, as a pull saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledProject {
    pub id: String,
    pub name: String,
    /// Its Markdown content, or the short summary when it has none.
    pub description: String,
    pub url: Option<String>,
    pub status: Option<PulledProjectStatus>,
    /// An account id.
    pub lead: Option<String>,
    /// `2027-01-15`.
    pub start: Option<String>,
    pub target: Option<String>,
    /// A team it's in, for the scope it's stored with.
    pub team: Option<String>,
    /// Unix seconds.
    pub created: i64,
    pub updated: i64,
    /// Archived or in the trash there.
    pub archived: bool,
}

/// A project's written update, as a pull saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledProjectUpdate {
    pub id: String,
    /// The project's remote id.
    pub project: String,
    pub url: Option<String>,
    /// An account id.
    pub author: Option<String>,
    pub body: String,
    pub health: crate::Health,
    pub created: i64,
    /// When it was edited, if it has been.
    pub edited: Option<i64>,
    pub updated: i64,
    pub archived: bool,
}

/// A document, as a pull saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledDocument {
    pub id: String,
    pub url: Option<String>,
    pub title: String,
    /// Its text (Markdown).
    pub content: String,
    /// The project it's in (its remote id); none for one of a team, an initiative or an issue.
    pub project: Option<String>,
    /// Account ids.
    pub creator: Option<String>,
    pub updated_by: Option<String>,
    /// Unix seconds.
    pub created: i64,
    pub updated: i64,
    /// Archived or in the trash there.
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledComment {
    pub id: String,
    /// The issue's remote id.
    pub issue: String,
    pub url: Option<String>,
    /// An account id.
    pub author: Option<String>,
    pub body: String,
    /// The comment it replies to (its remote id): the first of its thread.
    pub parent: Option<String>,
    pub created: i64,
}

/// One page of what a host said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pulled {
    pub host: Host,
    pub teams: Vec<PulledTeam>,
    pub people: Vec<PulledPerson>,
    /// The account the token is: the operator's.
    pub viewer: Option<PulledPerson>,
    pub tickets: Vec<PulledTicket>,
    pub comments: Vec<PulledComment>,
    pub projects: Vec<PulledProject>,
    pub project_updates: Vec<PulledProjectUpdate>,
    pub milestones: Vec<PulledMilestone>,
    pub documents: Vec<PulledDocument>,
    /// Every label of the workspace, when the page read them all.
    pub labels: Option<Vec<PulledLabel>>,
    /// The workspace's project statuses, when the page read them.
    pub project_statuses: Vec<ProjectStatusDef>,
    /// Remote ids of projects the host no longer returns: archived here, never deleted.
    pub missing_projects: Vec<String>,
    /// Remote ids of milestones the host no longer returns: archived here, never deleted.
    pub missing_milestones: Vec<String>,
    /// Remote ids of documents the host no longer returns: archived here, never deleted.
    pub missing_documents: Vec<String>,
    /// Remote ids of issues the host no longer returns: archived here, never deleted.
    pub missing: Vec<String>,
    /// When the read that found it started (Unix seconds): refresh requests asked before it are answered.
    pub asked_at: Option<i64>,
    /// The remote ids that read asked for: only the refresh requests for these are answered by it.
    pub asked: Vec<String>,
    /// It's part of an import, not of following what changes: none of it is news to the automations.
    pub backfill: bool,
}

impl Pulled {
    /// A page that says nothing yet.
    pub fn new(host: Host) -> Self {
        Self {
            host,
            teams: Vec::new(),
            people: Vec::new(),
            viewer: None,
            tickets: Vec::new(),
            comments: Vec::new(),
            projects: Vec::new(),
            project_updates: Vec::new(),
            milestones: Vec::new(),
            documents: Vec::new(),
            labels: None,
            project_statuses: Vec::new(),
            missing_projects: Vec::new(),
            missing_milestones: Vec::new(),
            missing_documents: Vec::new(),
            missing: Vec::new(),
            asked_at: None,
            asked: Vec::new(),
            backfill: false,
        }
    }

    /// The page as part of an import ([`Self::backfill`]).
    #[must_use]
    pub fn imported(self) -> Self {
        Self { backfill: true, ..self }
    }
}

/// A hosted ticket to read again, until a pull has (opened on screen, or asked for).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRefreshRequest {
    pub task: TaskId,
    /// Unix seconds; a read that started before it doesn't answer it.
    pub at: i64,
}

impl Entity for HostRefreshRequest {
    const KIND: &'static str = "host_refresh_request";
    fn id(&self) -> String {
        self.task.key()
    }
}

/// The refresh requests not answered yet.
pub fn requests(read: &Reader<'_>) -> Result<Vec<HostRefreshRequest>, Error> {
    read.all()
}

/// The ticket that is issue `id` of `host`, by the index on remote ids.
pub fn task_by_remote(read: &Reader<'_>, host: Host, id: &str) -> Result<Option<Task>, Error> {
    let found = read.filter::<Task>(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.remote.id') = ?3",
        &[&host.key(), &id],
    )?;
    Ok(found.into_iter().next())
}

/// The open hosted tickets of `host`, as `(row, remote id)`.
pub fn open_remote_ids(read: &Reader<'_>, host: Host) -> Result<Vec<(TaskId, String)>, Error> {
    let found = read.filter::<Task>(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.deleted') IS NOT 1",
        &[&host.key()],
    )?;
    // A ticket made here that Linear hasn't answered yet has no key: it isn't missing there.
    Ok(found
        .into_iter()
        .filter_map(|task| {
            task.remote.filter(|remote| remote.key.is_some()).and_then(|remote| Some((task.id, remote.id?)))
        })
        .collect())
}

/// The ids of the open hosted tickets of `host` whose scope (a Linear team) is in `scopes`.
pub fn open_remote_ids_in(read: &Reader<'_>, host: Host, scopes: &BTreeSet<String>) -> Result<Vec<String>, Error> {
    let found = read.filter::<Task>(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.deleted') IS NOT 1",
        &[&host.key()],
    )?;
    let in_scope = |remote: &Remote| remote.scope.as_ref().is_some_and(|scope| scopes.contains(scope));
    Ok(found
        .into_iter()
        .filter_map(|task| task.remote.filter(in_scope).filter(|remote| remote.key.is_some())?.id)
        .collect())
}

/// Changes a connector makes from what its host said, and the asks to read again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedAction {
    /// Upsert one page (its connector alone); made with [`HostedAction::store`].
    Store(Box<Pulled>),
    /// Upsert pull requests as reviews.
    StoreReviews(Box<pull_requests::PulledPullRequests>),
    /// Ask for hosted ticket `task` to be read again now (the user, or the app).
    Refresh { task: TaskId },
}

impl HostedAction {
    pub fn store(pulled: Pulled) -> Self {
        Self::Store(Box::new(pulled))
    }
}

impl Action for HostedAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Store(_) => "hosted.store",
            Self::StoreReviews(_) => "hosted.store_reviews",
            Self::Refresh { .. } => "hosted.refresh",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        match self {
            Self::StoreReviews(pulled) => pull_requests::store(tx, pulled),
            Self::Store(pulled) => {
                let host = pulled.host;
                let connector = matches!(tx.actor(), DataActor::Connector { name } if name == host.key());
                if !connector {
                    return Err(Refused::NotAllowed(format!("Only the {host} connector stores what {host} said")));
                }
                store(tx, host, pulled)
            }
            Self::Refresh { task } => {
                if !matches!(tx.actor(), DataActor::Operator | DataActor::App) {
                    return Err(Refused::NotAllowed("Only the app asks for a ticket to be read again".into()));
                }
                let found = tx.read().get::<Task>(&task.key()).map_err(invalid)?;
                let Some(remote) = found.and_then(|task| task.remote) else { return Ok(()) };
                // A ticket of a team that's turned off isn't read any more.
                if !synced_scope(&tx.read(), remote.host, remote.scope.as_deref()).map_err(invalid)? {
                    return Ok(());
                }
                tx.put(&HostRefreshRequest { task: *task, at: tx.now() });
                Ok(())
            }
        }
    }
}

/// Whether what `host` has in `scope` (a Linear team's id) is synced: Linear's teams are
/// chosen, one turned off stops being pulled, by its running import or by id.
fn synced_scope(read: &Reader<'_>, host: Host, scope: Option<&str>) -> Result<bool, Error> {
    if host != Host::Linear {
        return Ok(true);
    }
    let Some(conn) = connection(read, host)?.filter(|conn| conn.on) else { return Ok(false) };
    Ok(scope.is_some_and(|team| conn.scope.teams.contains(team)))
}

fn store(tx: &mut Tx<'_>, host: Host, pulled: &Pulled) -> Result<(), Refused> {
    // Disconnected (or never connected): what a late read found isn't wanted.
    let Some(mut conn) = connection(&tx.read(), host).map_err(invalid)?.filter(|conn| conn.on) else {
        return Ok(());
    };
    if pulled.backfill {
        tx.unobserved();
    }
    let before = conn.clone();
    learn_states(&mut conn, pulled);
    if !pulled.project_statuses.is_empty() {
        conn.project_statuses.clone_from(&pulled.project_statuses);
    }
    if conn != before {
        tx.put(&conn);
    }
    let people = store_people(tx, host, &pulled.people, pulled.viewer.as_ref())?;
    if let Some(labels) = &pulled.labels {
        store_labels(tx, host, &conn, labels)?;
    }
    // What a page asked before its team was turned off is not stored.
    let tickets: Vec<&PulledTicket> = pulled
        .tickets
        .iter()
        .filter(|ticket| host != Host::Linear || conn.scope.teams.contains(&ticket.team))
        .collect();
    // Projects first: a ticket can only be put in one that's stored.
    let projects = projects::store(tx, host, &conn, &people, pulled)?;
    let mut ids = BTreeMap::new();
    for ticket in &tickets {
        let id = match task_by_remote(&tx.read(), host, &ticket.id).map_err(invalid)? {
            Some(task) => task.id,
            None => next_hosted_task(tx).map_err(invalid)?,
        };
        ids.insert(ticket.id.clone(), id);
    }
    for ticket in &tickets {
        store_ticket(tx, host, &conn, &people, &ids, &projects, ticket)?;
    }
    store_comments(tx, host, &conn, &people, &ids, pulled)?;
    projects::store_updates(tx, host, &people, &projects, pulled)?;
    projects::store_milestones(tx, host, &conn, &projects, pulled)?;
    documents::store(tx, host, &conn, &people, &projects, pulled)?;
    for id in &pulled.missing {
        archive(tx, host, id)?;
    }
    if let Some(asked_at) = pulled.asked_at {
        for request in requests(&tx.read()).map_err(invalid)? {
            if request.at <= asked_at && answered(tx, host, pulled, &request)? {
                tx.delete::<HostRefreshRequest>(&request.task.key());
            }
        }
    }
    Ok(())
}

/// Whether the read `pulled` answers `request`: it asked for that ticket, or nothing will (the
/// ticket is gone, another host's, or of a team that's turned off). The rest of the queue waits.
fn answered(tx: &Tx<'_>, host: Host, pulled: &Pulled, request: &HostRefreshRequest) -> Result<bool, Refused> {
    let found = tx.read().get::<Task>(&request.task.key()).map_err(invalid)?;
    let Some(remote) = found.and_then(|task| task.remote) else { return Ok(true) };
    if remote.host != host {
        return Ok(false);
    }
    if remote.id.as_ref().is_some_and(|id| pulled.asked.contains(id)) {
        return Ok(true);
    }
    Ok(!synced_scope(&tx.read(), host, remote.scope.as_deref()).map_err(invalid)?)
}

/// The teams' states, from the reference data and from the states issues were in.
fn learn_states(conn: &mut Connection, pulled: &Pulled) {
    for team in &pulled.teams {
        conn.states.entry(team.id.clone()).or_default().merge(team.states.clone());
    }
    // A state an issue is in that the team's list doesn't have yet (new since the last
    // reference pull): it joins the list, after the others.
    for ticket in &pulled.tickets {
        let Some(state) = &ticket.state else { continue };
        let map = conn.states.entry(ticket.team.clone()).or_default();
        if map.state(&state.id).is_none() {
            let mut states = map.states.clone();
            states.push(state.clone());
            map.merge(states);
        }
    }
}

/// The workspace's labels as `pulled` lists them: one gone from the list is archived, so the
/// tickets that have it go on naming it.
fn store_labels(tx: &mut Tx<'_>, host: Host, conn: &Connection, pulled: &[PulledLabel]) -> Result<(), Refused> {
    let stored = tx.read().all::<Label>().map_err(invalid)?;
    let ids: BTreeSet<&str> = pulled.iter().map(|label| label.id.as_str()).collect();
    for found in pulled {
        let id = LabelId(found.id.clone());
        let label = Label {
            id: id.clone(),
            name: found.name.clone(),
            color: found.color.clone(),
            archived: found.archived,
            remote: Some(Remote {
                id: Some(found.id.clone()),
                scope: found.team.clone(),
                ..Remote::new(host, &conn.id)
            }),
        };
        if stored.iter().find(|label| label.id == id) != Some(&label) {
            tx.put(&label);
        }
    }
    for label in stored {
        let gone = label.remote.as_ref().is_some_and(|remote| remote.host == host && remote.connection == conn.id)
            && !ids.contains(label.id.0.as_str());
        if gone && !label.archived {
            tx.put(&Label { archived: true, ..label });
        }
    }
    Ok(())
}

/// Our people by the ids of their accounts on `host`.
type People = BTreeMap<String, String>;

/// Stores what `host` says of people: each account is updated on whoever has it, and they're
/// settled from all their accounts ([`Person::settle`]), so it doesn't matter which host spoke last.
/// Someone new is a person of their own until what's known says who they are ([`join::run`]).
fn store_people(
    tx: &mut Tx<'_>,
    host: Host,
    people: &[PulledPerson],
    viewer: Option<&PulledPerson>,
) -> Result<People, Refused> {
    let before = tx.read().all::<Person>().map_err(invalid)?;
    let mut stored = before.clone();
    let mut taken: BTreeSet<String> =
        stored.iter().flat_map(|person| std::iter::once(&person.id).chain(&person.aliases)).cloned().collect();
    taken.insert(crate::model::OPERATOR.to_owned());

    // The viewer is the operator.
    if let Some(viewer) = viewer {
        let at = stored.iter().position(Person::is_operator).unwrap_or_else(|| {
            stored.push(Person::operator());
            stored.len() - 1
        });
        let operator = &mut stored[at];
        // The key was switched: the account it was before is somebody else's again, with its
        // address. One the host deactivated can't be anyone's key, so it was given to them.
        if !operator.has_account(host, &viewer.id) {
            let accounts = operator.accounts.entry(host).or_default();
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(accounts).into_iter().partition(|a| a.active);
            *accounts = kept;
            for email in gone.into_iter().filter_map(|account| account.email) {
                operator.emails.retain(|mine| !mine.eq_ignore_ascii_case(&email));
            }
        }
        operator.learn(host, account_of(host, viewer));
    }
    for found in people.iter().filter(|found| viewer.is_none_or(|viewer| viewer.id != found.id)) {
        let account = account_of(host, found);
        if let Some(person) = stored.iter_mut().find(|person| person.has_account(host, &found.id)) {
            person.learn(host, account);
        } else {
            let mut person = Person::new(unique_id(&found.name, &mut taken), found.name.clone());
            person.learn(host, account);
            stored.push(person);
        }
    }
    let changed: Vec<&Person> = stored.iter().filter(|person| !before.contains(person)).collect();
    if !changed.is_empty() {
        for person in changed {
            tx.put(person);
        }
        if join::run(tx)? {
            stored = tx.read().all::<Person>().map_err(invalid)?;
        }
        if let Some(viewer) = viewer {
            release_account(tx, host, viewer, &mut stored);
        }
    }
    // The operator last, so an account someone else is still stored with is the operator's.
    let mut people = People::new();
    stored.sort_by_key(Person::is_operator);
    for person in &stored {
        for account in person.accounts.get(&host).into_iter().flatten() {
            people.insert(account.id.clone(), person.id.clone());
        }
    }
    Ok(people)
}

/// An account is one person's: a teammate imported earlier who has the viewer's, and couldn't be
/// joined with the operator as they have another account in use where the operator does, keeps the
/// rest.
fn release_account(tx: &mut Tx<'_>, host: Host, viewer: &PulledPerson, stored: &mut [Person]) {
    for person in stored.iter_mut().filter(|person| !person.is_operator()) {
        let Some(accounts) = person.accounts.get_mut(&host) else { continue };
        let had = accounts.len();
        accounts.retain(|account| {
            account.id != viewer.id
                && !(host == Host::Github && viewer.github.is_some() && account.github == viewer.github)
        });
        if accounts.len() != had {
            person.settle();
            tx.put(person);
        }
    }
}

fn account_of(host: Host, person: &PulledPerson) -> PersonAccount {
    let (login, email) = (person.login.clone(), person.email.clone().filter(|email| !email.is_empty()));
    // GitHub's people without a name go by their login, which is no name.
    let name = Some(person.name.clone())
        .filter(|name| !name.is_empty() && (host != Host::Github || Some(name) != login.as_ref()));
    PersonAccount {
        app: person.app || is_app_account(host, &person.id, login.as_deref(), email.as_deref()),
        id: person.id.clone(),
        login,
        url: person.url.clone(),
        name,
        email,
        avatar: person.avatar.clone(),
        active: person.active,
        github: person.github,
    }
}

/// An id for a new person from their name (`ada-lovelace`), not one in use.
pub(crate) fn unique_id(name: &str, taken: &mut BTreeSet<String>) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let base = if slug.is_empty() { "user" } else { slug };
    let mut id = base.to_owned();
    let mut n = 1;
    while !taken.insert(id.clone()) {
        n += 1;
        id = format!("{base}-{n}");
    }
    id
}

fn priority_of(linear: u8) -> Priority {
    match linear {
        1 => Priority::Urgent,
        2 => Priority::High,
        4 => Priority::Low,
        _ => Priority::Normal,
    }
}

fn person_actor(people: &People, account: Option<&String>) -> Option<Actor> {
    let id = people.get(account?)?;
    Some(if id == crate::model::OPERATOR { Actor::Operator } else { Actor::Person { id: id.clone() } })
}

fn host_entry(host: Host, at: i64, change: Change) -> Entry {
    Entry { at, actor: Actor::Host { host }, change }
}

fn store_ticket(
    tx: &mut Tx<'_>,
    host: Host,
    conn: &Connection,
    people: &People,
    ids: &BTreeMap<String, TaskId>,
    projects: &projects::Stored,
    ticket: &PulledTicket,
) -> Result<(), Refused> {
    let id = ids[&ticket.id];
    let existing = tx.read().get::<Task>(&id.key()).map_err(invalid)?;
    // A read older than what's stored (pages pulled out of order, a lookup that was slow) is stale.
    let had = existing.as_ref().and_then(|task| task.remote.as_ref()).and_then(|remote| remote.remote_updated);
    if had.is_some_and(|had| had > ticket.updated) {
        return Ok(());
    }
    let resolve = |remote: &str| -> Result<Option<TaskId>, Refused> {
        if let Some(id) = ids.get(remote) {
            return Ok(Some(*id));
        }
        Ok(task_by_remote(&tx.read(), host, remote).map_err(invalid)?.map(|task| task.id))
    };

    // The state as the team's map has it; a state it doesn't know leaves the status where it is.
    let map = conn.states.get(&ticket.team);
    let mapped = ticket.state.as_ref().and_then(|state| map?.into.get(&state.id).copied());
    let remote_state = ticket.state.as_ref().map(RemoteState::from);
    let moved_there = existing.as_ref().is_none_or(|task| {
        task.remote_state.as_ref().map(|state| &state.id) != remote_state.as_ref().map(|state| &state.id)
    });
    let status = match (&existing, mapped) {
        // Still in the state it was in: what was set here since (Blocked, In review) stands.
        (Some(task), _) if !moved_there => task.status,
        (_, Some(status)) => status,
        (Some(task), None) => task.status,
        (None, None) => Status::Backlog,
    };

    let assignee = match person_actor(people, ticket.assignee.as_ref()) {
        Some(Actor::Operator) => Assignee::operator(),
        Some(Actor::Person { id }) => Assignee::Person { id },
        _ => Assignee::Unassigned,
    };
    let subscribers: Vec<Party> = ticket
        .subscribers
        .iter()
        .filter_map(|account| people.get(account))
        .map(|id| Party::Person { id: id.clone() })
        .collect();
    let parent = ticket.parent.as_deref().map(&resolve).transpose()?.flatten();
    let mut blocked_by = Vec::new();
    for blocker in &ticket.blocked_by {
        if let Some(blocker) = resolve(blocker)?
            && !blocked_by.contains(&blocker)
        {
            blocked_by.push(blocker);
        }
    }
    let creator = person_actor(people, ticket.creator.as_ref()).unwrap_or(Actor::Host { host });
    // The project, if it's one stored here; one that isn't synced is no project.
    let project = match &ticket.project {
        Some(remote) => projects::find(&tx.read(), host, projects, remote)?,
        None => None,
    };
    // Linear's word on it only counts when it changed: a ticket put in a project of another host
    // (or a local one) keeps it, as that isn't sent.
    let project_changed = match IssueBaseline::project_of(&tx.read(), id)? {
        Some(last) if existing.is_some() && host == Host::Linear => last != ticket.project,
        _ => true,
    };
    // The milestone, if it's one stored here (one that comes later is set when it does).
    let milestone = match &ticket.milestone {
        Some(remote) => milestones::by_remote(&tx.read(), host, remote).map_err(invalid)?,
        None => None,
    };
    let milestone_changed = match IssueBaseline::milestone_of(&tx.read(), id)? {
        Some(last) if existing.is_some() && host == Host::Linear => last != ticket.milestone,
        _ => true,
    };

    let mut task = existing.clone().unwrap_or_else(|| new_task(id, creator, ticket));
    let mut accepts = |field| {
        if host == Host::Linear && existing.is_some() { apply_issue_field(tx, id, ticket, field) } else { Ok(true) }
    };
    if accepts(IssueField::Title)? {
        task.title.clone_from(&ticket.title);
    }
    if accepts(IssueField::Description)? {
        task.purpose.clone_from(&ticket.description);
    }
    if accepts(IssueField::State)? {
        let before = task.status;
        task.status = status;
        // Put back in Triage there, it's to be decided on again.
        if moved_there && ticket.state.as_ref().is_some_and(WorkflowState::is_triage) {
            task.triaged = false;
        }
        if status != before && (before == Status::Blocked || !status.is_open()) {
            task.asked.clear();
            task.answered.clear();
            task.unblocks_to = None;
        }
    }
    task.remote_state = remote_state;
    if accepts(IssueField::Priority)? {
        task.priority = priority_of(ticket.priority);
    }
    if accepts(IssueField::Assignee)? {
        task.assignee = assignee;
    }
    if accepts(IssueField::Parent)? {
        task.parent = parent;
    }
    if project_changed && accepts(IssueField::Project)? {
        task.project = project;
    }
    if milestone_changed && accepts(IssueField::Milestone)? {
        task.milestone = milestone.map(|milestone| milestone.id);
    }
    if accepts(IssueField::Estimate)? {
        task.estimate = ticket.estimate;
    }
    if accepts(IssueField::Labels)? {
        task.labels = merged_labels(&task.labels, &ticket.labels);
    }
    if accepts(IssueField::Archived)? {
        task.deleted = ticket.archived;
    }
    // A milestone belongs to the ticket's project.
    if let Some(kept) = task.milestone
        && milestones::milestone(&tx.read(), kept)
            .map_err(invalid)?
            .is_none_or(|found| Some(found.project) != task.project)
    {
        task.milestone = None;
    }
    if host == Host::Linear {
        IssueBaseline::store(tx, id, ticket)?;
    }
    if host == Host::Linear {
        // What Linear can't hold stays (a relation with a local ticket, a bot, a person without an
        // account there), and what waits to be sent is the ticket's own word.
        linear_relations::merge_watchers(&tx.read(), &mut task, subscribers)?;
        task.blocked_by = linear_relations::merged_blockers(&tx.read(), conn, id, &task.blocked_by, blocked_by)?;
    } else {
        // The people who watch there; the bots that watch here stay.
        task.watchers.retain(|party| !matches!(party, Party::Person { .. }));
        task.watchers.extend(subscribers);
        task.blocked_by = blocked_by;
    }
    for key in &ticket.previous_keys {
        if *key != ticket.key && !task.aliases.contains(key) {
            task.aliases.push(key.clone());
        }
    }
    task.updated = task.updated.max(ticket.updated);
    let synced = existing.as_ref().and_then(|task| task.remote.as_ref()).and_then(|remote| remote.synced);
    task.remote = Some(Remote {
        host,
        connection: conn.id.clone(),
        id: Some(ticket.id.clone()),
        key: Some(ticket.key.clone()),
        url: ticket.url.clone(),
        scope: Some(ticket.team.clone()),
        remote_updated: Some(ticket.updated),
        synced,
    });
    if task.is_open() {
        images::want(tx, [task.purpose.as_str()])?;
    }
    // Nothing is written when nothing changed, so a page pulled again wakes no one.
    if existing.as_ref() == Some(&task) {
        return Ok(());
    }
    if let Some(remote) = task.remote.as_mut() {
        remote.synced = Some(tx.now());
    }

    let entries = match &existing {
        None => vec![Entry { at: ticket.created, actor: task.created_by.clone(), change: Change::Created }],
        Some(old) => changes(host, old, &task),
    };
    tx.put(&task);
    append_history(tx, id, &entries)
}

/// The labels `had` with the host's word on its own: the ones made here stay, and the order
/// holds while the host's set does.
fn merged_labels(had: &[LabelId], pulled: &[String]) -> Vec<LabelId> {
    let mut labels: Vec<LabelId> =
        had.iter().filter(|label| label.is_local() || pulled.contains(&label.0)).cloned().collect();
    for id in pulled {
        let id = LabelId(id.clone());
        if !labels.contains(&id) {
            labels.push(id);
        }
    }
    labels
}

fn new_task(id: TaskId, created_by: Actor, ticket: &PulledTicket) -> Task {
    Task {
        id,
        title: String::new(),
        purpose: String::new(),
        repo: None,
        project: None,
        milestone: None,
        estimate: None,
        labels: Vec::new(),
        assignee: Assignee::Unassigned,
        delegate: None,
        agent: None,
        strongest: false,
        ran: None,
        status: Status::Backlog,
        priority: Priority::Normal,
        created_by,
        watchers: Vec::new(),
        watches_here: false,
        watching_threads: Vec::new(),
        parent: None,
        blocked_by: Vec::new(),
        asked: Vec::new(),
        unblocks_to: None,
        answered: Vec::new(),
        threads: TaskThreads::default(),
        remote: None,
        aliases: Vec::new(),
        remote_state: None,
        triaged: false,
        files: Vec::new(),
        documents: Vec::new(),
        outcome: None,
        idle: false,
        created: ticket.created,
        updated: ticket.updated,
        deleted: false,
        deletion_batch: None,
    }
}

/// What the host changed of `old`, as history entries by the host.
fn changes(host: Host, old: &Task, new: &Task) -> Vec<Entry> {
    let at = new.remote.as_ref().and_then(|remote| remote.remote_updated).unwrap_or(new.updated);
    let mut entries = Vec::new();
    let mut set = |field: Field, from: Value, to: Value| {
        if from != to {
            entries.push(host_entry(host, at, Change::Set { field, from, to }));
        }
    };
    set(Field::Title, json!(old.title), json!(new.title));
    set(Field::Purpose, json!(old.purpose), json!(new.purpose));
    set(Field::Priority, json!(old.priority), json!(new.priority));
    set(Field::Assignee, json!(old.assignee), json!(new.assignee));
    set(Field::Parent, json!(old.parent), json!(new.parent));
    set(Field::Project, json!(old.project), json!(new.project));
    set(Field::Milestone, json!(old.milestone), json!(new.milestone));
    set(Field::Estimate, json!(old.estimate), json!(new.estimate));
    set(Field::Labels, json!(old.labels), json!(new.labels));
    set(Field::BlockedBy, json!(old.blocked_by), json!(new.blocked_by));
    if old.status != new.status {
        entries.push(host_entry(host, at, Change::Status { from: old.status, to: new.status, cause: None }));
    }
    if old.deleted != new.deleted {
        entries.push(host_entry(host, at, if new.deleted { Change::Deleted } else { Change::Restored }));
    }
    entries
}

fn store_comments(
    tx: &mut Tx<'_>,
    host: Host,
    conn: &Connection,
    people: &People,
    ids: &BTreeMap<String, TaskId>,
    pulled: &Pulled,
) -> Result<(), Refused> {
    if pulled.comments.is_empty() {
        return Ok(());
    }
    let pending = if host == Host::Linear { pending_comment_entries(tx)? } else { BTreeMap::new() };
    let mut by_issue: BTreeMap<&str, Vec<&PulledComment>> = BTreeMap::new();
    for comment in &pulled.comments {
        by_issue.entry(comment.issue.as_str()).or_default().push(comment);
    }
    for (issue, mut comments) in by_issue {
        // A page comes in any order: a reply goes after what it answers.
        comments.sort_by_key(|comment| comment.created);
        let task = match ids.get(issue) {
            Some(id) => Some(*id),
            None => task_by_remote(&tx.read(), host, issue).map_err(invalid)?.map(|task| task.id),
        };
        let Some(task) = task else { continue };
        if host == Host::Linear {
            let scope = tx.read().get::<Task>(&task.key()).map_err(invalid)?.and_then(|task| task.remote?.scope);
            if !scope.is_some_and(|team| conn.scope.teams.contains(&team)) {
                continue;
            }
        }
        let key = task.key();
        let comments_of_issue = comments.clone();
        let kept: Vec<HistoryEntry> =
            tx.read().filter("json_extract(body, '$.task') = ?2", &[&key]).map_err(invalid)?;
        let mut fresh = Vec::new();
        for comment in comments {
            let known = kept.iter().find(|entry| {
                matches!(&entry.entry.change, Change::Comment { remote: Some(remote), .. }
                    if remote.id.as_deref() == Some(comment.id.as_str()))
                    || pending.get(&comment.id).is_some_and(|id| *id == entry.id())
            });
            if let Some(entry) = known {
                let accept = host != Host::Linear || apply_comment_body(tx, entry, &comment.body)?;
                let mut edited = entry.clone();
                if let Change::Comment { text, remote, reply_to, .. } = &mut edited.entry.change {
                    if accept {
                        text.clone_from(&comment.body);
                    }
                    *remote = Some(RemoteId { id: Some(comment.id.clone()), url: comment.url.clone() });
                    // One stored before replies were read.
                    if reply_to.is_none() {
                        *reply_to = comment.parent.clone().map(ReplyTo::Remote);
                    }
                }
                if edited != *entry {
                    tx.put(&edited);
                }
                continue;
            }
            let actor = person_actor(people, comment.author.as_ref()).unwrap_or(Actor::Host { host });
            fresh.push(Entry {
                at: comment.created,
                actor,
                change: Change::Comment {
                    text: comment.body.clone(),
                    remote: Some(RemoteId { id: Some(comment.id.clone()), url: comment.url.clone() }),
                    for_operator: false,
                    private: false,
                    reply_to: comment.parent.clone().map(ReplyTo::Remote),
                },
            });
        }
        append_history(tx, task, &fresh)?;
        crate::replies::settle(tx, task, &pending)?;
        if tx.read().get::<Task>(&key).map_err(invalid)?.is_some_and(|task| task.is_open()) {
            images::want(tx, comments_of_issue.iter().map(|comment| comment.body.as_str()))?;
        }
    }
    Ok(())
}

/// A ticket the host no longer returns: archived here, with a history entry.
fn archive(tx: &mut Tx<'_>, host: Host, remote_id: &str) -> Result<(), Refused> {
    let Some(mut task) = task_by_remote(&tx.read(), host, remote_id).map_err(invalid)?.filter(|task| !task.deleted)
    else {
        return Ok(());
    };
    task.deleted = true;
    let entry = host_entry(host, tx.now(), Change::Deleted);
    tx.put(&task);
    append_history(tx, task.id, &[entry])
}

#[cfg(test)]
mod tests;
