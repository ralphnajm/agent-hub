//! Storing the projects and project updates a host's pull found (Linear's): an upsert by
//! `remote.id`, written directly (never through a `ProjectAction`: a pulled change tells no one).
//! A field with a change here that wasn't sent yet follows the same rule as a ticket's: Linear's
//! word replaces it only when Linear changed the field since the edit was made.

use std::collections::BTreeMap;

use ar_data::{Reader, Refused, Tx};
use jiff::civil::Date;

use crate::connection::Connection;
use crate::data::{append_history, invalid};
use crate::history::{Change, Entry, Field};
use crate::milestones::{self, ProjectMilestone};
use crate::model::Party;
use crate::project_updates::{self, ProjectUpdate};
use crate::projects::{self, Project, ProjectId, ProjectStatus};
use crate::remote::{Host, Remote, RemoteId};

use super::linear_edits::{IssueBaseline, IssueField, LINEAR};
use super::linear_projects::{
    ProjectBaseline, ProjectField, UpdateField, apply_project_field, apply_update_field, archive_unsent, status_of_kind,
};
use super::{People, Pulled, PulledMilestone, PulledProject, PulledProjectUpdate, person_actor};

/// The projects of a page by their remote ids.
pub(super) type Stored = BTreeMap<String, ProjectId>;

/// The project that is `id` of `host`, by the index on remote ids.
pub fn project_by_remote(read: &Reader<'_>, host: Host, id: &str) -> Result<Option<Project>, ar_data::Error> {
    let found = read.filter::<Project>(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.remote.id') = ?3",
        &[&host.key(), &id],
    )?;
    Ok(found.into_iter().next())
}

/// The remote ids of the projects of `host` that are open and made there (not waiting to be).
pub fn open_project_ids(read: &Reader<'_>, host: Host) -> Result<Vec<String>, ar_data::Error> {
    let found = read.filter::<Project>(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.archived') IS NOT 1",
        &[&host.key()],
    )?;
    Ok(found
        .into_iter()
        .filter_map(|project| project.remote.filter(|remote| remote.remote_updated.is_some())?.id)
        .collect())
}

/// The remote ids of the milestones, not removed, of the projects that are `projects` (remote ids) of `host`.
pub fn open_milestone_ids(read: &Reader<'_>, host: Host, projects: &[String]) -> Result<Vec<String>, ar_data::Error> {
    let mut found = Vec::new();
    for remote in projects {
        let Some(project) = project_by_remote(read, host, remote)? else { continue };
        found.extend(milestones::milestones(read, project.id)?.into_iter().filter_map(|m| m.remote?.id));
    }
    Ok(found)
}

/// The project a remote id names: one of this page, or one stored before.
pub(super) fn find(read: &Reader<'_>, host: Host, page: &Stored, remote: &str) -> Result<Option<ProjectId>, Refused> {
    if let Some(id) = page.get(remote) {
        return Ok(Some(*id));
    }
    Ok(project_by_remote(read, host, remote).map_err(invalid)?.map(|project| project.id))
}

fn date(text: Option<&String>) -> Option<Date> {
    text.and_then(|text| text.parse().ok())
}

fn lead(people: &People, account: Option<&String>) -> Option<Party> {
    match person_actor(people, account)? {
        crate::model::Actor::Operator => Some(Party::operator()),
        crate::model::Actor::Person { id } => Some(Party::Person { id }),
        _ => None,
    }
}

pub(super) fn store(
    tx: &mut Tx<'_>,
    host: Host,
    conn: &Connection,
    people: &People,
    pulled: &Pulled,
) -> Result<Stored, Refused> {
    let mut stored = Stored::new();
    if host != Host::Linear {
        return Ok(stored);
    }
    for found in &pulled.projects {
        if let Some(id) = store_project(tx, host, conn, people, found)? {
            stored.insert(found.id.clone(), id);
        }
    }
    for remote in &pulled.missing_projects {
        let Some(mut project) = project_by_remote(&tx.read(), host, remote).map_err(invalid)?.filter(|p| !p.archived)
        else {
            continue;
        };
        project.archived = true;
        project.updated = tx.now();
        tx.put(&project);
    }
    Ok(stored)
}

fn store_project(
    tx: &mut Tx<'_>,
    host: Host,
    conn: &Connection,
    people: &People,
    found: &PulledProject,
) -> Result<Option<ProjectId>, Refused> {
    let existing = project_by_remote(&tx.read(), host, &found.id).map_err(invalid)?;
    let had = existing.as_ref().and_then(|project| project.remote.as_ref()).and_then(|remote| remote.remote_updated);
    // A read older than what's stored (pages out of order, a slow lookup) is stale.
    if had.is_some_and(|had| had > found.updated) {
        return Ok(existing.map(|project| project.id));
    }
    let id = match &existing {
        Some(project) => project.id,
        None => projects::next_id(tx)?,
    };
    let mut project = existing.clone().unwrap_or_else(|| Project {
        id,
        name: String::new(),
        description: String::new(),
        lead: None,
        status: ProjectStatus::Backlog,
        start: None,
        target: None,
        created: found.created,
        updated: found.updated,
        archived: false,
        remote: None,
    });
    let accepts = |tx: &mut Tx<'_>, field| {
        if existing.is_some() { apply_project_field(tx, id, found, field) } else { Ok(true) }
    };
    if accepts(tx, ProjectField::Name)? {
        project.name.clone_from(&found.name);
    }
    if accepts(tx, ProjectField::Description)? {
        project.description.clone_from(&found.description);
    }
    if accepts(tx, ProjectField::Status)? {
        let status = found
            .status
            .as_ref()
            .and_then(|status| conn.project_status_of(&status.id).or_else(|| status_of_kind(&status.kind)));
        // A status it has no counterpart for leaves the project's where it is.
        if let Some(status) = status {
            project.status = status;
        }
    }
    if accepts(tx, ProjectField::Lead)? {
        let pulled = lead(people, found.lead.as_ref());
        // A bot leads here as the operator, who is the lead there: that stays the bot.
        let keeps_bot =
            matches!(&project.lead, Some(Party::Bot { .. })) && pulled.as_ref().is_some_and(Party::is_operator);
        if !keeps_bot {
            project.lead = pulled;
        }
    }
    if accepts(tx, ProjectField::Start)? {
        project.start = date(found.start.as_ref());
    }
    if accepts(tx, ProjectField::Target)? {
        project.target = date(found.target.as_ref());
    }
    if accepts(tx, ProjectField::Archived)? {
        project.archived = found.archived;
    }
    ProjectBaseline::store(tx, id, found)?;
    project.updated = project.updated.max(found.updated);
    let synced = existing.as_ref().and_then(|project| project.remote.as_ref()).and_then(|remote| remote.synced);
    project.remote = Some(Remote {
        host,
        connection: conn.id.clone(),
        id: Some(found.id.clone()),
        key: None,
        url: found.url.clone(),
        scope: found.team.clone(),
        remote_updated: Some(found.updated),
        synced,
    });
    if !project.archived && !project.status.is_closed() {
        super::images::want(tx, [project.description.as_str()])?;
    }
    // Nothing is written when nothing changed, so a page pulled again wakes no one.
    if existing.as_ref() == Some(&project) {
        return Ok(Some(id));
    }
    if let Some(remote) = project.remote.as_mut() {
        remote.synced = Some(tx.now());
    }
    tx.put(&project);
    crate::documents::name_hosted_folder(tx, id, &project.name)?;
    Ok(Some(id))
}

fn update_by_remote(read: &Reader<'_>, id: &str) -> Result<Option<ProjectUpdate>, Refused> {
    let found = read.filter::<ProjectUpdate>("json_extract(body, '$.remote.id') = ?2", &[&id]).map_err(invalid)?;
    Ok(found.into_iter().next())
}

pub(super) fn store_updates(
    tx: &mut Tx<'_>,
    host: Host,
    people: &People,
    page: &Stored,
    pulled: &Pulled,
) -> Result<(), Refused> {
    if host != Host::Linear {
        return Ok(());
    }
    for found in &pulled.project_updates {
        let Some(project) = find(&tx.read(), host, page, &found.project)? else { continue };
        store_update(tx, people, project, found)?;
    }
    Ok(())
}

fn author(people: &People, account: Option<&String>) -> Party {
    lead(people, account).unwrap_or_else(Party::operator)
}

fn store_update(
    tx: &mut Tx<'_>,
    people: &People,
    project: ProjectId,
    found: &PulledProjectUpdate,
) -> Result<(), Refused> {
    let remote = RemoteId { id: Some(found.id.clone()), url: found.url.clone() };
    let open = tx.read().get::<Project>(&project.key()).map_err(invalid)?;
    if !found.archived && open.is_some_and(|project| !project.archived && !project.status.is_closed()) {
        super::images::want(tx, [found.body.as_str()])?;
    }
    let Some(existing) = update_by_remote(&tx.read(), &found.id)? else {
        let id = project_updates::next_id(tx)?;
        tx.put(&ProjectUpdate {
            id,
            project,
            author: author(people, found.author.as_ref()),
            body: found.body.clone(),
            health: found.health,
            created: found.created,
            edited: found.edited,
            deleted: found.archived.then_some(found.updated),
            remote: Some(remote),
        });
        return Ok(());
    };
    let mut update = existing.clone();
    if apply_update_field(tx, update.id, UpdateField::Body, &UpdateField::Body.pulled(&found.body, found.health))? {
        update.body.clone_from(&found.body);
    }
    if apply_update_field(tx, update.id, UpdateField::Health, &UpdateField::Health.pulled(&found.body, found.health))? {
        update.health = found.health;
    }
    update.edited = found.edited.or(update.edited);
    // A delete or restore still waiting here is the user's word until it's sent.
    if !archive_unsent(&tx.read(), update.id)? {
        update.deleted = match (found.archived, update.deleted) {
            (true, None) => Some(found.updated),
            (true, kept) => kept,
            (false, _) => None,
        };
    }
    update.remote = Some(remote);
    if update != existing {
        tx.put(&update);
    }
    Ok(())
}

/// Stores the milestones a page found, each found by its remote id. One whose project isn't
/// stored is skipped: it comes again with its next change or the archive pass. A milestone
/// stored for the first time is set on the tickets Linear last said are in it that have none
/// yet (those imported before it), unless a milestone change of theirs is waiting to be sent.
pub(super) fn store_milestones(
    tx: &mut Tx<'_>,
    host: Host,
    conn: &Connection,
    page: &Stored,
    pulled: &Pulled,
) -> Result<(), Refused> {
    if host != Host::Linear {
        return Ok(());
    }
    for found in &pulled.milestones {
        let Some(project) = find(&tx.read(), host, page, &found.project)? else { continue };
        store_milestone(tx, host, conn, project, found)?;
    }
    for remote in &pulled.missing_milestones {
        let Some(mut milestone) =
            milestones::by_remote(&tx.read(), host, remote).map_err(invalid)?.filter(|found| !found.archived)
        else {
            continue;
        };
        milestone.archived = true;
        milestone.updated = tx.now();
        tx.put(&milestone);
        milestones::clear_from_tickets(tx, milestone.id, &crate::Actor::Host { host }, true)?;
    }
    Ok(())
}

fn store_milestone(
    tx: &mut Tx<'_>,
    host: Host,
    conn: &Connection,
    project: ProjectId,
    found: &PulledMilestone,
) -> Result<(), Refused> {
    let existing = milestones::by_remote(&tx.read(), host, &found.id).map_err(invalid)?;
    let had = existing.as_ref().and_then(|milestone| milestone.remote.as_ref()).and_then(|r| r.remote_updated);
    if had.is_some_and(|had| had > found.updated) {
        return Ok(());
    }
    let id = match &existing {
        Some(milestone) => milestone.id,
        None => milestones::new_id(tx)?,
    };
    let synced = existing.as_ref().and_then(|milestone| milestone.remote.as_ref()).and_then(|remote| remote.synced);
    let mut milestone = ProjectMilestone {
        id,
        project,
        name: found.name.clone(),
        description: found.description.clone(),
        target: date(found.target.as_ref()),
        sort_order: found.sort_order,
        created: found.created,
        updated: found.updated,
        archived: found.archived,
        remote: Some(Remote {
            host,
            connection: conn.id.clone(),
            id: Some(found.id.clone()),
            key: None,
            url: None,
            scope: None,
            remote_updated: Some(found.updated),
            synced,
        }),
    };
    if let Some(old) = &existing {
        milestone.created = old.created;
    }
    if existing.as_ref() != Some(&milestone) {
        if let Some(remote) = milestone.remote.as_mut() {
            remote.synced = Some(tx.now());
        }
        tx.put(&milestone);
    }
    if found.archived {
        if existing.as_ref().is_none_or(|old| !old.archived) {
            milestones::clear_from_tickets(tx, id, &crate::Actor::Host { host }, true)?;
        }
        return Ok(());
    }
    if existing.is_none() {
        backfill(tx, host, &milestone, &found.id)?;
    }
    Ok(())
}

/// Puts a milestone stored just now on the tickets in it that were imported before it.
fn backfill(tx: &mut Tx<'_>, host: Host, milestone: &ProjectMilestone, remote: &str) -> Result<(), Refused> {
    for task in IssueBaseline::in_milestone(&tx.read(), remote)? {
        let Some(mut ticket) = tx.read().get::<crate::Task>(&task.key()).map_err(invalid)? else { continue };
        let waiting = !tx.unsent_field_edits(LINEAR, &IssueField::Milestone.target(task)).map_err(invalid)?.is_empty();
        if ticket.milestone.is_some() || ticket.project != Some(milestone.project) || waiting {
            continue;
        }
        ticket.milestone = Some(milestone.id);
        tx.put(&ticket);
        let at = tx.now();
        let change =
            Change::Set { field: Field::Milestone, from: serde_json::json!(null), to: serde_json::json!(milestone.id) };
        append_history(tx, task, &[Entry { at, actor: crate::Actor::Host { host }, change }])?;
    }
    Ok(())
}
