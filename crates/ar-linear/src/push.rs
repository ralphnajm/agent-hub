//! Linear mutations for the durable outbox. The only actor on the wire is the
//! connected account, including when a bot or agent wrote the local comment.

use std::time::Duration;

use ar_data::Effect;
use ar_data::sync::{Context, Outcome, SyncError};
use ar_http::pace::{Paced, Pacer};
use ar_http::{Http, Request, Response};
use ar_tasks::hosted::linear_edits::{
    CommentCreate, CommentEdit, IssueCreate, IssueEdit, IssueField, LinearEditAction, connection_on,
};
use ar_tasks::hosted::linear_relations::{RelationEdit, SubscriberEdit};
use ar_tasks::{FileStore, RemoteId, Task, TaskId};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::queries::request;

pub(super) const LIMITED: &str = "Linear’s rate limit was reached";
const ISSUE: &str = "mutation IssueUpdate($id: String!, $input: IssueUpdateInput!) {
  issueUpdate(id: $id, input: $input) { success }
}";
const CREATE: &str = "mutation CommentCreate($input: CommentCreateInput!) {
  commentCreate(input: $input) { success comment { id url } }
}";
const UPDATE: &str = "mutation CommentUpdate($id: String!, $input: CommentUpdateInput!) {
  commentUpdate(id: $id, input: $input) { success }
}";
const ISSUE_CREATE: &str = "mutation IssueCreate($input: IssueCreateInput!) {
  issueCreate(input: $input) { success issue { id identifier url team { id } state { id name type color } createdAt updatedAt } }
}";
const ARCHIVE: &str = "mutation IssueArchive($id: String!) { issueArchive(id: $id) { success } }";
const UNARCHIVE: &str = "mutation IssueUnarchive($id: String!) { issueUnarchive(id: $id) { success } }";
const FIND_ISSUE: &str = "query FindIssue($id: String!) { issue(id: $id) { id identifier url team { id } state { id name type color } createdAt updatedAt } }";
const RELATION_CREATE: &str = "mutation IssueRelationCreate($input: IssueRelationCreateInput!) {
  issueRelationCreate(input: $input) { success }
}";
const RELATION_DELETE: &str = "mutation IssueRelationDelete($id: String!) { issueRelationDelete(id: $id) { success } }";
const SUBSCRIBE: &str = "mutation IssueSubscribe($id: String!, $userId: String) {
  issueSubscribe(id: $id, userId: $userId) { success }
}";
const UNSUBSCRIBE: &str = "mutation IssueUnsubscribe($id: String!, $userId: String) {
  issueUnsubscribe(id: $id, userId: $userId) { success }
}";
/// The relations that block an issue, with their ids: what a delete needs, and what tells a
/// duplicate create it already went through.
pub(crate) const RELATIONS: &str = "query IssueRelations($id: String!) {
  issue(id: $id) { inverseRelations(first: 50) { nodes { id type issue { id } } } }
}";
const COMMENT: &str = "query FindComment($id: String!) { comment(id: $id) { id url issue { id } } }";

enum Edit {
    Issue(IssueEdit),
    New(IssueCreate),
    Create(CommentCreate),
    Comment(CommentEdit),
    Relation(RelationEdit),
    Subscriber(SubscriberEdit),
}

impl Edit {
    fn decode(effect: &Effect) -> Option<Self> {
        fn payload<T: DeserializeOwned>(effect: &Effect) -> Option<T> {
            serde_json::from_value(effect.payload.clone()).ok()
        }
        match effect.kind.as_str() {
            "issue.update" => payload(effect).map(Self::Issue),
            "issue.create" => payload(effect).map(Self::New),
            "comment.create" => payload(effect).map(Self::Create),
            "comment.update" => payload(effect).map(Self::Comment),
            "relation.create" | "relation.delete" => payload(effect).map(Self::Relation),
            "issue.subscribe" | "issue.unsubscribe" => payload(effect).map(Self::Subscriber),
            _ => None,
        }
    }

    fn ticket(&self) -> (TaskId, &str) {
        match self {
            Self::Issue(edit) => (edit.task, &edit.issue),
            Self::New(edit) => (edit.task, &edit.id),
            Self::Create(edit) => (edit.task, &edit.issue),
            Self::Comment(edit) => (edit.task, &edit.issue),
            Self::Relation(edit) => (edit.task, &edit.issue),
            Self::Subscriber(edit) => (edit.task, &edit.issue),
        }
    }
}

pub(crate) fn send_http(http: &Http, pacer: &Pacer, request: &Request, key: &str) -> Result<Response, SyncError> {
    // Paced: it waits out the gap to the last request, on the sync worker (never the UI), and
    // sends nothing while Linear has asked to be left alone.
    pacer.send(http, request).map_err(|stopped| match stopped {
        Paced::Held(_) => SyncError::Failed(LIMITED.into()),
        Paced::Failed(ar_http::Error::Offline(_)) => SyncError::Offline,
        Paced::Failed(ar_http::Error::Failed(reason)) => SyncError::Failed(ar_http::redact(&reason, key)),
    })
}

pub(crate) fn failure(response: &Response, key: &str) -> Result<Outcome, SyncError> {
    if response.status == 429 || crate::error_code(response).as_deref() == Some("RATELIMITED") {
        return Ok(Outcome::RetryAfter {
            delay: Duration::from_secs(response.retry_after.unwrap_or(60)),
            message: LIMITED.into(),
        });
    }
    if response.status == 401 || crate::error_code(response).as_deref() == Some("AUTHENTICATION_ERROR") {
        return Err(SyncError::NeedsSignIn);
    }
    let message = response.reason(key);
    if response.status >= 500
        || matches!(response.status, 408 | 425)
        || crate::error_code(response).as_deref() == Some("INTERNAL_SERVER_ERROR")
    {
        Err(SyncError::Failed(message))
    } else {
        Ok(Outcome::Rejected { message })
    }
}

fn input(field: IssueField) -> &'static str {
    match field {
        IssueField::Title => "title",
        IssueField::Description => "description",
        IssueField::State => "stateId",
        IssueField::Priority => "priority",
        IssueField::Assignee => "assigneeId",
        IssueField::Parent => "parentId",
        IssueField::Project => "projectId",
        IssueField::Milestone => "projectMilestoneId",
        IssueField::Estimate => "estimate",
        // Sent as what was added and taken off.
        IssueField::Labels => "labelIds",
        // Archiving is its own mutation, not a field of the update.
        IssueField::Archived => "archived",
    }
}

fn allow_send(ctx: &Context<'_>, edit: &Edit) -> Result<bool, SyncError> {
    let (id, issue) = edit.ticket();
    Ok(ctx.read(|read| {
        let Some(task) = read.get::<Task>(&id.key())? else { return Ok(false) };
        // Deleting is what an archive sends, and a ticket deleted before its creation went out still is.
        let archiving = matches!(edit, Edit::New(_) | Edit::Issue(IssueEdit { field: IssueField::Archived, .. }));
        if (task.deleted && !archiving) || task.remote.as_ref().and_then(|remote| remote.id.as_deref()) != Some(issue) {
            return Ok(false);
        }
        if let Edit::Relation(edit) = edit {
            // The blocker must still be the issue it was when the edit was queued.
            let blocker = read.get::<Task>(&edit.blocker.key())?;
            let same = blocker.is_some_and(|blocker| {
                blocker.remote.as_ref().and_then(|remote| remote.id.as_deref()) == Some(edit.blocker_issue.as_str())
            });
            if !same {
                return Ok(false);
            }
        }
        connection_on(read, &task)
    })?)
}

const NO_PARENT: &str = "The comment it replies to isn't in Linear";
const GONE_TICKET: &str = "This ticket no longer syncs through this Linear connection";

pub(super) fn send(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    store: &FileStore,
    effect: &Effect,
    ctx: &Context<'_>,
) -> Result<Outcome, SyncError> {
    // The files its texts embed go up first, and the texts then link them there.
    let allowed = || {
        if let Some(outcome) = crate::push_projects::refused(effect, ctx)? {
            return Ok(Some(outcome));
        }
        if let Some(outcome) = crate::push_documents::refused(effect, ctx)? {
            return Ok(Some(outcome));
        }
        match Edit::decode(effect) {
            Some(edit) if !allow_send(ctx, &edit)? => Ok(Some(Outcome::Rejected { message: GONE_TICKET.into() })),
            _ => Ok(None),
        }
    };
    let uploaded = match crate::uploads::upload(http, pacer, key, store, effect, ctx, allowed)? {
        Ok(uploaded) => uploaded,
        Err(outcome) => return Ok(outcome),
    };
    let effect = uploaded.as_ref().unwrap_or(effect);
    if let Some(outcome) = crate::push_projects::send(http, pacer, key, effect, ctx)? {
        return Ok(outcome);
    }
    if let Some(outcome) = crate::push_documents::send(http, pacer, key, effect, ctx)? {
        return Ok(outcome);
    }
    let Some(edit) = Edit::decode(effect) else {
        return Ok(Outcome::Rejected { message: "Unrecognized Linear edit".into() });
    };
    if !allow_send(ctx, &edit)? {
        return Ok(Outcome::Rejected { message: GONE_TICKET.into() });
    }
    let mut parent = None;
    if let Edit::Create(create) = &edit {
        // What waits before it was sent or failed by now.
        let Some(there) = ctx.read(|read| create.parent_there(read))? else {
            return Ok(Outcome::Rejected { message: NO_PARENT.into() });
        };
        parent = there;
    }
    let (operation, query, variables, result) = match &edit {
        Edit::Issue(edit) if edit.field == IssueField::Archived => {
            if edit.value.as_bool() == Some(true) {
                ("IssueArchive", ARCHIVE, json!({"id": edit.issue}), "issueArchive")
            } else {
                ("IssueUnarchive", UNARCHIVE, json!({"id": edit.issue}), "issueUnarchive")
            }
        }
        Edit::New(create) => ("IssueCreate", ISSUE_CREATE, json!({"input": create_input(create)}), "issueCreate"),
        Edit::Issue(edit) => {
            ("IssueUpdate", ISSUE, json!({"id": edit.issue, "input": update_input(edit)}), "issueUpdate")
        }
        Edit::Create(edit) => {
            ("CommentCreate", CREATE, json!({"input": comment_input(edit, effect, parent)}), "commentCreate")
        }
        Edit::Comment(edit) => {
            ("CommentUpdate", UPDATE, json!({"id": edit.comment, "input": {"body": edit.value}}), "commentUpdate")
        }
        Edit::Relation(edit) if edit.value => (
            "IssueRelationCreate",
            RELATION_CREATE,
            json!({"input": {
                "id": edit.remote_id(effect), "issueId": edit.blocker_issue,
                "relatedIssueId": edit.issue, "type": "blocks",
            }}),
            "issueRelationCreate",
        ),
        Edit::Relation(edit) => {
            // A delete names the relation, which only Linear knows: look it up first.
            return delete_relation(http, pacer, key, ctx, effect, edit);
        }
        Edit::Subscriber(edit) => (
            if edit.value { "IssueSubscribe" } else { "IssueUnsubscribe" },
            if edit.value { SUBSCRIBE } else { UNSUBSCRIBE },
            json!({"id": edit.issue, "userId": edit.account}),
            if edit.value { "issueSubscribe" } else { "issueUnsubscribe" },
        ),
    };
    let response = send_http(http, pacer, &request(operation, query, &variables, key), key)?;
    let data = match response.json() {
        Ok(data) => data,
        Err(error) if response.ok() => return Err(SyncError::Failed(error.to_string())),
        Err(_) => Value::Null,
    };
    let result = &data["data"][result];
    if !response.ok() || result["success"] != true {
        let outcome = failure(&response, key)?;
        if let (Edit::New(create), Outcome::Rejected { .. }) = (&edit, &outcome) {
            // The same for an issue: look for the id we gave it.
            return verify_issue(http, pacer, key, ctx, effect, create, outcome);
        }
        if let (Edit::Create(create), Outcome::Rejected { .. }) = (&edit, &outcome) {
            // A create can have committed before its response was lost. Look up
            // our UUID even if the provider did not name the duplicate error.
            return verify_create(http, pacer, key, ctx, effect, create, outcome);
        }
        if let (Edit::Relation(relation), Outcome::Rejected { .. }) = (&edit, &outcome) {
            // A duplicate: the relation is there already, from a send whose answer was lost.
            return verify_relation(http, pacer, key, ctx, effect, relation, outcome);
        }
        return Ok(outcome);
    }
    let action = match edit {
        Edit::New(create) => {
            let Some(issue) = crate::wire::issue(&result["issue"]) else {
                return Err(SyncError::Failed("Linear's answer to the new issue was not understood".into()));
            };
            LinearEditAction::IssueCreated { create, issue }
        }
        Edit::Issue(edit) => LinearEditAction::IssueSent { id: effect.id.clone(), edit },
        Edit::Comment(edit) => LinearEditAction::CommentSent { id: effect.id.clone(), edit },
        Edit::Relation(edit) => LinearEditAction::RelationSent { id: effect.id.clone(), edit },
        Edit::Subscriber(edit) => LinearEditAction::SubscriberSent { id: effect.id.clone(), edit },
        Edit::Create(create) => {
            let id = create.remote_id(effect).to_string();
            let remote = identity(id, &result["comment"]);
            LinearEditAction::CommentCreated { create, remote }
        }
    };
    ctx.apply_effect(effect, &action)?;
    Ok(Outcome::Done)
}

/// A new comment, in reply to `parent` (its id there) if it's a reply. Its id is ours.
fn comment_input(create: &CommentCreate, effect: &Effect, parent: Option<String>) -> Value {
    let mut input = json!({ "id": create.remote_id(effect), "issueId": create.issue, "body": create.body });
    if let Some(parent) = parent {
        input["parentId"] = json!(parent);
    }
    input
}

/// The one field an edit changes. Labels go as what was added and taken off, never as the
/// whole set, so one Linear has that isn't known here stays on the issue.
fn update_input(edit: &IssueEdit) -> Value {
    if edit.field != IssueField::Labels {
        return json!({ input(edit.field): edit.value });
    }
    let ids = |value: &Value| -> Vec<Value> { value.as_array().cloned().unwrap_or_default() };
    let (value, was) = (ids(&edit.value), ids(&edit.was));
    let but = |from: &[Value], other: &[Value]| -> Vec<Value> {
        from.iter().filter(|id| !other.contains(id)).cloned().collect()
    };
    json!({ "addedLabelIds": but(&value, &was), "removedLabelIds": but(&was, &value) })
}

/// The fields of a new issue, those it has none of left out. Its id is ours.
fn create_input(create: &IssueCreate) -> Value {
    let mut input = json!({
        "id": create.id, "teamId": create.team, "title": create.title,
        "description": create.description, "priority": create.priority,
    });
    for (name, value) in [
        ("stateId", &create.state),
        ("assigneeId", &create.assignee),
        ("parentId", &create.parent),
        ("projectId", &create.project),
        ("projectMilestoneId", &create.milestone),
    ] {
        if let Some(value) = value {
            input[name] = json!(value);
        }
    }
    if let Some(estimate) = create.estimate {
        input["estimate"] = json!(estimate);
    }
    if !create.labels.is_empty() {
        input["labelIds"] = json!(create.labels);
    }
    input
}

/// A create can have committed before its response was lost, or be sent twice: the issue we
/// named is there then, and the ticket takes its answer.
fn verify_issue(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    ctx: &Context<'_>,
    effect: &Effect,
    create: &IssueCreate,
    rejected: Outcome,
) -> Result<Outcome, SyncError> {
    let answer = send_http(http, pacer, &request("FindIssue", FIND_ISSUE, &json!({"id": create.id}), key), key)?;
    let data = answer.json().unwrap_or_default();
    if answer.ok()
        && data["data"]["issue"]["id"] == create.id
        && let Some(issue) = crate::wire::issue(&data["data"]["issue"])
    {
        ctx.apply_effect(effect, &LinearEditAction::IssueCreated { create: create.clone(), issue })?;
        Ok(Outcome::AlreadyApplied)
    } else if answer.ok() {
        Ok(rejected)
    } else {
        match failure(&answer, key)? {
            Outcome::Rejected { .. } => Ok(rejected),
            retry => Ok(retry),
        }
    }
}

/// The id of the relation by which `blocker` blocks the issue, when there is one.
fn find_relation(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    edit: &RelationEdit,
) -> Result<Result<Option<String>, Outcome>, SyncError> {
    let answer = send_http(http, pacer, &request("IssueRelations", RELATIONS, &json!({"id": edit.issue}), key), key)?;
    if !answer.ok() {
        return Ok(Err(failure(&answer, key)?));
    }
    Ok(Ok(relation_id(&answer.json().unwrap_or_default(), &edit.blocker_issue)))
}

/// The id of the relation by which `blocker` blocks the issue an `IssueRelations` answer is about.
fn relation_id(data: &Value, blocker: &str) -> Option<String> {
    let nodes = data["data"]["issue"]["inverseRelations"]["nodes"].as_array()?;
    let found = nodes.iter().find(|node| node["type"] == "blocks" && node["issue"]["id"] == blocker)?;
    found["id"].as_str().map(str::to_owned)
}

/// A create Linear refused may be one it already has.
fn verify_relation(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    ctx: &Context<'_>,
    effect: &Effect,
    edit: &RelationEdit,
    rejected: Outcome,
) -> Result<Outcome, SyncError> {
    match find_relation(http, pacer, key, edit)? {
        Ok(Some(_)) => {
            ctx.apply_effect(effect, &LinearEditAction::RelationSent { id: effect.id.clone(), edit: edit.clone() })?;
            Ok(Outcome::AlreadyApplied)
        }
        Ok(None) | Err(Outcome::Rejected { .. }) => Ok(rejected),
        Err(retry) => Ok(retry),
    }
}

fn delete_relation(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    ctx: &Context<'_>,
    effect: &Effect,
    edit: &RelationEdit,
) -> Result<Outcome, SyncError> {
    let sent = || LinearEditAction::RelationSent { id: effect.id.clone(), edit: edit.clone() };
    let id = match find_relation(http, pacer, key, edit)? {
        Ok(Some(id)) => id,
        Ok(None) => {
            // Already gone there.
            ctx.apply_effect(effect, &sent())?;
            return Ok(Outcome::AlreadyApplied);
        }
        Err(outcome) => return Ok(outcome),
    };
    let request = request("IssueRelationDelete", RELATION_DELETE, &json!({"id": id}), key);
    let response = send_http(http, pacer, &request, key)?;
    let data = match response.json() {
        Ok(data) => data,
        Err(error) if response.ok() => return Err(SyncError::Failed(error.to_string())),
        Err(_) => Value::Null,
    };
    if !response.ok() || data["data"]["issueRelationDelete"]["success"] != true {
        return failure(&response, key);
    }
    ctx.apply_effect(effect, &sent())?;
    Ok(Outcome::Done)
}

fn identity(id: String, comment: &Value) -> RemoteId {
    RemoteId { id: Some(id), url: comment["url"].as_str().map(str::to_owned) }
}

fn verify_create(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    ctx: &Context<'_>,
    effect: &Effect,
    create: &CommentCreate,
    rejected: Outcome,
) -> Result<Outcome, SyncError> {
    let id = create.remote_id(effect).to_string();
    let answer = send_http(http, pacer, &request("FindComment", COMMENT, &json!({"id": id}), key), key)?;
    let data = answer.json().unwrap_or_default();
    let comment = &data["data"]["comment"];
    if answer.ok() && comment["id"] == id && comment["issue"]["id"] == create.issue {
        let remote = identity(id, comment);
        ctx.apply_effect(effect, &LinearEditAction::CommentCreated { create: create.clone(), remote })?;
        Ok(Outcome::AlreadyApplied)
    } else if answer.ok() {
        Ok(rejected)
    } else {
        match failure(&answer, key)? {
            Outcome::Rejected { .. } => Ok(rejected),
            retry => Ok(retry),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_use_the_provider_delay_and_permanent_refusals_do_not_retry() {
        let mut response = Response::new(429, include_str!("../tests/fixtures/ratelimited.json"));
        response.retry_after = Some(17);
        assert_eq!(
            failure(&response, "key"),
            Ok(Outcome::RetryAfter { delay: Duration::from_secs(17), message: LIMITED.into() })
        );
        response.status = 400;
        response.retry_after = None;
        assert_eq!(
            failure(&response, "key"),
            Ok(Outcome::RetryAfter { delay: Duration::from_secs(60), message: LIMITED.into() })
        );
        response.status = 403;
        response.body = include_str!("../tests/fixtures/mutation_rejected.json").into();
        assert!(matches!(failure(&response, "key"), Ok(Outcome::Rejected { .. })));
        response.status = 503;
        assert!(matches!(failure(&response, "key"), Err(SyncError::Failed(_))));
    }

    #[test]
    fn a_duplicate_create_is_a_refusal_the_verify_lookup_settles() {
        let response = Response::new(400, include_str!("../tests/fixtures/issue_create_duplicate.json"));
        assert!(matches!(failure(&response, "key"), Ok(Outcome::Rejected { .. })));
    }

    fn fixture(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn a_relation_is_found_by_its_blocker_and_a_missing_one_is_none() {
        let relations = fixture(include_str!("../tests/fixtures/issue_relations.json"));
        assert_eq!(relation_id(&relations, "iss-2").as_deref(), Some("rel-1"));
        // A relation of another kind, or by another issue, isn't it.
        assert_eq!(relation_id(&relations, "iss-9"), None);
        assert_eq!(relation_id(&relations, "iss-3"), None);
        assert_eq!(relation_id(&Value::Null, "iss-2"), None);
    }

    #[test]
    fn the_answers_to_relation_and_subscription_mutations_are_successes_and_a_duplicate_is_a_refusal() {
        for (file, name) in [
            (include_str!("../tests/fixtures/issue_relation_create.json"), "issueRelationCreate"),
            (include_str!("../tests/fixtures/issue_relation_delete.json"), "issueRelationDelete"),
            (include_str!("../tests/fixtures/issue_subscribe.json"), "issueSubscribe"),
            (include_str!("../tests/fixtures/issue_unsubscribe.json"), "issueUnsubscribe"),
        ] {
            assert_eq!(fixture(file)["data"][name]["success"], true, "{name}");
        }
        let response = Response::new(400, include_str!("../tests/fixtures/issue_relation_create_duplicate.json"));
        assert!(matches!(failure(&response, "key"), Ok(Outcome::Rejected { .. })));
    }

    #[test]
    fn what_linear_answers_to_a_create_or_a_lookup_is_the_ticket() {
        for fixture in
            [include_str!("../tests/fixtures/issue_create.json"), include_str!("../tests/fixtures/issue_by_id.json")]
        {
            let data: Value = serde_json::from_str(fixture).unwrap();
            let node = data["data"].as_object().and_then(|data| data.values().next()).unwrap();
            let node = if node.get("issue").is_some() { &node["issue"] } else { &data["data"]["issue"] };
            let ticket = crate::wire::issue(node).unwrap();
            assert!(ticket.key.starts_with("WW-"));
        }
    }

    fn create(project: Option<&str>, milestone: Option<&str>, estimate: Option<u32>) -> IssueCreate {
        IssueCreate {
            task: TaskId(1),
            id: "11111111-1111-4111-8111-111111111111".into(),
            team: "team-ww".into(),
            title: "Sign documents".into(),
            description: "Why".into(),
            state: None,
            priority: 3,
            assignee: None,
            parent: None,
            project: project.map(str::to_owned),
            milestone: milestone.map(str::to_owned),
            estimate,
            labels: Vec::new(),
        }
    }

    #[test]
    fn a_new_issue_is_sent_with_its_project_milestone_and_estimate() {
        let input = create_input(&create(Some("proj-1"), Some("ms-1"), Some(2)));
        assert_eq!(
            (input["projectId"].as_str(), input["projectMilestoneId"].as_str(), input["estimate"].as_u64()),
            (Some("proj-1"), Some("ms-1"), Some(2))
        );
        // Left out when it has none.
        let input = create_input(&create(None, None, None));
        assert!(input.get("projectMilestoneId").is_none() && input.get("estimate").is_none());
    }

    #[test]
    fn labels_are_sent_as_what_was_added_and_removed() {
        let edit: IssueEdit = serde_json::from_value(json!({
            "task": "h1", "issue": "i", "field": "labels", "value": ["b", "c"], "was": ["a", "b"],
            "previous": [], "local": [],
        }))
        .unwrap();
        assert_eq!(update_input(&edit), json!({"addedLabelIds": ["c"], "removedLabelIds": ["a"]}));
    }

    #[test]
    fn an_edit_sends_the_milestone_and_the_estimate_as_linear_names_them() {
        assert_eq!(input(IssueField::Milestone), "projectMilestoneId");
        assert_eq!(input(IssueField::Estimate), "estimate");
    }
}
