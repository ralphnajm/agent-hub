//! What a Linear ticket has with others and with people, sent to Linear and read back: blocked-by
//! relations between two Linear tickets, and the people who watch it (Linear's subscribers).
//!
//! Each membership is a boolean, queued as its own field edit (`blocked_by:<blocker>` and
//! `watcher:<person>`), so a pull can tell what is still waiting to go out. Whatever Linear can't
//! hold stays here: a relation with a local ticket, a watcher without a Linear account, a bot.

use ar_data::sync::RemoteField;
use ar_data::{Reader, Refused, Tx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::github_edits::sent_to_host;
use super::linear_edits::{LINEAR, decode, linear_account, linear_accounts, require_connection};
use crate::Tasks;
use crate::connection::Connection;
use crate::data::invalid;
use crate::history::{Change, Entry};
use crate::model::{OPERATOR, Party, Task, TaskId};
use crate::remote::Host;

/// A blocked-by relation added or removed: `blocker` blocks the ticket `task`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationEdit {
    /// The blocked ticket.
    pub task: TaskId,
    /// Its id in Linear.
    pub issue: String,
    pub blocker: TaskId,
    /// The blocker's id in Linear.
    pub blocker_issue: String,
    /// Whether it blocks it now.
    pub value: bool,
    pub was: bool,
    /// A unique namespace for the relation's id, so two devices don't collide.
    pub namespace: uuid::Uuid,
}

impl RelationEdit {
    /// The relation's id when created: derived from the effect, so a second send is a duplicate
    /// Linear names. Linear requires the v4 format.
    pub fn remote_id(&self, effect: &ar_data::Effect) -> uuid::Uuid {
        let hash = uuid::Uuid::new_v5(&self.namespace, effect.id.as_bytes());
        uuid::Builder::from_random_bytes(*hash.as_bytes()).into_uuid()
    }

    pub(super) fn target(&self) -> RemoteField {
        relation_target(self.task, self.blocker)
    }
}

/// A person who started or stopped watching a ticket, as a subscriber of its issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriberEdit {
    pub task: TaskId,
    pub issue: String,
    /// The person here.
    pub person: String,
    /// Their account in Linear.
    pub account: String,
    pub value: bool,
    pub was: bool,
}

impl SubscriberEdit {
    pub(super) fn target(&self) -> RemoteField {
        watcher_target(self.task, &self.person)
    }
}

fn relation_target(task: TaskId, blocker: TaskId) -> RemoteField {
    RemoteField::new::<Task>(task.key(), format!("blocked_by:{}", blocker.key()))
}

fn watcher_target(task: TaskId, person: &str) -> RemoteField {
    RemoteField::new::<Task>(task.key(), format!("watcher:{person}"))
}

/// Whether `task` is a Linear ticket of `connection` that Linear knows (it has an id there).
fn in_linear<'a>(task: &'a Task, connection: &str) -> Option<&'a str> {
    task.remote
        .as_ref()
        .filter(|remote| remote.host == Host::Linear && remote.connection == connection)
        .and_then(|remote| remote.id.as_deref())
}

fn issue_of(task: &Task) -> Option<(&str, &str)> {
    let remote = task.remote.as_ref().filter(|remote| remote.host == Host::Linear)?;
    Some((remote.id.as_deref()?, remote.connection.as_str()))
}

/// The people who watch `task` (not the bots).
fn people(task: &Task) -> BTreeSet<&str> {
    task.watchers
        .iter()
        .filter_map(|party| match party {
            Party::Person { id } => Some(id.as_str()),
            Party::Bot { .. } => None,
        })
        .collect()
}

/// Queues what changed from `before` (none: a new ticket) to `task` in its blockers and the
/// people watching it, and in what it blocks when that is a Linear ticket's.
pub(crate) fn queue(tx: &mut Tx<'_>, before: Option<&Task>, task: &Task, tasks: &Tasks) -> Result<(), Refused> {
    let Some((issue, connection)) = issue_of(task) else { return Ok(()) };
    let (issue, connection) = (issue.to_owned(), connection.to_owned());
    let was: BTreeSet<TaskId> = before.map_or_else(BTreeSet::new, |task| task.blocked_by.iter().copied().collect());
    let now: BTreeSet<TaskId> = task.blocked_by.iter().copied().collect();
    for (blocker, value) in now
        .difference(&was)
        .map(|blocker| (*blocker, true))
        .chain(was.difference(&now).map(|blocker| (*blocker, false)))
    {
        let Some(other) = tasks.get_including_deleted(blocker) else { continue };
        let Some(blocker_issue) = in_linear(other, &connection) else { continue };
        queue_relation(tx, task, &issue, other, blocker_issue, value)?;
    }
    // Linear subscribes whoever makes an issue (the operator, with their key) by itself.
    let before_people = before.map_or_else(BTreeSet::new, people);
    let now_people: BTreeSet<&str> =
        people(task).into_iter().filter(|person| before.is_some() || *person != OPERATOR).collect();
    for (person, value) in now_people
        .difference(&before_people)
        .map(|person| (*person, true))
        .chain(before_people.difference(&now_people).map(|person| (*person, false)))
    {
        if person == OPERATOR {
            // That they watch it here only isn't Linear's to know, nor that they stop.
            let here = if value { Some(task) } else { before }.filter(|task| task.watches_here);
            if here.is_some_and(|_| value) || here.is_some() && !watches_there(&tx.read(), task)? {
                continue;
            }
        }
        queue_subscriber(tx, task, &issue, person, value)?;
    }
    Ok(())
}

/// Whether Linear knows that the operator watches `task`, though a pull hasn't said so: it has whoever comments on
/// an issue there, or makes one, watch it by itself.
fn watches_there(read: &Reader<'_>, task: &Task) -> Result<bool, Refused> {
    let unseen = task.remote.as_ref().is_some_and(|remote| remote.remote_updated.is_none());
    let wrote_there = |entry: &Entry| match &entry.change {
        Change::Comment { private: false, for_operator, .. } => sent_to_host(&entry.actor, *for_operator),
        _ => false,
    };
    Ok(unseen || crate::data::history(read, task.id).map_err(invalid)?.iter().any(wrote_there))
}

fn queue_relation(
    tx: &mut Tx<'_>,
    task: &Task,
    issue: &str,
    blocker: &Task,
    blocker_issue: &str,
    value: bool,
) -> Result<(), Refused> {
    require_connection(&tx.read(), task)?;
    let target = relation_target(task.id, blocker.id);
    let edits = tx.unsent_field_edits(LINEAR, &target).map_err(invalid)?;
    let was = match edits.last() {
        Some(last) => last.value == json!(true),
        // What Linear has: the relation was there when it was here before the change.
        None => !value,
    };
    if was == value {
        return Ok(());
    }
    let edit = RelationEdit {
        task: task.id,
        issue: issue.to_owned(),
        blocker: blocker.id,
        blocker_issue: blocker_issue.to_owned(),
        value,
        was,
        namespace: uuid::Uuid::new_v4(),
    };
    let kind = if value { "relation.create" } else { "relation.delete" };
    tx.sync_field_effect(LINEAR, kind, json!(edit), target, json!(value));
    Ok(())
}

fn queue_subscriber(tx: &mut Tx<'_>, task: &Task, issue: &str, person: &str, value: bool) -> Result<(), Refused> {
    // Linear subscribes an issue's assignee by itself: the operator hearing of their own ticket
    // (as when a bot works it for them) says nothing new.
    if value && person == OPERATOR && task.assignee.is_operator() {
        return Ok(());
    }
    let mut accounts = linear_accounts(&tx.read(), person).map_err(invalid)?;
    if accounts.is_empty() {
        return Ok(());
    }
    require_connection(&tx.read(), task)?;
    let target = watcher_target(task.id, person);
    let edits = tx.unsent_field_edits(LINEAR, &target).map_err(invalid)?;
    let was = match edits.last() {
        Some(last) => last.value == json!(true),
        None => !value,
    };
    if was == value {
        return Ok(());
    }
    let kind = if value { "issue.subscribe" } else { "issue.unsubscribe" };
    if value {
        accounts.truncate(1);
    }
    // Any of their accounts may be the one that watches it there: they all stop.
    for account in accounts {
        let edit =
            SubscriberEdit { task: task.id, issue: issue.to_owned(), person: person.to_owned(), account, value, was };
        tx.sync_field_effect(LINEAR, kind, json!(edit), target.clone(), json!(value));
    }
    Ok(())
}

/// The effects that are about `task` as a blocker, to drop when it stays local.
pub(super) fn blocks(row: &ar_data::sync::Unsent, task: TaskId) -> bool {
    row.effect.kind.starts_with("relation.")
        && serde_json::from_value::<TaskId>(row.effect.payload["blocker"].clone()).ok() == Some(task)
}

/// Memberships Linear didn't give and the ticket still has, then Linear's, with what waits in
/// the outbox taking the place of Linear's word on each pair.
pub(super) fn merged_blockers(
    read: &Reader<'_>,
    conn: &Connection,
    task: TaskId,
    current: &[TaskId],
    pulled: Vec<TaskId>,
) -> Result<Vec<TaskId>, Refused> {
    let mut merged: Vec<TaskId> = Vec::new();
    for blocker in current {
        let synced = read
            .get::<Task>(&blocker.key())
            .map_err(invalid)?
            .is_some_and(|other| in_linear(&other, &conn.id).is_some());
        if !synced && !merged.contains(blocker) {
            merged.push(*blocker);
        }
    }
    for blocker in pulled {
        if !merged.contains(&blocker) {
            merged.push(blocker);
        }
    }
    // What waits to go out is the ticket's own word: the last edit of each pair.
    let mut pending: Vec<(TaskId, bool)> = Vec::new();
    for row in read.unsent(LINEAR).map_err(invalid)? {
        if !row.effect.kind.starts_with("relation.") {
            continue;
        }
        let edit: RelationEdit = decode(row.effect.payload)?;
        if edit.task == task {
            pending.retain(|(blocker, _)| *blocker != edit.blocker);
            pending.push((edit.blocker, edit.value));
        }
    }
    for (blocker, value) in pending {
        if value {
            if !merged.contains(&blocker) {
                merged.push(blocker);
            }
        } else {
            merged.retain(|other| *other != blocker);
        }
    }
    Ok(merged)
}

/// Sets who watches `task` after a pull: bots, people without a Linear account and the operator when they
/// watch it here only stay, then Linear's `subscribers`, with what waits in the outbox as the last word on each.
pub(super) fn merge_watchers(read: &Reader<'_>, task: &mut Task, subscribers: Vec<Party>) -> Result<(), Refused> {
    let mut pending: Vec<(Party, bool)> = Vec::new();
    for row in read.unsent(LINEAR).map_err(invalid)? {
        if !matches!(row.effect.kind.as_str(), "issue.subscribe" | "issue.unsubscribe") {
            continue;
        }
        let edit: SubscriberEdit = decode(row.effect.payload)?;
        if edit.task == task.id {
            let party = Party::Person { id: edit.person };
            pending.retain(|(person, _)| *person != party);
            pending.push((party, edit.value));
        }
    }
    let operator = Party::operator();
    // Once Linear has them watch it too, it's Linear's word. One it's still to be told to drop isn't.
    let dropping = pending.iter().any(|(person, value)| *person == operator && !value);
    task.watches_here &= dropping || !subscribers.contains(&operator);
    let mut merged: Vec<Party> = Vec::new();
    for party in &task.watchers {
        let local = match party {
            Party::Bot { .. } => true,
            Party::Person { id } => {
                task.watches_here && party.is_operator() || linear_account(read, id).map_err(invalid)?.is_none()
            }
        };
        if local && !merged.contains(party) {
            merged.push(party.clone());
        }
    }
    for party in subscribers {
        if !merged.contains(&party) {
            merged.push(party);
        }
    }
    for (party, value) in pending {
        if !value {
            merged.retain(|other| *other != party || task.watches_here && party.is_operator());
        } else if !merged.contains(&party) {
            merged.push(party);
        }
    }
    task.watchers = merged;
    Ok(())
}

/// Puts back a discarded edit's membership on the ticket. Returns whether it changed.
pub(super) fn restore(task: &mut Task, kind: &str, payload: &Value) -> Result<(), Refused> {
    if kind.starts_with("relation.") {
        let edit: RelationEdit = decode(payload.clone())?;
        task.blocked_by.retain(|blocker| *blocker != edit.blocker);
        if edit.was {
            task.blocked_by.push(edit.blocker);
        }
    } else {
        let edit: SubscriberEdit = decode(payload.clone())?;
        let party = Party::Person { id: edit.person };
        task.watchers.retain(|other| *other != party);
        if edit.was {
            task.watchers.push(party);
        }
    }
    Ok(())
}

/// The field a discarded or superseded edit of `kind` is about.
pub(super) fn target_of(kind: &str, payload: &Value) -> Result<RemoteField, Refused> {
    if kind.starts_with("relation.") {
        Ok(decode::<RelationEdit>(payload.clone())?.target())
    } else {
        Ok(decode::<SubscriberEdit>(payload.clone())?.target())
    }
}
