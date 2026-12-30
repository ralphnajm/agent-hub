//! Linear documents, the push side: local edits become outbox effects in the same transaction as the edit, and the
//! connector's acknowledgements settle them. A document without a Linear `remote` is local and queues nothing.
//!
//! Effects (all to the `linear` connector):
//!
//! - `document.create`, with the id it already has here;
//! - `document.update`, one field each: its title, its text, or whether it's archived (`documentDelete`, which is
//!   Linear's trash, and `documentUnarchive`).
//!
//! The editor saves at every pause, so a save replaces the one before it that wasn't sent (the creation too), and a
//! day offline sends one text.

use ar_data::sync::{OverrideNote, RemoteField, Unsent};
use ar_data::{Action, Actor, Effect, Entity, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::connection::{Connection, connection};
use crate::data::invalid;
use crate::documents::{
    DocId, DocState, DocVersion, Document, add_version, document, prune_hosted_folder, require_document, version,
    versions,
};
use crate::projects::{self, Project, ProjectId};
use crate::remote::{Host, Remote};

use super::PulledDocument;
use super::linear_edits::{LINEAR, connected, decode};

const CREATE: &str = "document.create";
const UPDATE: &str = "document.update";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocField {
    Title,
    Content,
    /// Archived here, in Linear's trash there.
    Archived,
}

impl DocField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Content => "Text",
            Self::Archived => "Archive",
        }
    }

    /// What it's stored as, and called in a sentence.
    fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Content => "text",
            Self::Archived => "archived",
        }
    }

    fn target(self, document: DocId) -> RemoteField {
        RemoteField::new::<Document>(document.key(), self.name())
    }
}

/// Whether two texts say the same: Linear writes the Markdown it's sent in its own way (its bullets, its blank
/// lines), which isn't a change.
pub(super) fn same(a: &str, b: &str) -> bool {
    let normal = |text: &str| ar_doc::serialize(&ar_doc::parse(text));
    a == b || normal(a) == normal(b)
}

/// A document as Linear last had it, which a pull is compared with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DocumentBaseline {
    pub document: DocId,
    pub title: String,
    pub content: String,
    pub archived: bool,
    /// The text last sent from here, while Linear's is that one: what it gives back is written its own way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<String>,
    /// The last version that came from Linear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<u32>,
}

impl Entity for DocumentBaseline {
    const KIND: &'static str = "linear_document_baseline";

    fn id(&self) -> String {
        self.document.key()
    }
}

impl DocumentBaseline {
    fn get(read: &Reader<'_>, document: DocId) -> Result<Option<Self>, Refused> {
        read.get(&document.key()).map_err(invalid)
    }

    /// That of `doc`; without one, `doc` as it is.
    pub(super) fn of(read: &Reader<'_>, doc: &Document) -> Result<Self, Refused> {
        if let Some(found) = Self::get(read, doc.id)? {
            return Ok(found);
        }
        Ok(Self {
            document: doc.id,
            title: doc.title.clone(),
            content: latest_text(read, doc)?,
            archived: doc.state == DocState::Archived,
            sent: None,
            taken: None,
        })
    }

    pub(super) fn store(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if Self::get(&tx.read(), self.document)?.as_ref() != Some(self) {
            tx.put(self);
        }
        Ok(())
    }

    /// Whether `text` is the one Linear has.
    pub(super) fn holds(&self, text: &str) -> bool {
        same(text, &self.content) || self.sent.as_ref().is_some_and(|sent| same(text, sent))
    }
}

/// A change to one field of a Linear document, as queued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocFieldEdit {
    pub document: DocId,
    /// Its id in Linear.
    pub remote: String,
    pub field: DocField,
    pub value: Value,
    /// The first version written here that Linear hasn't confirmed: this one, or one of an edit it replaced, which
    /// may have reached Linear all the same.
    first: u32,
}

/// A document made here for Linear, sent with the id it already has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocCreate {
    pub document: DocId,
    pub id: String,
    /// The project's id in Linear.
    pub project: String,
    pub title: String,
    pub content: String,
}

fn latest_text(read: &Reader<'_>, doc: &Document) -> Result<String, Refused> {
    Ok(version(read, doc.id, doc.latest).map_err(invalid)?.map_or_else(String::new, |version| version.text))
}

fn remote_of(doc: &Document) -> Option<&Remote> {
    doc.remote.as_ref().filter(|remote| remote.host == Host::Linear && remote.id.is_some())
}

/// Whether what's written in `doc` can be sent: always for a local one, with the connection on for Linear's.
pub fn is_editable(doc: &Document, connection: Option<&Connection>) -> bool {
    let Some(remote) = &doc.remote else { return true };
    connection.is_some_and(|conn| conn.on && conn.id == remote.connection)
}

pub(crate) fn require_editable(read: &Reader<'_>, doc: &Document) -> Result<(), Refused> {
    if is_editable(doc, connection(read, Host::Linear).map_err(invalid)?.as_ref()) {
        return Ok(());
    }
    Err(Refused::NotAllowed("Turn Linear on in Settings → Integrations to change this document".into()))
}

/// Whether the connector may send what's about `document`, of remote id `remote`.
pub fn allow_send(read: &Reader<'_>, key: DocId, remote: &str) -> Result<bool, ar_data::Error> {
    let Some(doc) = document(read, key)? else { return Ok(false) };
    let is_it = remote_of(&doc).and_then(|found| found.id.as_deref()) == Some(remote);
    Ok(is_it && is_editable(&doc, connection(read, Host::Linear)?.as_ref()))
}

/// The effects still waiting that are about `document`.
fn unsent_of(read: &Reader<'_>, document: DocId) -> Result<Vec<Unsent>, Refused> {
    let mut rows = read.unsent(LINEAR).map_err(invalid)?;
    rows.retain(|row| {
        row.effect.kind.starts_with("document.") && row.effect.payload["document"] == document.key().as_str()
    });
    Ok(rows)
}

/// Whether Linear hasn't answered yet that it made `document`.
pub(super) fn waits_to_be_made(read: &Reader<'_>, document: DocId) -> Result<bool, Refused> {
    Ok(unsent_of(read, document)?.iter().any(|row| row.effect.kind == CREATE))
}

/// The Linear project a new document goes in, and the remote it's made with.
pub(crate) fn new_remote(read: &Reader<'_>, id: ProjectId) -> Result<(Project, Remote), Refused> {
    let conn = connected(read)?;
    let project = projects::require(read, id)?;
    let remote = project.remote.as_ref().filter(|_| project.is_on(Host::Linear, &conn.id));
    let Some(remote) = remote else {
        return Err(Refused::Invalid(format!("{} isn't a project in Linear", project.name)));
    };
    if remote.remote_updated.is_none() {
        return Err(Refused::Invalid(format!("{} isn't in Linear yet: try again once it is", project.name)));
    }
    let made = Remote { id: Some(uuid::Uuid::new_v4().to_string()), ..Remote::new(Host::Linear, &conn.id) };
    Ok((project, made))
}

/// Queues `document.create` for a document that carries the remote it gives it.
pub(crate) fn queue_create(tx: &mut Tx<'_>, doc: &Document, text: &str) -> Result<(), Refused> {
    let Some(id) = remote_of(doc).and_then(|remote| remote.id.clone()) else { return Ok(()) };
    let folder = doc.folder.map_or_default(|folder| folder.0.to_string());
    let project = tx.read().get::<crate::documents::Folder>(&folder).map_err(invalid)?.and_then(|found| found.project);
    let project = project.map(|id| projects::require(&tx.read(), id)).transpose()?;
    let create = DocCreate {
        document: doc.id,
        id,
        project: project.and_then(|project| project.remote?.id).unwrap_or_default(),
        title: doc.title.clone(),
        content: text.to_owned(),
    };
    tx.effect(LINEAR, CREATE, json!(create));
    Ok(())
}

/// Queues what changed from `before` to `after` of a Linear document, and its new `text` when it has one.
pub(crate) fn queue(tx: &mut Tx<'_>, before: &Document, after: &Document, text: Option<&str>) -> Result<(), Refused> {
    if remote_of(after).is_none() {
        return Ok(());
    }
    let title = (before.title != after.title).then_some(after.title.as_str());
    let archived = (before.state != after.state).then_some(after.state == DocState::Archived);
    if title.is_none() && archived.is_none() && text.is_none() {
        return Ok(());
    }
    require_editable(&tx.read(), after)?;
    // Not made there yet: it's made as it is now.
    let creating = unsent_of(&tx.read(), after.id)?.into_iter().find(|row| row.effect.kind == CREATE && !row.running);
    if let Some(creating) = creating {
        tx.rewrite_waiting(|waiting| {
            if waiting.id != creating.effect.id {
                return false;
            }
            if let Some(title) = title {
                waiting.payload["title"] = json!(title);
            }
            if let Some(text) = text {
                waiting.payload["content"] = json!(text);
            }
            title.is_some() || text.is_some()
        })
        .map_err(invalid)?;
        // What waited behind it, from while it was being sent, is older.
        let replaced = [title.map(|_| DocField::Title), text.map(|_| DocField::Content)];
        for field in replaced.into_iter().flatten() {
            for edit in tx.unsent_field_edits(LINEAR, &field.target(after.id)).map_err(invalid)? {
                tx.cancel_unsent(LINEAR, &edit.id);
            }
        }
    } else {
        if let Some(title) = title {
            queue_field(tx, after, DocField::Title, json!(title))?;
        }
        if let Some(text) = text {
            queue_field(tx, after, DocField::Content, json!(text))?;
        }
    }
    if let Some(archived) = archived {
        queue_field(tx, after, DocField::Archived, json!(archived))?;
    }
    Ok(())
}

/// Queues `value` for one field, in place of the edit of it that waits; nothing when Linear has it already.
fn queue_field(tx: &mut Tx<'_>, doc: &Document, field: DocField, value: Value) -> Result<(), Refused> {
    let target = field.target(doc.id);
    let mut first = doc.latest;
    let mut sending = None;
    for edit in tx.unsent_field_edits(LINEAR, &target).map_err(invalid)? {
        if edit.running {
            sending = Some(edit.value);
        } else {
            first = first.min(decode::<DocFieldEdit>(edit.payload)?.first);
            tx.cancel_unsent(LINEAR, &edit.id);
        }
    }
    // Linear leaves the text of a document as it is when it's sent none.
    if field == DocField::Content && value.as_str().is_none_or(|text| text.trim().is_empty()) {
        return Ok(());
    }
    let has = match (sending, DocumentBaseline::get(&tx.read(), doc.id)?) {
        (Some(sending), _) => sending == value,
        (None, Some(baseline)) => match field {
            DocField::Title => value == baseline.title.as_str(),
            DocField::Content => value.as_str().is_some_and(|text| baseline.holds(text)),
            DocField::Archived => value == baseline.archived,
        },
        (None, None) => field == DocField::Archived && value == false,
    };
    if has {
        return Ok(());
    }
    let remote = remote_of(doc).and_then(|remote| remote.id.clone()).unwrap_or_default();
    let edit = DocFieldEdit { document: doc.id, remote, field, value: value.clone(), first };
    tx.sync_field_effect(LINEAR, UPDATE, json!(edit), target, value);
    Ok(())
}

/// Keeps `text`, which `author` wrote from version `base`, in the history of `doc` and the text it has now as the
/// current one, when Linear changed it after that version: what someone wrote there isn't written over by who
/// hadn't seen it. Whether it did; nothing is sent then.
pub(crate) fn keep_beside(
    tx: &mut Tx<'_>,
    doc: &mut Document,
    text: &str,
    author: &crate::Actor,
    base: Option<u32>,
) -> Result<bool, Refused> {
    let Some(base) = base.filter(|_| remote_of(doc).is_some()) else { return Ok(false) };
    let taken = DocumentBaseline::get(&tx.read(), doc.id)?.and_then(|baseline| baseline.taken);
    if taken.is_none_or(|taken| taken <= base) {
        return Ok(false);
    }
    let Some(current) = version(&tx.read(), doc.id, doc.latest).map_err(invalid)? else { return Ok(false) };
    if same(&current.text, text) {
        return Ok(false);
    }
    let now = tx.now();
    doc.updated = now;
    // No news to anyone's automations: the one text isn't the document's, the other was told of when it came.
    tx.quietly(|tx| -> Result<(), Refused> {
        add_version(tx, doc, text, author.clone(), now, Some("Written while Linear changed it".into()))?;
        let note = Some(format!("Version {} again", current.n));
        add_version(tx, doc, &current.text, current.author.clone(), now, note)
    })?;
    tx.put(doc);
    tx.put(&OverrideNote {
        effect_id: uuid::Uuid::new_v4().to_string(),
        connector: LINEAR.to_owned(),
        target: DocField::Content.target(doc.id),
        local: json!(text),
        remote: json!(current.text),
        at: now,
    });
    Ok(true)
}

/// Whether what Linear changed one field to, `value`, replaces what's here. An edit of it that waits is retired
/// with a note, unless `value` is what it sends (its answer was lost).
pub(super) fn accepts(tx: &mut Tx<'_>, document: DocId, field: DocField, value: &Value) -> Result<bool, Refused> {
    let target = field.target(document);
    let edits = tx.unsent_field_edits(LINEAR, &target).map_err(invalid)?;
    if edits.iter().any(|edit| edit.value == *value) {
        return Ok(false);
    }
    if !edits.is_empty() {
        tx.reconcile_remote_field(&target, value)?;
    }
    Ok(true)
}

/// The text written here and not confirmed that `content`, which Linear has now, is: one that reached it though its
/// answer didn't come back, perhaps replaced here since.
pub(super) fn sent_text(read: &Reader<'_>, doc: &Document, content: &str) -> Result<Option<String>, Refused> {
    let waiting = unsent_of(read, doc.id)?.into_iter().find_map(|row| {
        serde_json::from_value::<DocFieldEdit>(row.effect.payload).ok().filter(|edit| edit.field == DocField::Content)
    });
    let Some(edit) = waiting else { return Ok(None) };
    let written = versions(read, doc.id).map_err(invalid)?;
    let ours = |version: &DocVersion| version.n >= edit.first && same(&version.text, content);
    Ok(written.into_iter().rev().find(ours).map(|version| version.text))
}

/// What the connector tells the app once Linear has taken a document's change.
#[derive(Debug)]
pub enum LinearDocumentAction {
    /// Linear made it. `found`: by a send before this one, whose answer was lost.
    Created { create: DocCreate, document: PulledDocument, found: bool },
    /// Linear has the edit; the document as it answered, if it did.
    Sent { id: String, edit: DocFieldEdit, document: Option<PulledDocument> },
}

impl Action for LinearDocumentAction {
    fn name(&self) -> &'static str {
        "linear.sent"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !matches!(tx.actor(), Actor::Connector { name } if name == LINEAR) {
            return Err(Refused::NotAllowed("Only the Linear connector acknowledges what it sent".into()));
        }
        match self {
            Self::Created { create, document, found } => created(tx, create, document, *found),
            Self::Sent { id, edit, document } => sent(tx, id, edit, document.as_ref()),
        }
    }
}

/// `document`, if it's still the one of remote id `remote`, with what Linear answered of where it is.
fn answered(
    tx: &Tx<'_>,
    key: DocId,
    remote: &str,
    answer: Option<&PulledDocument>,
) -> Result<Option<Document>, Refused> {
    let Some(mut doc) = document(&tx.read(), key).map_err(invalid)? else { return Ok(None) };
    let Some(own) = doc.remote.as_mut().filter(|own| own.id.as_deref() == Some(remote)) else { return Ok(None) };
    if let Some(answer) = answer {
        own.url = answer.url.clone().or(own.url.take());
        own.remote_updated = own.remote_updated.max(Some(answer.updated));
    }
    own.synced = Some(tx.now());
    Ok(Some(doc))
}

fn created(tx: &mut Tx<'_>, create: &DocCreate, answer: &PulledDocument, found: bool) -> Result<(), Refused> {
    let Some(doc) = answered(tx, create.document, &create.id, Some(answer))? else { return Ok(()) };
    tx.put(&doc);
    // One made by an earlier send may have been made with what was here then.
    let as_sent = !found || same(&answer.content, &create.content);
    DocumentBaseline {
        document: doc.id,
        title: answer.title.clone(),
        content: answer.content.clone(),
        archived: false,
        sent: as_sent.then(|| create.content.clone()),
        taken: None,
    }
    .store(tx)?;
    if found {
        // What was written since waits already; the rest is sent now.
        for (field, value) in [(DocField::Title, &create.title), (DocField::Content, &create.content)] {
            if tx.unsent_field_edits(LINEAR, &field.target(doc.id)).map_err(invalid)?.is_empty() {
                queue_field(tx, &doc, field, json!(value))?;
            }
        }
    }
    Ok(())
}

/// Only the field that was sent is known to be Linear's now: what else its answer says someone may have changed,
/// and the next pull tells.
fn sent(tx: &mut Tx<'_>, id: &str, edit: &DocFieldEdit, answer: Option<&PulledDocument>) -> Result<(), Refused> {
    tx.supersede_field_edits(&edit.field.target(edit.document), id)?;
    let Some(doc) = answered(tx, edit.document, &edit.remote, answer)? else { return Ok(()) };
    let mut baseline = DocumentBaseline::of(&tx.read(), &doc)?;
    match edit.field {
        DocField::Title => {
            baseline.title = answer.map_or_else(|| decode(edit.value.clone()), |answer| Ok(answer.title.clone()))?;
        }
        DocField::Content => {
            let text: String = decode(edit.value.clone())?;
            baseline.content = answer.map_or_else(|| text.clone(), |answer| answer.content.clone());
            baseline.sent = Some(text);
        }
        DocField::Archived => baseline.archived = decode(edit.value.clone())?,
    }
    baseline.store(tx)?;
    tx.put(&doc);
    Ok(())
}

/// Gives up on creating the document in Linear: it stays here, at the library's root, and what waited behind its
/// creation is dropped.
pub(super) fn keep_local(tx: &mut Tx<'_>, id: &str, payload: &Value) -> Result<(), Refused> {
    let create: DocCreate = decode(payload.clone())?;
    let rows = unsent_of(&tx.read(), create.document)?;
    if rows.iter().any(|row| row.running && row.effect.id != id) {
        return Err(Refused::NotAllowed("A change to this document is being sent. Try again once it finishes".into()));
    }
    for row in rows {
        tx.discard_unsent(LINEAR, &row.effect.id)?;
    }
    let mut doc = require_document(&tx.read(), create.document)?;
    let folder = doc.folder.take();
    doc.remote = None;
    doc.updated = tx.now();
    tx.put(&doc);
    tx.delete::<DocumentBaseline>(&doc.id.key());
    prune_hosted_folder(tx, folder)
}

/// Takes back a change that won't be sent: what Linear has is put back, its text as a new version.
pub(super) fn undo(tx: &mut Tx<'_>, id: &str, payload: &Value) -> Result<(), Refused> {
    let edit: DocFieldEdit = decode(payload.clone())?;
    // A later edit of the field stands.
    let edits = tx.unsent_field_edits(LINEAR, &edit.field.target(edit.document)).map_err(invalid)?;
    if edits.iter().any(|other| other.id != id) {
        return Ok(());
    }
    let mut doc = require_document(&tx.read(), edit.document)?;
    let before = doc.clone();
    let baseline = DocumentBaseline::get(&tx.read(), edit.document)?;
    match edit.field {
        DocField::Title => {
            if let Some(baseline) = baseline {
                doc.title = baseline.title;
            }
        }
        DocField::Content => {
            if let Some(baseline) = baseline
                && !baseline.holds(&latest_text(&tx.read(), &doc)?)
            {
                let now = tx.now();
                let note = Some("Put back what Linear has".to_owned());
                add_version(tx, &mut doc, &baseline.content, crate::Actor::Operator, now, note)?;
            }
        }
        DocField::Archived => {
            let archived = baseline.is_some_and(|baseline| baseline.archived);
            doc.state = if archived { DocState::Archived } else { DocState::Active };
        }
    }
    if doc != before {
        doc.updated = tx.now();
        tx.put(&doc);
    }
    Ok(())
}

/// How a failed document effect is named: `DOC-3 · Text`.
pub fn change_label(effect: &Effect) -> Option<String> {
    let key = effect.payload["document"].as_str().filter(|_| effect.kind.starts_with("document."))?;
    let what = if effect.kind == CREATE {
        "New document"
    } else {
        serde_json::from_value::<DocField>(effect.payload["field"].clone()).map_or("Edit", DocField::label)
    };
    Some(format!("{key} · {what}"))
}
