//! Linear mutations for documents, from the durable outbox (see `push` for the rest). The only actor on the wire is
//! the connected account, whoever wrote the text here.
//!
//! A create carries the id the client chose, so one sent twice is a duplicate Linear names, and one whose answer
//! was lost is found by that id. Every answer has the document as it is then, which later pulls are compared with.

use ar_data::Effect;
use ar_data::sync::{Context, Outcome, SyncError};
use ar_http::Http;
use ar_http::pace::Pacer;
use ar_tasks::hosted::linear_documents::{DocCreate, DocField, DocFieldEdit, LinearDocumentAction, allow_send};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::push::{failure, send_http};
use crate::push_projects::{Answer, call};
use crate::queries::{DOCUMENT_FIELDS, request};
use crate::wire;

const CREATE: &str = "mutation DocumentCreate($input: DocumentCreateInput!) {
  documentCreate(input: $input) { success document { ...DocumentFields } }
}";
const UPDATE: &str = "mutation DocumentUpdate($id: String!, $input: DocumentUpdateInput!) {
  documentUpdate(id: $id, input: $input) { success document { ...DocumentFields } }
}";
/// Puts it in Linear's trash.
const DELETE: &str = "mutation DocumentDelete($id: String!) {
  documentDelete(id: $id) { success entity { ...DocumentFields } }
}";
const UNARCHIVE: &str = "mutation DocumentUnarchive($id: String!) {
  documentUnarchive(id: $id) { success entity { ...DocumentFields } }
}";
const FIND: &str = "query FindDocument($id: String!) { document(id: $id) { ...DocumentFields } }";

const GONE: &str = "This document no longer syncs through this Linear connection";

enum Edit {
    New(DocCreate),
    Field(DocFieldEdit),
}

impl Edit {
    fn decode(effect: &Effect) -> Result<Option<Self>, SyncError> {
        fn payload<T: DeserializeOwned>(effect: &Effect) -> Result<T, SyncError> {
            serde_json::from_value(effect.payload.clone())
                .map_err(|error| SyncError::Failed(format!("Unrecognized Linear document change: {error}")))
        }
        Ok(match effect.kind.as_str() {
            "document.create" => Some(Self::New(payload(effect)?)),
            "document.update" => Some(Self::Field(payload(effect)?)),
            _ => None,
        })
    }

    fn allowed(&self, ctx: &Context<'_>) -> Result<bool, SyncError> {
        let (document, remote) = match self {
            Self::New(create) => (create.document, &create.id),
            Self::Field(edit) => (edit.document, &edit.remote),
        };
        Ok(ctx.read(|read| allow_send(read, document, remote))?)
    }
}

/// How `effect` ends unsent, when it's about a document that no longer syncs; none when it may go, or isn't about
/// a document.
pub(crate) fn refused(effect: &Effect, ctx: &Context<'_>) -> Result<Option<Outcome>, SyncError> {
    let Some(edit) = Edit::decode(effect)? else { return Ok(None) };
    Ok((!edit.allowed(ctx)?).then(|| Outcome::Rejected { message: GONE.into() }))
}

/// Sends `effect` when it's about a document; none for any other kind.
pub(crate) fn send(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    effect: &Effect,
    ctx: &Context<'_>,
) -> Result<Option<Outcome>, SyncError> {
    let Some(edit) = Edit::decode(effect)? else { return Ok(None) };
    if !edit.allowed(ctx)? {
        return Ok(Some(Outcome::Rejected { message: GONE.into() }));
    }
    let edit = match edit {
        Edit::New(new) => return create(http, pacer, key, ctx, effect, &new).map(Some),
        Edit::Field(edit) => edit,
    };
    let (operation, query, variables, result, field) = match (edit.field, edit.value.as_bool()) {
        (DocField::Archived, Some(true)) => {
            ("DocumentDelete", DELETE, json!({"id": edit.remote}), "documentDelete", "entity")
        }
        (DocField::Archived, _) => {
            ("DocumentUnarchive", UNARCHIVE, json!({"id": edit.remote}), "documentUnarchive", "entity")
        }
        (DocField::Title | DocField::Content, _) => {
            let name = if edit.field == DocField::Title { "title" } else { "content" };
            let variables = json!({"id": edit.remote, "input": {name: edit.value}});
            ("DocumentUpdate", UPDATE, variables, "documentUpdate", "document")
        }
    };
    let query = format!("{query}\n{DOCUMENT_FIELDS}");
    Ok(Some(match call(http, pacer, key, (operation, &query, &variables, result))? {
        Answer::Done(answer) => {
            let document = wire::document(&answer[field]);
            ctx.apply_effect(effect, &LinearDocumentAction::Sent { id: effect.id.clone(), edit, document })?;
            Outcome::Done
        }
        Answer::Not(outcome) => outcome,
    }))
}

fn create(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    ctx: &Context<'_>,
    effect: &Effect,
    create: &DocCreate,
) -> Result<Outcome, SyncError> {
    let query = format!("{CREATE}\n{DOCUMENT_FIELDS}");
    let input = json!({"id": create.id, "projectId": create.project, "title": create.title, "content": create.content});
    let created = |document, found| LinearDocumentAction::Created { create: create.clone(), document, found };
    match call(http, pacer, key, ("DocumentCreate", &query, &json!({"input": input}), "documentCreate"))? {
        Answer::Done(answer) => {
            let Some(document) = wire::document(&answer["document"]) else {
                return Err(SyncError::Failed("Linear's answer to the new document was not understood".into()));
            };
            ctx.apply_effect(effect, &created(document, false))?;
            Ok(Outcome::Done)
        }
        // It can have been made before its answer was lost: look for the id we gave it.
        Answer::Not(rejected @ Outcome::Rejected { .. }) => {
            let query = format!("{FIND}\n{DOCUMENT_FIELDS}");
            let answer = send_http(http, pacer, &request("FindDocument", &query, &json!({"id": create.id}), key), key)?;
            let data: Value = answer.json().unwrap_or_default();
            let found = wire::document(&data["data"]["document"]).filter(|found| found.id == create.id);
            match found {
                Some(document) if answer.ok() => {
                    ctx.apply_effect(effect, &created(document, true))?;
                    Ok(Outcome::AlreadyApplied)
                }
                _ if answer.ok() => Ok(rejected),
                _ => match failure(&answer, key)? {
                    Outcome::Rejected { .. } => Ok(rejected),
                    retry => Ok(retry),
                },
            }
        }
        Answer::Not(outcome) => Ok(outcome),
    }
}
