//! What reviewing a pull request here sends to GitHub: the outbox effects the review's changes
//! queue in the transaction that makes them, what an acknowledgement writes back (the ids GitHub
//! gave), and what the screen shows of what hasn't gone out. The sending itself is
//! `ar-github`'s.
//!
//! The operator's own comments, replies, verdicts and resolves go by themselves. A bot's or
//! agent's go only when it said they're for the operator (`Op::ForOperator`), as the operator's
//! (the token is theirs), without a prefix. Merging and closing are the operator's alone.
//! A private comment ([`crate::model::ThreadComment::private`]) never goes, nor does a later edit
//! of it, its images, or resolving a thread it started: nothing here queues any of them.
//! Everything else is sent as it was written here; each body that goes ends with a hidden marker
//! (`<!-- agent-hub:<nonce> -->`), which is how a send that may have gone out already is found.

use ar_data::sync::{RemoteField, Unsent};
use ar_data::{Action, Actor as DataActor, Error, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::publish::{BRANCH_PUSH, CREATE, GIT_PUSH};
use crate::PullRequestHost;
use crate::connection::{Connection, connection, repo_sync_off};
use crate::data::invalid;
use crate::model::{CommentThread, PullRequestChange, ThreadComment, Verdict};
use crate::pull_request::{PullRequest, PullRequestId};
use crate::remote::{Host, RemoteId};
use crate::tasks::{Op, Tasks};

/// The connector, and so the outbox's name for GitHub.
pub const GITHUB: &str = "github";

pub const COMMENT: &str = "pr.comment";
pub const REVIEW: &str = "pr.review";
pub const REQUEST_REVIEWER: &str = "pr.request_reviewer";
pub const REPLY: &str = "pr.thread.reply";
pub const RESOLVE: &str = "pr.thread.resolve";
pub const UNRESOLVE: &str = "pr.thread.unresolve";
pub const MERGE: &str = "pr.merge";
pub const CLOSE: &str = "pr.close";
/// A new title or description for the pull request.
pub const EDIT: &str = "pr.edit";
/// A rewritten comment, or an answer's note.
pub const COMMENT_EDIT: &str = "pr.comment.edit";
pub const COMMENT_DELETE: &str = "pr.comment.delete";

const MARKER: &str = "<!-- agent-hub:";

/// `body` with the hidden marker for `nonce` after it.
pub fn with_marker(body: &str, nonce: &str) -> String {
    let marker = format!("{MARKER}{nonce} -->");
    if body.trim().is_empty() { marker } else { format!("{}\n\n{marker}", body.trim_end()) }
}

/// `text` without the hidden marker, and the nonce it carried.
pub fn split_marker(text: &str) -> (String, Option<String>) {
    let Some(start) = text.find(MARKER) else { return (text.to_owned(), None) };
    let rest = &text[start + MARKER.len()..];
    let Some(end) = rest.find("-->") else { return (text.to_owned(), None) };
    let nonce = rest[..end].trim().to_owned();
    let mut clean = String::from(text[..start].trim_end());
    clean.push_str(rest[end + 3..].trim_end());
    (clean.trim_end().to_owned(), Some(nonce))
}

/// Where on GitHub a push goes: the pull request, as it was when the change was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub review: PullRequestId,
    /// The pull request's node id.
    pub pr: String,
    /// `owner/name`.
    pub scope: String,
    pub number: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentPush {
    pub target: Target,
    pub nonce: String,
    pub body: String,
    /// When it was written here, which finds it again.
    pub at: i64,
}

/// A thread a review starts, on the lines GitHub names them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewThread {
    /// Its number here.
    pub n: u64,
    pub path: String,
    /// None for a whole file.
    pub line: Option<u32>,
    pub start_line: Option<u32>,
    /// `LEFT` or `RIGHT`.
    pub side: String,
    pub start_side: Option<String>,
    pub body: String,
}

/// A reply to a thread, by its number here: its node id is read when it's sent, since a thread
/// started by the review before it has none until that goes out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub thread: u64,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPush {
    pub target: Target,
    pub nonce: String,
    /// `APPROVE`, `REQUEST_CHANGES` or `COMMENT`.
    pub event: String,
    pub body: String,
    pub at: i64,
    /// The commit it was written on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub threads: Vec<NewThread>,
    pub replies: Vec<Reply>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyPush {
    pub target: Target,
    pub nonce: String,
    pub thread: u64,
    pub body: String,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatePush {
    pub target: Target,
    pub thread: u64,
    pub resolved: bool,
    /// What it was before this, here.
    pub was: bool,
}

/// The pull request's title or description rewritten: one change a field, so a pull can retire each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditPush {
    pub target: Target,
    /// `title` or `summary`.
    pub field: String,
    pub text: String,
    /// What it said here before.
    pub was: String,
}

/// Which kind of comment on GitHub a push rewrites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentKind {
    /// A comment on the pull request's conversation.
    Issue,
    /// A comment in a thread on a file.
    Review,
    /// The note of a submitted review: it can be rewritten, not deleted.
    Round,
}

/// A comment rewritten or deleted (the effect's kind says which).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentEditPush {
    pub target: Target,
    pub kind: CommentKind,
    /// Its node id on GitHub.
    pub id: String,
    /// What it says now; empty when deleted.
    pub body: String,
    /// What it said here before.
    pub was: String,
}

/// A GitHub user to ask for a review. The note, if any, stays here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerPush {
    pub target: Target,
    pub party: crate::Party,
    pub login: String,
}

/// A merge or a close.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Land {
    pub target: Target,
    /// The commit that was merged, so a push in between isn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// Whether the change goes to GitHub: the operator's own does, and so does a bot's or agent's
/// that the operator asked to have posted. The rest stay here.
pub fn sent_to_host(actor: &crate::Actor, for_operator: bool) -> bool {
    for_operator || matches!(actor, crate::Actor::Operator)
}

/// The field a pull request's title (`title`) or description (`summary`) is kept in.
pub(super) fn text_field(review: PullRequestId, field: &str) -> RemoteField {
    RemoteField::new::<PullRequest>(review.key(), field)
}

/// The field the text of comment `node` on GitHub is kept in.
pub(super) fn body_field(review: PullRequestId, node: &str) -> RemoteField {
    RemoteField::new::<PullRequest>(review.key(), format!("comment.{node}.body"))
}

pub(super) fn state_field(review: PullRequestId, thread: u64) -> RemoteField {
    RemoteField::new::<PullRequest>(review.key(), format!("thread.{thread}.resolved"))
}

/// The connection a review on GitHub syncs through, if it's on for its repo.
pub fn linked(read: &Reader<'_>, review: &PullRequest) -> Result<Option<Connection>, Error> {
    let Some(remote) = review.remote.as_ref().filter(|remote| remote.host == Host::Github && remote.id.is_some())
    else {
        return Ok(None);
    };
    let off = repo_sync_off(read)?;
    Ok(connection(read, Host::Github)?.filter(|conn| {
        conn.on && conn.id == remote.connection && !review.repo.as_ref().is_some_and(|repo| off.contains(repo))
    }))
}

pub fn connection_on(read: &Reader<'_>, review: &PullRequest) -> Result<bool, Error> {
    Ok(linked(read, review)?.is_some())
}

fn require_connection(read: &Reader<'_>, review: &PullRequest) -> Result<(), Refused> {
    linked(read, review).map_err(invalid)?.map(|_| ()).ok_or_else(|| {
        Refused::NotAllowed(
            "Turn on GitHub for this repo in Settings → Integrations to act on its pull requests".into(),
        )
    })
}

fn target(review: &PullRequest) -> Result<Target, Refused> {
    let remote = review.remote.as_ref();
    Ok(Target {
        review: review.id,
        pr: remote.and_then(|remote| remote.id.clone()).ok_or_else(|| Refused::Invalid("No pull request".into()))?,
        scope: remote.and_then(|remote| remote.scope.clone()).unwrap_or_default(),
        number: review.request.hosted.as_ref().map_or(0, |pr| pr.number),
    })
}

pub(super) fn nonce() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Refused> {
    serde_json::from_value(value).map_err(|error| Refused::Invalid(error.to_string()))
}

fn verdict_event(verdict: &Verdict) -> Option<&'static str> {
    match verdict {
        Verdict::Approved => Some("APPROVE"),
        Verdict::ChangesRequested => Some("REQUEST_CHANGES"),
        Verdict::Commented => Some("COMMENT"),
        _ => None,
    }
}

/// What a change added to a review that goes to GitHub: nothing private is in it.
struct Added<'a> {
    comments: Vec<(i64, &'a str)>,
    threads: Vec<&'a CommentThread>,
    replies: Vec<(u64, &'a ThreadComment)>,
    flips: Vec<(u64, bool, bool)>,
}

impl Added<'_> {
    fn is_empty(&self) -> bool {
        self.comments.is_empty() && self.threads.is_empty() && self.replies.is_empty() && self.flips.is_empty()
    }
}

fn added<'a>(before: &PullRequest, after: &'a PullRequest) -> Added<'a> {
    let said = |review: &PullRequest| {
        review.request.timeline.iter().filter(|event| matches!(event.what, PullRequestChange::Comment { .. })).count()
    };
    let comments = after
        .request
        .timeline
        .iter()
        .filter_map(|event| match &event.what {
            PullRequestChange::Comment { text, private, .. } => Some((event.at, text.as_str(), *private)),
            _ => None,
        })
        .skip(said(before))
        .filter(|(_, _, private)| !private)
        .map(|(at, text, _)| (at, text))
        .collect();
    let mut added = Added { comments, threads: Vec::new(), replies: Vec::new(), flips: Vec::new() };
    for thread in after.request.threads.iter().filter(|thread| !thread.is_private()) {
        let Some(old) = before.request.thread(thread.id) else {
            added.threads.push(thread);
            continue;
        };
        let new = thread.comments.iter().skip(old.comments.len());
        added.replies.extend(new.filter(|comment| !comment.private).map(|comment| (thread.id, comment)));
        if old.resolved != thread.resolved {
            added.flips.push((thread.id, thread.resolved, old.resolved));
        }
    }
    added
}

pub(super) fn new_thread(thread: &CommentThread) -> NewThread {
    let side = |old: bool| if old { "LEFT" } else { "RIGHT" }.to_owned();
    let lines = thread.lines();
    NewThread {
        n: thread.id,
        path: thread.path.clone().unwrap_or_default(),
        line: lines.map(|lines| lines.line),
        start_line: lines.filter(|lines| lines.start_line != lines.line).map(|lines| lines.start_line),
        side: side(lines.map_or(thread.old_side, |lines| lines.old_side)),
        start_side: lines.filter(|lines| lines.start_line != lines.line).map(|lines| side(lines.start_old_side)),
        body: thread.comments.first().map_or_else(String::new, |comment| comment.text.clone()),
    }
}

/// Queues what `op` (made by `actor`) changed on a pull request from GitHub, from the reviews
/// as they were before it and after.
pub(crate) fn queue(
    tx: &mut Tx<'_>,
    before: &Tasks,
    after: &Tasks,
    op: &Op,
    actor: &crate::Actor,
) -> Result<(), Refused> {
    let for_operator = matches!(op, Op::ForOperator(_));
    match op.unwrapped() {
        Op::AddReviewer { id, party, .. } => {
            let Some(review) = after.review(*id).filter(|r| r.host() == PullRequestHost::Github) else { return Ok(()) };
            return queue_reviewer(tx, review, party, sent_to_host(actor, for_operator));
        }
        Op::EditReview { id, .. } => {
            let (Some(old), Some(new)) = (before.review(*id), after.review(*id)) else { return Ok(()) };
            return queue_edit(tx, old, new, sent_to_host(actor, for_operator));
        }
        Op::EditReviewComment { id, comment, .. } => {
            let (Some(old), Some(new)) = (before.review(*id), after.review(*id)) else { return Ok(()) };
            return queue_comment_edit(tx, old, new, *comment, sent_to_host(actor, for_operator));
        }
        _ => {}
    }
    let (Op::ReviewComment { id, .. } | Op::Answer { id, .. }) = op.unwrapped() else { return Ok(()) };
    let (Some(old), Some(new)) = (before.review(*id), after.review(*id)) else { return Ok(()) };
    if new.host() != PullRequestHost::Github {
        return Ok(());
    }
    let new_added = added(old, new);
    let sent = sent_to_host(actor, for_operator);
    if !sent {
        // A resolve that stays here is one the next pull takes back.
        if !new_added.flips.is_empty() {
            return Err(Refused::NotAllowed(
                "Resolving goes to GitHub: set for_operator, or leave it to the operator".into(),
            ));
        }
        return Ok(());
    }
    // The round just answered, unless all of it stays here.
    let round = matches!(op.unwrapped(), Op::Answer { .. })
        .then(|| {
            new.request.timeline.iter().rev().find_map(|event| match &event.what {
                PullRequestChange::Submitted { verdict, comment, remote: None, private, .. } => {
                    Some((event.at, verdict, comment.clone().unwrap_or_default(), *private))
                }
                _ => None,
            })
        })
        .flatten()
        .filter(|(_, _, _, private)| !private);
    // What's private needs no connection.
    if round.is_none() && new_added.is_empty() {
        return Ok(());
    }
    require_connection(&tx.read(), new)?;
    let target = target(new)?;
    let head = new.request.snapshot.as_ref().map(|snapshot| snapshot.head.clone());
    #[allow(clippy::single_match_else)] // Answer is a round; every other op is the same kind of comment
    match op.unwrapped() {
        Op::Answer { .. } => {
            if let Some((at, verdict, body, _)) = round {
                let Some(event) = verdict_event(verdict) else { return Ok(()) };
                let push = ReviewPush {
                    target: target.clone(),
                    nonce: nonce(),
                    event: event.into(),
                    body,
                    at,
                    head,
                    threads: new_added.threads.iter().map(|thread| new_thread(thread)).collect(),
                    replies: new_added
                        .replies
                        .iter()
                        .map(|(thread, comment)| Reply { thread: *thread, body: comment.text.clone() })
                        .collect(),
                };
                tx.effect(GITHUB, REVIEW, json!(push));
            }
        }
        _ => {
            for (at, text) in &new_added.comments {
                let push = CommentPush { target: target.clone(), nonce: nonce(), body: (*text).to_owned(), at: *at };
                tx.effect(GITHUB, COMMENT, json!(push));
            }
            // A thread started on a line outside a round goes as a review of its own.
            for thread in &new_added.threads {
                let push = ReviewPush {
                    target: target.clone(),
                    nonce: nonce(),
                    event: "COMMENT".into(),
                    body: String::new(),
                    at: thread.comments.first().map_or(0, |comment| comment.at),
                    head: head.clone(),
                    threads: vec![new_thread(thread)],
                    replies: Vec::new(),
                };
                tx.effect(GITHUB, REVIEW, json!(push));
            }
            for (thread, comment) in &new_added.replies {
                let push = ReplyPush {
                    target: target.clone(),
                    nonce: nonce(),
                    thread: *thread,
                    body: comment.text.clone(),
                    at: comment.at,
                };
                tx.effect(GITHUB, REPLY, json!(push));
            }
        }
    }
    for (thread, resolved, was) in new_added.flips {
        queue_state(tx, &target, thread, resolved, was)?;
    }
    Ok(())
}

/// Queues the new title and description of a pull request from GitHub, each as the field edit it is.
fn queue_edit(tx: &mut Tx<'_>, old: &PullRequest, new: &PullRequest, sent: bool) -> Result<(), Refused> {
    if new.host() != PullRequestHost::Github || !sent {
        return Ok(());
    }
    let changes = [("title", &old.title, &new.title), ("summary", &old.request.summary, &new.request.summary)];
    if changes.iter().all(|(_, was, text)| was == text) {
        return Ok(());
    }
    require_connection(&tx.read(), new)?;
    let target = target(new)?;
    for (field, was, text) in changes {
        if was == text {
            continue;
        }
        let key = text_field(new.id, field);
        let edits = tx.unsent_field_edits(GITHUB, &key).map_err(invalid)?;
        let was = edits.last().and_then(|last| last.value.as_str().map(str::to_owned)).unwrap_or_else(|| was.clone());
        let push = EditPush { target: target.clone(), field: field.into(), text: text.clone(), was };
        tx.sync_field_effect(GITHUB, EDIT, json!(push), key, json!(text));
    }
    Ok(())
}

/// Queues the rewrite or deletion of one comment that's on GitHub. One that was never sent
/// stays here (a bot's, say), and one still being sent can't be rewritten until it's there.
fn queue_comment_edit(
    tx: &mut Tx<'_>,
    old: &PullRequest,
    new: &PullRequest,
    comment: crate::pull_request_edit::CommentRef,
    sent: bool,
) -> Result<(), Refused> {
    use crate::pull_request_edit::CommentRef;
    // A private comment is only here, whatever is done to it.
    if new.host() != PullRequestHost::Github || old.request.comment_is_private(comment) {
        return Ok(());
    }
    // What the comment was, and what it says now: none for a comment deleted or a thread gone.
    let (kind, remote, was, now) = match comment {
        CommentRef::Thread { thread, index } => {
            let Some(was) = old.request.thread(thread).and_then(|thread| thread.comments.get(index)) else {
                return Ok(());
            };
            let now = new.request.thread(thread).and_then(|thread| thread.comments.get(index));
            (
                CommentKind::Review,
                was.remote.clone(),
                was.text.clone(),
                now.filter(|c| !c.deleted).map(|c| c.text.clone()),
            )
        }
        CommentRef::Overview { .. } | CommentRef::Answer { .. } => {
            let event = |review: &PullRequest| {
                let request = &review.request;
                (0..request.timeline.len())
                    .find(|&i| request.event_ref(i) == Some(comment))
                    .map(|i| request.timeline[i].what.clone())
            };
            match (event(old), event(new)) {
                (Some(PullRequestChange::Comment { text, remote, .. }), Some(now)) => {
                    let now = match now {
                        PullRequestChange::Comment { text, deleted: false, .. } => Some(text),
                        _ => None,
                    };
                    (CommentKind::Issue, remote, text, now)
                }
                (
                    Some(PullRequestChange::Submitted { comment: was, remote, .. }),
                    Some(PullRequestChange::Submitted { comment: now, .. }),
                ) => (CommentKind::Round, remote, was.unwrap_or_default(), Some(now.unwrap_or_default())),
                _ => return Ok(()),
            }
        }
    };
    if now.as_deref() == Some(was.as_str()) {
        return Ok(());
    }
    let Some(node) = remote.and_then(|remote| remote.id) else {
        // Not on GitHub: either on its way there, or it never goes.
        let waiting = Outgoing::of(&tx.read(), new.id).map_err(invalid)?;
        let sending = match comment {
            CommentRef::Thread { thread, index } => old
                .request
                .thread(thread)
                .and_then(|thread| thread.comments.get(index))
                .and_then(|said| waiting.in_thread(thread, Some(said.at), &said.text)),
            CommentRef::Overview { at, .. } => waiting.comment(at, &was),
            CommentRef::Answer { at, .. } => waiting.round(at),
        };
        if sending.is_some() {
            return Err(Refused::NotAllowed(
                "That comment is still being sent to GitHub: try again in a moment".into(),
            ));
        }
        return Ok(());
    };
    if !sent {
        return Err(Refused::NotAllowed(
            "That comment is on GitHub: set for_operator to change it there, or leave it to the operator".into(),
        ));
    }
    require_connection(&tx.read(), new)?;
    let key = body_field(new.id, &node);
    let edits = tx.unsent_field_edits(GITHUB, &key).map_err(invalid)?;
    let was = edits.last().and_then(|last| last.value.as_str().map(str::to_owned)).unwrap_or(was);
    // A submitted review can't be deleted: its note is emptied.
    let deleting = now.is_none() && kind != CommentKind::Round;
    let body = now.unwrap_or_default();
    let value = if deleting { Value::Null } else { json!(body) };
    let push = CommentEditPush { target: target(new)?, kind, id: node, body, was };
    tx.sync_field_effect(GITHUB, if deleting { COMMENT_DELETE } else { COMMENT_EDIT }, json!(push), key, value);
    Ok(())
}

fn queue_reviewer(tx: &mut Tx<'_>, review: &PullRequest, party: &crate::Party, sent: bool) -> Result<(), Refused> {
    let crate::Party::Person { id } = party else { return Ok(()) };
    if !sent {
        return Err(Refused::NotAllowed(
            "A review request for a person goes to GitHub: set for_operator, or leave it to the operator".into(),
        ));
    }
    require_connection(&tx.read(), review)?;
    let login = tx
        .read()
        .get::<crate::people::Person>(id)
        .map_err(invalid)?
        .filter(|person| person.active)
        .and_then(|person| person.account(Host::Github)?.login.clone())
        .ok_or_else(|| Refused::Invalid("Choose a reviewer with a GitHub account".into()))?;
    let push = ReviewerPush { target: target(review)?, party: party.clone(), login };
    tx.effect(GITHUB, REQUEST_REVIEWER, json!(push));
    Ok(())
}

fn queue_state(tx: &mut Tx<'_>, target: &Target, thread: u64, resolved: bool, was: bool) -> Result<(), Refused> {
    let field = state_field(target.review, thread);
    let edits = tx.unsent_field_edits(GITHUB, &field).map_err(invalid)?;
    let from = edits.last().map_or(json!(was), |last| last.value.clone());
    if from == json!(resolved) {
        return Ok(());
    }
    let push = StatePush { target: target.clone(), thread, resolved, was: from.as_bool().unwrap_or(was) };
    let kind = if resolved { RESOLVE } else { UNRESOLVE };
    tx.sync_field_effect(GITHUB, kind, json!(push), field, json!(resolved));
    Ok(())
}

/// What an effect of GitHub's is about, as a review shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub id: String,
    pub kind: String,
    pub failed: bool,
    pub running: bool,
    pub error: Option<String>,
    pub payload: Value,
}

/// The connectors with something to send of a pull request: GitHub's, and the one that pushes its branch.
const CONNECTORS: [&str; 2] = [GITHUB, GIT_PUSH];

/// Effect `id`, if it still waits to go out of a pull request, by whichever of them.
pub fn unsent_effect(read: &Reader<'_>, id: &str) -> Result<Option<Unsent>, Error> {
    for connector in CONNECTORS {
        if let Some(found) = read.unsent_effect(connector, id)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// What waits to go out of pull requests.
pub fn unsent(read: &Reader<'_>) -> Result<Vec<Unsent>, Error> {
    Ok(CONNECTORS.map(|connector| read.unsent(connector)).into_iter().collect::<Result<Vec<_>, _>>()?.concat())
}

/// What hasn't gone out from a review yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outgoing {
    pub rows: Vec<Waiting>,
}

/// How an item that's waiting to go out shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Sending,
    /// GitHub refused it, or it couldn't be sent: it stays here.
    NotSent,
}

impl Outgoing {
    pub fn of(read: &Reader<'_>, review: PullRequestId) -> Result<Self, Error> {
        let key = review.key();
        let rows = unsent(read)?
            .into_iter()
            .filter(|row| row.effect.payload["target"]["review"].as_str() == Some(key.as_str()))
            .map(|Unsent { effect, error, failed, running }| Waiting {
                id: effect.id,
                kind: effect.kind,
                failed,
                running,
                error,
                payload: effect.payload,
            })
            .collect();
        Ok(Self { rows })
    }

    fn mark(row: &Waiting) -> Mark {
        if row.failed { Mark::NotSent } else { Mark::Sending }
    }

    fn about(&self, kind: &str) -> Option<&Waiting> {
        self.rows.iter().find(|row| row.kind == kind)
    }

    /// The merge that's waiting to go out, if there is one.
    pub fn merging(&self) -> Option<Mark> {
        self.about(MERGE).map(Self::mark)
    }

    pub fn closing(&self) -> Option<Mark> {
        self.about(CLOSE).map(Self::mark)
    }

    /// Whether it's being published to GitHub, or that failed.
    pub fn publishing(&self) -> Option<&Waiting> {
        self.about(BRANCH_PUSH).or_else(|| self.about(CREATE))
    }

    /// The conversation comment written at `at`.
    pub fn comment(&self, at: i64, text: &str) -> Option<Mark> {
        self.rows
            .iter()
            .find(|row| row.kind == COMMENT && row.payload["at"] == at && row.payload["body"] == text)
            .map(Self::mark)
    }

    /// A reply written at `at` in thread `thread`, or a thread (`at` none) its round or comment started.
    pub fn in_thread(&self, thread: u64, at: Option<i64>, text: &str) -> Option<Mark> {
        self.rows
            .iter()
            .find(|row| match row.kind.as_str() {
                REPLY => row.payload["thread"] == thread && Some(&row.payload["at"]) == at.map(Value::from).as_ref(),
                REVIEW => {
                    row.payload["replies"]
                        .as_array()
                        .is_some_and(|replies| replies.iter().any(|r| r["thread"] == thread && r["body"] == text))
                        || row.payload["threads"]
                            .as_array()
                            .is_some_and(|threads| threads.iter().any(|t| t["n"] == thread))
                }
                _ => false,
            })
            .map(Self::mark)
    }

    /// The round answered at `at`.
    pub fn round(&self, at: i64) -> Option<Mark> {
        self.rows.iter().find(|row| row.kind == REVIEW && row.payload["at"] == at).map(Self::mark)
    }

    pub fn failed(&self) -> impl Iterator<Item = &Waiting> {
        self.rows.iter().filter(|row| row.failed)
    }
}

/// What waits to go out of every review, by review.
pub fn all_outgoing(read: &Reader<'_>) -> Result<std::collections::BTreeMap<PullRequestId, Outgoing>, Error> {
    let mut all = std::collections::BTreeMap::<PullRequestId, Outgoing>::new();
    for Unsent { effect, error, failed, running } in unsent(read)? {
        let Some(review) = effect.payload["target"]["review"].as_str().and_then(|key| key.parse().ok()) else {
            continue;
        };
        all.entry(review).or_default().rows.push(Waiting {
            id: effect.id,
            kind: effect.kind,
            failed,
            running,
            error,
            payload: effect.payload,
        });
    }
    Ok(all)
}

/// The kinds a view of what waits to go out follows.
pub const KINDS: &[&str] = &[Unsent::KIND];

/// Where thread `n` of `review` is on GitHub, read when a push is sent.
pub fn thread_remote(review: &PullRequest, n: u64) -> Option<String> {
    review.request.thread(n)?.remote.as_ref()?.id.clone()
}

/// The merge method GitHub's repository settings allow, as the wire names it: squash where it
/// can, else a merge commit, else a rebase.
pub fn merge_method(squash: bool, merge: bool, rebase: bool) -> Option<&'static str> {
    if squash {
        Some("SQUASH")
    } else if merge {
        Some("MERGE")
    } else if rebase {
        Some("REBASE")
    } else {
        None
    }
}

/// Actions on what's sent to GitHub: the operator's, and what the connector acknowledges.
#[derive(Debug)]
pub enum GithubEditAction {
    Retry {
        id: String,
    },
    Discard {
        id: String,
    },
    /// Merges the pull request of `review` on GitHub (the operator's alone).
    Merge {
        review: PullRequestId,
    },
    Close {
        review: PullRequestId,
    },
    CommentSent {
        push: CommentPush,
        remote: RemoteId,
    },
    ReplySent {
        push: ReplyPush,
        remote: RemoteId,
    },
    /// The round, each thread it started (its node and its first comment), and each reply, in the push's order.
    ReviewSent {
        push: ReviewPush,
        round: RemoteId,
        threads: Vec<(u64, RemoteId, RemoteId)>,
        replies: Vec<RemoteId>,
    },
    StateSent {
        id: String,
        push: StatePush,
    },
    /// A merge or a close went out; the next pull is what changes the review.
    Landed {
        review: PullRequestId,
    },
    ReviewerRequested {
        review: PullRequestId,
    },
    /// A title, a description or a comment was rewritten or deleted on GitHub; the next pull reads it back.
    Rewritten {
        review: PullRequestId,
    },
}

impl Action for GithubEditAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Retry { .. } => "github.retry",
            Self::Discard { .. } => "github.discard",
            Self::Merge { .. } => "github.merge",
            Self::Close { .. } => "github.close",
            _ => "github.sent",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let acknowledging =
            !matches!(self, Self::Retry { .. } | Self::Discard { .. } | Self::Merge { .. } | Self::Close { .. });
        let allowed = if acknowledging {
            matches!(tx.actor(), DataActor::Connector { name } if name == GITHUB)
        } else {
            matches!(tx.actor(), DataActor::Operator | DataActor::App)
        };
        if !allowed {
            return Err(Refused::NotAllowed("This GitHub action isn't available to this actor".into()));
        }
        // What goes out is read back at once, which is what ties it to what GitHub made of it.
        let sent = match self {
            Self::CommentSent { push, .. } => Some(push.target.review),
            Self::ReplySent { push, .. } => Some(push.target.review),
            Self::ReviewSent { push, .. } => Some(push.target.review),
            Self::StateSent { push, .. } => Some(push.target.review),
            Self::Landed { review } | Self::Rewritten { review } | Self::ReviewerRequested { review } => Some(*review),
            _ => None,
        };
        if let Some(review) = sent {
            tx.put(&super::pull_requests::RefreshPullRequest { review, at: tx.now() });
        }
        match self {
            Self::Retry { id } => {
                let row = unsent_effect(&tx.read(), id).map_err(invalid)?;
                tx.retry_unsent(row.as_ref().map_or(GITHUB, |row| &row.effect.connector), id)
            }
            Self::Discard { id } => discard(tx, id),
            Self::Merge { review } => land(tx, *review, MERGE),
            Self::Close { review } => land(tx, *review, CLOSE),
            Self::CommentSent { push, remote } => edit(tx, push.target.review, |review| {
                for event in &mut review.request.timeline {
                    if let PullRequestChange::Comment { text, remote: saved @ None, private: false, .. } =
                        &mut event.what
                        && event.at == push.at
                        && *text == push.body
                    {
                        *saved = Some(remote.clone());
                        return true;
                    }
                }
                false
            }),
            Self::ReplySent { push, remote } => {
                edit(tx, push.target.review, |review| reply_sent(review, push.thread, &push.body, remote))
            }
            Self::ReviewSent { push, round, threads, replies } => edit(tx, push.target.review, |review| {
                let mut changed = false;
                for event in &mut review.request.timeline {
                    if let PullRequestChange::Submitted { remote: saved @ None, private: false, .. } = &mut event.what
                        && event.at == push.at
                    {
                        *saved = Some(round.clone());
                        changed = true;
                        break;
                    }
                }
                for (n, node, first) in threads {
                    if let Some(thread) = review.request.threads.iter_mut().find(|thread| thread.id == *n)
                        && thread.remote.is_none()
                        && !thread.is_private()
                    {
                        thread.remote = Some(node.clone());
                        if let Some(comment) = thread.comments.first_mut() {
                            comment.remote = Some(first.clone());
                        }
                        changed = true;
                    }
                }
                for (reply, remote) in push.replies.iter().zip(replies) {
                    changed |= reply_sent(review, reply.thread, &reply.body, remote);
                }
                changed
            }),
            Self::StateSent { id, push } => tx.supersede_field_edits(&state_field(push.target.review, push.thread), id),
            Self::Landed { .. } | Self::Rewritten { .. } | Self::ReviewerRequested { .. } => Ok(()),
        }
    }
}

fn reply_sent(review: &mut PullRequest, thread: u64, body: &str, remote: &RemoteId) -> bool {
    let Some(thread) = review.request.threads.iter_mut().find(|candidate| candidate.id == thread) else {
        return false;
    };
    let sent = |comment: &&mut ThreadComment| comment.remote.is_none() && !comment.private && comment.text == body;
    let Some(comment) = thread.comments.iter_mut().find(sent) else {
        return false;
    };
    comment.remote = Some(remote.clone());
    true
}

/// Changes review `id` in place when `change` says it did, and keeps it.
fn edit(tx: &mut Tx<'_>, id: PullRequestId, change: impl FnOnce(&mut PullRequest) -> bool) -> Result<(), Refused> {
    let Some(mut review) = crate::data::review(&tx.read(), id).map_err(invalid)? else { return Ok(()) };
    if change(&mut review) {
        tx.put(&review);
    }
    Ok(())
}

fn land(tx: &mut Tx<'_>, id: PullRequestId, kind: &str) -> Result<(), Refused> {
    let review = crate::data::review(&tx.read(), id)
        .map_err(invalid)?
        .ok_or_else(|| Refused::NotFound("This pull request is gone".into()))?;
    if review.host() != PullRequestHost::Github {
        return Err(Refused::Invalid(format!("{} isn't a pull request on GitHub", review.key())));
    }
    if !review.is_open() {
        return Err(Refused::Invalid(format!("{} is {}", review.key(), review.state().label().to_lowercase())));
    }
    require_connection(&tx.read(), &review)?;
    let waiting = Outgoing::of(&tx.read(), id).map_err(invalid)?;
    if waiting.merging().is_some() || waiting.closing().is_some() {
        return Err(Refused::NotAllowed(format!("{} is already being merged or closed", review.key())));
    }
    if kind == MERGE {
        let reasons = crate::pull_request_checks::hosted_reasons(&tx.read(), &review).map_err(invalid)?;
        if !reasons.is_empty() {
            return Err(Refused::Invalid(crate::pull_request_checks::hosted_refusal(id, &reasons)));
        }
    }
    let push =
        Land { target: target(&review)?, head: review.request.snapshot.as_ref().map(|snapshot| snapshot.head.clone()) };
    tx.effect(GITHUB, kind, json!(push));
    Ok(())
}

fn discard(tx: &mut Tx<'_>, id: &str) -> Result<(), Refused> {
    let unsent = unsent_effect(&tx.read(), id)
        .map_err(invalid)?
        .ok_or_else(|| Refused::NotFound("This change is no longer waiting".into()))?;
    if unsent.running {
        return Err(Refused::NotAllowed("This change is being sent. Try again once it finishes".into()));
    }
    let connector = unsent.effect.connector.clone();
    if matches!(unsent.effect.kind.as_str(), RESOLVE | UNRESOLVE) {
        let push: StatePush = decode(unsent.effect.payload.clone())?;
        let field = state_field(push.target.review, push.thread);
        let others = tx.unsent_field_edits(GITHUB, &field).map_err(invalid)?;
        // What was said stays; a resolve goes back to what it was, unless another one followed it.
        if others.len() == 1
            && let Some(mut review) = crate::data::review(&tx.read(), push.target.review).map_err(invalid)?
            && let Some(thread) = review.request.threads.iter_mut().find(|thread| thread.id == push.thread)
            && thread.resolved == push.resolved
        {
            thread.resolved = push.was;
            tx.put(&review);
        }
    }
    if unsent.effect.kind == REVIEW {
        let push: ReviewPush = decode(unsent.effect.payload)?;
        edit(tx, push.target.review, |review| review.withdraw_answer(&crate::Actor::Operator, push.at))?;
    }
    // Words that didn't go stay in the review, marked as not sent.
    tx.discard_unsent(&connector, id)
}

/// Whether an unsent effect is one the status bar offers to retry.
pub fn describe(kind: &str, payload: &Value) -> String {
    let number = payload["target"]["number"].as_u64().map_or_else(String::new, |n| format!(" #{n}"));
    match kind {
        MERGE => format!("merge{number}"),
        CLOSE => format!("close{number}"),
        COMMENT => format!("comment on{number}"),
        REVIEW => format!("send your review of{number}"),
        REQUEST_REVIEWER => format!("request a review of{number}"),
        REPLY => format!("reply on{number}"),
        RESOLVE => format!("resolve a thread on{number}"),
        UNRESOLVE => format!("reopen a thread on{number}"),
        EDIT => format!("edit{number}"),
        COMMENT_EDIT => format!("edit a comment on{number}"),
        COMMENT_DELETE => format!("delete a comment on{number}"),
        other => other.to_owned(),
    }
}
