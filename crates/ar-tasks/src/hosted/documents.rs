//! Storing the documents a host's pull found (Linear's): an upsert by `remote.id`, written directly (never through
//! a `DocAction`, which would send it back). What's pulled is compared with what the host had when it was last
//! heard ([`DocumentBaseline`]), not with what's here: the editor saves often, and Linear writes the Markdown it's
//! sent in its own way.

use ar_data::{Reader, Refused, Tx};

use crate::connection::Connection;
use crate::data::invalid;
use crate::documents::{
    self, DocState, Document, add_version, hosted_folder, next_document, prune_hosted_folder, version,
};
use crate::model::Actor;
use crate::projects::ProjectId;
use crate::remote::{Host, Remote};

use super::linear_documents::{self as linear, DocField, DocumentBaseline, same};
use super::{People, Pulled, PulledDocument, person_actor, projects};

/// The document that is `id` of `host`, by the index on remote ids.
pub fn document_by_remote(read: &Reader<'_>, host: Host, id: &str) -> Result<Option<Document>, ar_data::Error> {
    let found = read.filter::<Document>(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.remote.id') = ?3",
        &[&host.key(), &id],
    )?;
    Ok(found.into_iter().next())
}

/// The remote ids of the documents of `host` that aren't archived and were made there (not waiting to be).
pub fn open_document_ids(read: &Reader<'_>, host: Host) -> Result<Vec<String>, ar_data::Error> {
    let found = read.filter::<Document>(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.state') = 'active'",
        &[&host.key()],
    )?;
    Ok(found.into_iter().filter_map(|doc| doc.remote.filter(|remote| remote.remote_updated.is_some())?.id).collect())
}

pub(super) fn store(
    tx: &mut Tx<'_>,
    host: Host,
    conn: &Connection,
    people: &People,
    page: &projects::Stored,
    pulled: &Pulled,
) -> Result<(), Refused> {
    if host != Host::Linear {
        return Ok(());
    }
    for found in &pulled.documents {
        let project = match &found.project {
            Some(remote) => projects::find(&tx.read(), host, page, remote)?,
            None => None,
        };
        match document_by_remote(&tx.read(), host, &found.id).map_err(invalid)? {
            Some(doc) => update(tx, conn, people, project, &doc, found)?,
            None => create(tx, conn, people, project, found)?,
        }
    }
    for remote in &pulled.missing_documents {
        let Some(mut doc) = document_by_remote(&tx.read(), host, remote).map_err(invalid)? else { continue };
        let mut baseline = DocumentBaseline::of(&tx.read(), &doc)?;
        baseline.archived = true;
        baseline.store(tx)?;
        if doc.state != DocState::Archived {
            doc.state = DocState::Archived;
            doc.updated = tx.now();
            tx.put(&doc);
        }
    }
    Ok(())
}

fn writer(people: &People, account: Option<&String>) -> Actor {
    person_actor(people, account).unwrap_or(Actor::Host { host: Host::Linear })
}

fn remote_of(conn: &Connection, found: &PulledDocument) -> Remote {
    Remote {
        id: Some(found.id.clone()),
        url: found.url.clone(),
        remote_updated: Some(found.updated),
        ..Remote::new(Host::Linear, &conn.id)
    }
}

/// The folder of `project`, made when this is its first document.
fn folder_of(tx: &mut Tx<'_>, project: ProjectId) -> Result<documents::FolderId, Refused> {
    let name = crate::projects::require(&tx.read(), project)?.name;
    hosted_folder(tx, Host::Linear, Some((project, &name)))
}

/// Brings in a document seen for the first time, unless it's archived there or in no project that's stored.
fn create(
    tx: &mut Tx<'_>,
    conn: &Connection,
    people: &People,
    project: Option<ProjectId>,
    found: &PulledDocument,
) -> Result<(), Refused> {
    let Some(project) = project.filter(|_| !found.archived) else { return Ok(()) };
    let folder = folder_of(tx, project)?;
    let mut doc = Document {
        id: next_document(tx)?,
        title: found.title.clone(),
        folder: Some(folder),
        state: DocState::Active,
        restored: false,
        author: writer(people, found.creator.as_ref()),
        created: found.created,
        updated: found.updated,
        latest: 0,
        remote: Some(Remote { synced: Some(tx.now()), ..remote_of(conn, found) }),
    };
    let by = writer(people, found.updated_by.as_ref().or(found.creator.as_ref()));
    add_version(tx, &mut doc, &found.content, by, found.updated, None)?;
    tx.put(&doc);
    DocumentBaseline {
        document: doc.id,
        title: found.title.clone(),
        content: found.content.clone(),
        archived: false,
        sent: None,
        taken: Some(doc.latest),
    }
    .store(tx)
}

fn update(
    tx: &mut Tx<'_>,
    conn: &Connection,
    people: &People,
    project: Option<ProjectId>,
    existing: &Document,
    found: &PulledDocument,
) -> Result<(), Refused> {
    let had = existing.remote.as_ref().and_then(|remote| remote.remote_updated);
    // A read older than what's stored is stale. One made here whose creation is still to be answered is settled by
    // that answer.
    if had.is_some_and(|had| had > found.updated) || linear::waits_to_be_made(&tx.read(), existing.id)? {
        return Ok(());
    }
    let mut baseline = DocumentBaseline::of(&tx.read(), existing)?;
    let mut doc = existing.clone();
    let mut changed = false;

    if found.title != baseline.title && linear::accepts(tx, doc.id, DocField::Title, &found.title.clone().into())? {
        changed |= doc.title != found.title;
        doc.title.clone_from(&found.title);
    }
    baseline.title.clone_from(&found.title);

    if !baseline.holds(&found.content) {
        if let Some(ours) = linear::sent_text(&tx.read(), &doc, &found.content)? {
            // Sent from here, though its answer never came.
            baseline.sent = Some(ours);
        } else {
            linear::accepts(tx, doc.id, DocField::Content, &found.content.clone().into())?;
            let latest = version(&tx.read(), doc.id, doc.latest).map_err(invalid)?;
            if !latest.is_some_and(|latest| same(&latest.text, &found.content)) {
                let by = writer(people, found.updated_by.as_ref());
                add_version(tx, &mut doc, &found.content, by, found.updated, None)?;
                changed = true;
            }
            baseline.sent = None;
            baseline.taken = Some(doc.latest);
        }
    }
    baseline.content.clone_from(&found.content);

    // Out of the projects that are synced it's gone from here, as one that's archived is.
    let archived = found.archived || project.is_none();
    if archived != baseline.archived && linear::accepts(tx, doc.id, DocField::Archived, &archived.into())? {
        let state = if archived { DocState::Archived } else { DocState::Active };
        changed |= doc.state != state;
        doc.state = state;
    }
    baseline.archived = archived;
    baseline.store(tx)?;

    if let Some(project) = project {
        let folder = Some(folder_of(tx, project)?);
        changed |= doc.folder != folder;
        doc.folder = folder;
    }
    if changed {
        doc.updated = doc.updated.max(found.updated);
    }
    let synced = existing.remote.as_ref().and_then(|remote| remote.synced);
    doc.remote = Some(Remote { synced, ..remote_of(conn, found) });
    // Nothing is written when nothing changed, so a page pulled again wakes no one.
    if doc == *existing {
        return Ok(());
    }
    if let Some(remote) = doc.remote.as_mut() {
        remote.synced = Some(tx.now());
    }
    tx.put(&doc);
    if doc.folder != existing.folder {
        prune_hosted_folder(tx, existing.folder)?;
    }
    Ok(())
}
