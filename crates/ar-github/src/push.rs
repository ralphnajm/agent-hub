//! What reviewing a pull request here sends to GitHub: GraphQL mutations on node ids, as the
//! connected account (a bot's or agent's words that the operator asked to post go as theirs,
//! with no prefix). Every body that goes ends with a hidden marker (`<!-- agent-hub:<nonce> -->`)
//! so that a send that went out before its answer was written is found, never sent twice.

use std::time::Duration;

use ar_data::Effect;
use ar_data::sync::{Context, Outcome, SyncError};
use ar_http::Request;
use ar_tasks::hosted::files;
use ar_tasks::hosted::github_edits::{
    CommentEditPush, CommentKind, CommentPush, EditPush, GithubEditAction, Land, ReplyPush, ReviewPush, ReviewerPush,
    StatePush, Target, linked, merge_method, split_marker, thread_remote, with_marker,
};
use ar_tasks::hosted::publish::{self, CreatePush, Draft, Made, PublishAction};
use ar_tasks::{PullRequest, RemoteId};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{API, Failure, GithubConnector};

pub(crate) const LIMITED: &str = "GitHub rate limit reached";
const NO_WRITE: &str = "Needs write access to pull requests";

const FIND_COMMENT: &str = "query FindComment($id: ID!) { node(id: $id) { ... on PullRequest {
  comments(last: 100) { nodes { id url body } } } } }";
const FIND_REPLY: &str = "query FindReply($id: ID!) { node(id: $id) { ... on PullRequestReviewThread {
  comments(last: 100) { nodes { id url body } } } } }";
const FIND_REVIEW: &str = "query FindReview($id: ID!) { node(id: $id) { ... on PullRequest {
  reviews(last: 50) { nodes { id url body state viewerDidAuthor } }
  reviewThreads(last: 100) { nodes { id path comments(first: 50) { nodes { id url body pullRequestReview { id } } } } } } } }";
const FIND_PULL: &str = "query FindPull($owner: String!, $name: String!, $branch: String!) {
  repository(owner: $owner, name: $name) { id pullRequests(headRefName: $branch, last: 50) { nodes {
    id number url title body createdAt updatedAt headRefOid baseRefOid state isCrossRepository } } } }";
const CREATE_PULL: &str = "mutation CreatePull($input: CreatePullRequestInput!) {
  createPullRequest(input: $input) { pullRequest {
    id number url title body createdAt updatedAt headRefOid baseRefOid } } }";
const REVIEWER_ACCOUNT: &str = "query ReviewerAccount($login: String!) { user(login: $login) { id } }";
const REQUEST_REVIEWER: &str = "mutation RequestReviewer($input: RequestReviewsInput!) {
  requestReviews(input: $input) { pullRequest { id } } }";
const THREAD_STATE: &str =
    "query ThreadState($id: ID!) { node(id: $id) { ... on PullRequestReviewThread { isResolved } } }";
const PULL_STATE: &str = "query PullState($id: ID!, $owner: String!, $name: String!) {
  node(id: $id) { ... on PullRequest { state merged headRefOid } }
  repository(owner: $owner, name: $name) { squashMergeAllowed mergeCommitAllowed rebaseMergeAllowed } }";

const ADD_COMMENT: &str = "mutation AddComment($input: AddCommentInput!) {
  addComment(input: $input) { commentEdge { node { id url } } } }";
const ADD_REVIEW: &str = "mutation AddReview($input: AddPullRequestReviewInput!) {
  addPullRequestReview(input: $input) { pullRequestReview { id url } } }";
const ADD_FILE_THREAD: &str = "mutation AddThread($input: AddPullRequestReviewThreadInput!) {
  addPullRequestReviewThread(input: $input) { thread { id } } }";
const ADD_REPLY: &str = "mutation AddReply($input: AddPullRequestReviewThreadReplyInput!) {
  addPullRequestReviewThreadReply(input: $input) { comment { id url } } }";
const SUBMIT: &str = "mutation Submit($input: SubmitPullRequestReviewInput!) {
  submitPullRequestReview(input: $input) { pullRequestReview { id url } } }";
const DELETE_REVIEW: &str = "mutation DeleteReview($input: DeletePullRequestReviewInput!) {
  deletePullRequestReview(input: $input) { clientMutationId } }";
const RESOLVE: &str = "mutation Resolve($input: ResolveReviewThreadInput!) {
  resolveReviewThread(input: $input) { thread { id isResolved } } }";
const UNRESOLVE: &str = "mutation Unresolve($input: UnresolveReviewThreadInput!) {
  unresolveReviewThread(input: $input) { thread { id isResolved } } }";
const UPDATE_PULL: &str = "mutation UpdatePull($input: UpdatePullRequestInput!) {
  updatePullRequest(input: $input) { pullRequest { id } } }";
const UPDATE_ISSUE_COMMENT: &str = "mutation UpdateIssueComment($input: UpdateIssueCommentInput!) {
  updateIssueComment(input: $input) { issueComment { id } } }";
const DELETE_ISSUE_COMMENT: &str = "mutation DeleteIssueComment($input: DeleteIssueCommentInput!) {
  deleteIssueComment(input: $input) { clientMutationId } }";
const UPDATE_REVIEW_COMMENT: &str = "mutation UpdateReviewComment($input: UpdatePullRequestReviewCommentInput!) {
  updatePullRequestReviewComment(input: $input) { pullRequestReviewComment { id } } }";
const DELETE_REVIEW_COMMENT: &str = "mutation RemoveReviewComment($input: DeletePullRequestReviewCommentInput!) {
  deletePullRequestReviewComment(input: $input) { pullRequestReview { id } } }";
const UPDATE_REVIEW: &str = "mutation RewriteReviewNote($input: UpdatePullRequestReviewInput!) {
  updatePullRequestReview(input: $input) { pullRequestReview { id } } }";
const CLOSE: &str = "mutation Close($input: ClosePullRequestInput!) {
  closePullRequest(input: $input) { pullRequest { id state } } }";
const MERGE: &str = "mutation Merge($input: MergePullRequestInput!) {
  mergePullRequest(input: $input) { pullRequest { id state merged } } }";

/// Why a step didn't give the data it was after: the outcome the effect ends with, or an error
/// the engine retries or pauses on.
pub(crate) enum Stop {
    Done(Outcome),
    Error(SyncError),
}

impl From<SyncError> for Stop {
    fn from(error: SyncError) -> Self {
        Self::Error(error)
    }
}

impl From<ar_data::Error> for Stop {
    fn from(error: ar_data::Error) -> Self {
        Self::Error(SyncError::Failed(error.to_string()))
    }
}

pub(crate) fn rejected(message: impl Into<String>) -> Stop {
    Stop::Done(Outcome::Rejected { message: message.into() })
}

fn payload<T: DeserializeOwned>(effect: &Effect) -> Result<T, Stop> {
    serde_json::from_value(effect.payload.clone()).map_err(|_| rejected("Unrecognized GitHub change"))
}

/// One comment of GitHub's, as a lookup found it.
struct Seen {
    remote: RemoteId,
    body: String,
}

pub(crate) struct Sender<'a> {
    pub(crate) connector: &'a GithubConnector,
    pub(crate) token: &'a str,
    pub(crate) ctx: &'a Context<'a>,
    effect: &'a Effect,
}

impl Sender<'_> {
    /// Runs a GraphQL operation and gives its `data`.
    fn graphql(&self, name: &str, query: &str, variables: &Value) -> Result<Value, Stop> {
        let request = Request::post_json(
            format!("{API}/graphql"),
            &json!({"operationName": name, "query": query, "variables": variables}),
        );
        let response = self.connector.send(self.token, request).map_err(|failure| match failure {
            Failure::Rejected(_) => Stop::Error(SyncError::NeedsSignIn),
            Failure::Unreachable(ar_http::Error::Offline(_)) => Stop::Error(SyncError::Offline),
            Failure::Unreachable(error) => Stop::Error(SyncError::Failed(error.to_string())),
            Failure::RateLimited(delay) => Stop::Done(Outcome::RetryAfter { delay, message: LIMITED.into() }),
        })?;
        let reason = response.reason(self.token);
        if response.status == 429 {
            let delay = Duration::from_secs(response.retry_after.unwrap_or(60));
            return Err(Stop::Done(Outcome::RetryAfter { delay, message: LIMITED.into() }));
        }
        if response.status >= 500 || matches!(response.status, 408 | 425) {
            return Err(Stop::Error(SyncError::Failed(format!("GitHub answered: {reason}"))));
        }
        let body: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
        if let Some(errors) = body["errors"].as_array().filter(|errors| !errors.is_empty()) {
            let first = &errors[0];
            let message = ar_http::redact(first["message"].as_str().unwrap_or("GitHub refused it"), self.token);
            let kind = first["type"].as_str().unwrap_or_default();
            return Err(if kind == "RATE_LIMITED" || message.to_ascii_lowercase().contains("rate limit") {
                Stop::Done(Outcome::RetryAfter { delay: Duration::from_secs(60), message: LIMITED.into() })
            } else if message.contains("Resource not accessible") {
                rejected(NO_WRITE)
            } else {
                rejected(message)
            });
        }
        if !response.ok() {
            return Err(if response.status == 403 && response.header("x-ratelimit-remaining") == Some("0") {
                Stop::Done(Outcome::RetryAfter { delay: Duration::from_secs(60), message: LIMITED.into() })
            } else {
                rejected(reason)
            });
        }
        if body["data"].is_null() {
            return Err(Stop::Error(SyncError::Failed("GitHub's answer wasn't understood".into())));
        }
        Ok(body["data"].clone())
    }

    /// Uploads the files the effect's texts embed; the effect as it is then, when it changed.
    fn upload(&self) -> Result<Option<Effect>, Stop> {
        let target = &self.effect.payload["target"];
        // One still to be made there has no id yet.
        let (scope, target) = match serde_json::from_value::<Target>(target.clone()) {
            Ok(target) => (target.scope.clone(), Ok(target)),
            Err(_) => match serde_json::from_value::<Draft>(target.clone()) {
                Ok(draft) => (draft.scope.clone(), Err(draft)),
                Err(_) => return Ok(None),
            },
        };
        let mut repo = None;
        files::upload(self.ctx, self.effect, &self.connector.files, |file| {
            if repo.is_none() {
                match &target {
                    Ok(target) => drop(self.review(target)?),
                    Err(draft) => self.still_local(draft)?,
                }
                repo = Some(self.upload_repo(&scope)?);
            }
            let repo = repo.as_ref().expect("just set");
            self.upload_file(repo, file)
        })
        .map_err(|failed| match failed {
            files::Failed::Refused(why) => rejected(why),
            files::Failed::Missing(why) => Stop::Error(SyncError::Failed(why)),
            files::Failed::Upload(stop) => stop,
            files::Failed::Data(error) => error.into(),
        })
    }

    /// The review as it is now, if it's still the pull request the push was made for and the
    /// connection is on.
    fn review(&self, target: &Target) -> Result<PullRequest, Stop> {
        let found = self.ctx.read(|read| {
            let Some(review) = ar_tasks::data::review(read, target.review)? else { return Ok(None) };
            let same = review.remote.as_ref().and_then(|remote| remote.id.as_deref()) == Some(target.pr.as_str());
            Ok(if same && linked(read, &review)?.is_some() { Some(review) } else { None })
        })?;
        found.ok_or_else(|| rejected("This pull request no longer syncs through this GitHub connection"))
    }

    /// Stops unless the pull request of `draft` can still be made on GitHub.
    fn still_local(&self, draft: &Draft) -> Result<(), Stop> {
        match self.ctx.read(|read| publish::refusal(read, draft))? {
            Some(why) => Err(rejected(why)),
            None => Ok(()),
        }
    }

    /// Makes the pull request of a branch that's there, unless it's found to be there already: made
    /// by a send whose answer was lost. One somebody else opened of the branch is theirs.
    fn create(&self, push: &CreatePush) -> Result<Outcome, Stop> {
        // A pull that came first made it the hosted one.
        let hosted = self.ctx.read(|read| {
            Ok(ar_tasks::data::review(read, push.target.review)?.is_some_and(|review| review.remote.is_some()))
        })?;
        if hosted {
            return Ok(Outcome::AlreadyApplied);
        }
        self.still_local(&push.target)?;
        let (owner, name) = push.target.scope.split_once('/').unwrap_or_default();
        let asked = json!({"owner": owner, "name": name, "branch": push.branch});
        let data = self.graphql("FindPull", FIND_PULL, &asked)?;
        let repository = &data["repository"];
        // A fork's branch can have the same name.
        let there = || {
            let nodes = repository["pullRequests"]["nodes"].as_array().into_iter().flatten();
            nodes.filter(|node| node["isCrossRepository"] != json!(true))
        };
        let marker = with_marker("", &push.nonce);
        let ours = there().find(|node| node["body"].as_str().unwrap_or_default().contains(&marker));
        let (node, outcome) = if let Some(node) = ours {
            (node.clone(), Outcome::AlreadyApplied)
        } else if let Some(open) = there().find(|node| node["state"] == "OPEN") {
            return Err(rejected(format!("#{} is already open for {}", open["number"], push.branch)));
        } else {
            let input = json!({
                "repositoryId": repository["id"], "baseRefName": push.base, "headRefName": push.branch,
                "title": push.title, "body": with_marker(&push.body, &push.nonce),
            });
            let data = self.graphql("CreatePull", CREATE_PULL, &json!({"input": input}))?;
            (data["createPullRequest"]["pullRequest"].clone(), Outcome::Done)
        };
        let made = made(&node).ok_or_else(|| {
            Stop::Error(SyncError::Failed("GitHub's answer to the pull request wasn't understood".into()))
        })?;
        self.ctx.apply_effect(self.effect, &PublishAction::Created { push: push.clone(), made })?;
        Ok(outcome)
    }

    fn comments(nodes: &Value) -> Vec<Seen> {
        nodes
            .as_array()
            .into_iter()
            .flatten()
            .map(|node| Seen {
                remote: RemoteId {
                    id: node["id"].as_str().map(str::to_owned),
                    url: node["url"].as_str().map(str::to_owned),
                },
                body: node["body"].as_str().unwrap_or_default().to_owned(),
            })
            .collect()
    }

    fn marked<'s>(seen: &'s [Seen], nonce: &str) -> Option<&'s Seen> {
        let marker = with_marker("", nonce);
        seen.iter().rev().find(|seen| seen.body.contains(&marker))
    }

    fn comment(&self, push: &CommentPush) -> Result<Outcome, Stop> {
        self.review(&push.target)?;
        let data = self.graphql("FindComment", FIND_COMMENT, &json!({"id": push.target.pr}))?;
        let seen = Self::comments(&data["node"]["comments"]["nodes"]);
        let (remote, outcome) = if let Some(found) = Self::marked(&seen, &push.nonce) {
            (found.remote.clone(), Outcome::AlreadyApplied)
        } else {
            let input = json!({"subjectId": push.target.pr, "body": with_marker(&push.body, &push.nonce)});
            let data = self.graphql("AddComment", ADD_COMMENT, &json!({"input": input}))?;
            let node = &data["addComment"]["commentEdge"]["node"];
            let remote =
                RemoteId { id: node["id"].as_str().map(str::to_owned), url: node["url"].as_str().map(str::to_owned) };
            (remote, Outcome::Done)
        };
        self.ack(&GithubEditAction::CommentSent { push: push.clone(), remote })?;
        Ok(outcome)
    }

    fn reply(&self, push: &ReplyPush) -> Result<Outcome, Stop> {
        let review = self.review(&push.target)?;
        let thread = thread_remote(&review, push.thread)
            .ok_or_else(|| rejected("The thread this answers isn't on GitHub (yet)"))?;
        let data = self.graphql("FindReply", FIND_REPLY, &json!({"id": thread}))?;
        let seen = Self::comments(&data["node"]["comments"]["nodes"]);
        let (remote, outcome) = if let Some(found) = Self::marked(&seen, &push.nonce) {
            (found.remote.clone(), Outcome::AlreadyApplied)
        } else {
            let input = json!({"pullRequestReviewThreadId": thread, "body": with_marker(&push.body, &push.nonce)});
            let data = self.graphql("AddReply", ADD_REPLY, &json!({"input": input}))?;
            let node = &data["addPullRequestReviewThreadReply"]["comment"];
            let remote =
                RemoteId { id: node["id"].as_str().map(str::to_owned), url: node["url"].as_str().map(str::to_owned) };
            (remote, Outcome::Done)
        };
        self.ack(&GithubEditAction::ReplySent { push: push.clone(), remote })?;
        Ok(outcome)
    }

    /// The round of ours with `nonce` (its id and url, and whether it's still pending), and
    /// every comment in the pull request's threads, with its thread and its review.
    fn find_review(&self, target: &Target, nonce: &str) -> Result<Option<Found>, Stop> {
        let data = self.graphql("FindReview", FIND_REVIEW, &json!({"id": target.pr}))?;
        let marker = with_marker("", nonce);
        let Some(round) = data["node"]["reviews"]["nodes"].as_array().into_iter().flatten().rev().find(|node| {
            node["viewerDidAuthor"] != json!(false) && node["body"].as_str().unwrap_or("").contains(&marker)
        }) else {
            return Ok(None);
        };
        let id = round["id"].as_str().unwrap_or_default().to_owned();
        let mut comments = Vec::new();
        for thread in data["node"]["reviewThreads"]["nodes"].as_array().into_iter().flatten() {
            for (index, comment) in thread["comments"]["nodes"].as_array().into_iter().flatten().enumerate() {
                if comment["pullRequestReview"]["id"].as_str() == Some(id.as_str()) {
                    comments.push(FoundComment {
                        thread: thread["id"].as_str().unwrap_or_default().to_owned(),
                        path: thread["path"].as_str().unwrap_or_default().to_owned(),
                        first: index == 0,
                        remote: RemoteId {
                            id: comment["id"].as_str().map(str::to_owned),
                            url: comment["url"].as_str().map(str::to_owned),
                        },
                        body: split_marker(comment["body"].as_str().unwrap_or_default()).0.trim().to_owned(),
                    });
                }
            }
        }
        Ok(Some(Found {
            round: RemoteId { id: Some(id), url: round["url"].as_str().map(str::to_owned) },
            pending: round["state"] == "PENDING",
            comments,
        }))
    }

    fn review_push(&self, push: &ReviewPush) -> Result<Outcome, Stop> {
        let review = self.review(&push.target)?;
        if let Some(found) = self.find_review(&push.target, &push.nonce)? {
            if !found.pending {
                self.ack_review(push, &review, found)?;
                return Ok(Outcome::AlreadyApplied);
            }
            // Something of ours that stopped half way: others can't see it.
            self.graphql("DeleteReview", DELETE_REVIEW, &json!({"input": {"pullRequestReviewId": found.round.id}}))?;
        }
        let line_threads: Vec<Value> = push
            .threads
            .iter()
            .filter_map(|thread| {
                let line = thread.line?;
                let mut draft = json!({"path": thread.path, "body": thread.body, "line": line, "side": thread.side});
                if let (Some(start), Some(side)) = (thread.start_line, &thread.start_side) {
                    draft["startLine"] = json!(start);
                    draft["startSide"] = json!(side);
                }
                Some(draft)
            })
            .collect();
        let mut input = json!({
            "pullRequestId": push.target.pr, "body": with_marker("", &push.nonce), "threads": line_threads,
        });
        if let Some(head) = &push.head {
            input["commitOID"] = json!(head);
        }
        let data = self.graphql("AddReview", ADD_REVIEW, &json!({"input": input}))?;
        let id = data["addPullRequestReview"]["pullRequestReview"]["id"].as_str().unwrap_or_default().to_owned();
        let sent = self.fill_review(push, &review, &id);
        if let Err(Stop::Done(Outcome::Rejected { .. })) = &sent {
            // A refusal leaves nothing half sent.
            let _ = self.graphql("DeleteReview", DELETE_REVIEW, &json!({"input": {"pullRequestReviewId": id}}));
        }
        sent?;
        let found = self
            .find_review(&push.target, &push.nonce)?
            .ok_or_else(|| Stop::Error(SyncError::Failed("GitHub's answer to the review wasn't understood".into())))?;
        self.ack_review(push, &review, found)?;
        Ok(Outcome::Done)
    }

    /// Adds what the pending review `id` still lacks and submits it.
    fn fill_review(&self, push: &ReviewPush, review: &PullRequest, id: &str) -> Result<(), Stop> {
        for thread in push.threads.iter().filter(|thread| thread.line.is_none()) {
            let input = json!({
                "pullRequestReviewId": id, "path": thread.path, "body": thread.body, "subjectType": "FILE",
            });
            self.graphql("AddThread", ADD_FILE_THREAD, &json!({"input": input}))?;
        }
        for reply in &push.replies {
            let thread = thread_remote(review, reply.thread)
                .ok_or_else(|| rejected("A thread this answers isn't on GitHub (yet)"))?;
            let input = json!({"pullRequestReviewId": id, "pullRequestReviewThreadId": thread, "body": reply.body});
            self.graphql("AddReply", ADD_REPLY, &json!({"input": input}))?;
        }
        let input = json!({
            "pullRequestReviewId": id, "event": push.event, "body": with_marker(&push.body, &push.nonce),
        });
        self.graphql("Submit", SUBMIT, &json!({"input": input}))?;
        Ok(())
    }

    fn ack_review(&self, push: &ReviewPush, review: &PullRequest, found: Found) -> Result<(), Stop> {
        let mut used = vec![false; found.comments.len()];
        let mut threads = Vec::new();
        for thread in &push.threads {
            let at = found.comments.iter().enumerate().position(|(index, comment)| {
                !used[index] && comment.first && comment.path == thread.path && comment.body == thread.body.trim()
            });
            if let Some(index) = at {
                used[index] = true;
                let comment = &found.comments[index];
                threads.push((
                    thread.n,
                    RemoteId { id: Some(comment.thread.clone()), url: comment.remote.url.clone() },
                    comment.remote.clone(),
                ));
            }
        }
        let mut replies = Vec::new();
        for reply in &push.replies {
            let node = thread_remote(review, reply.thread);
            let at = found.comments.iter().enumerate().position(|(index, comment)| {
                !used[index] && Some(&comment.thread) == node.as_ref() && comment.body == reply.body.trim()
            });
            replies.push(match at {
                Some(index) => {
                    used[index] = true;
                    found.comments[index].remote.clone()
                }
                None => RemoteId::default(),
            });
        }
        self.ack(&GithubEditAction::ReviewSent { push: push.clone(), round: found.round, threads, replies })
    }

    fn state(&self, effect: &Effect, push: &StatePush) -> Result<Outcome, Stop> {
        let review = self.review(&push.target)?;
        let thread = thread_remote(&review, push.thread).ok_or_else(|| rejected("The thread isn't on GitHub (yet)"))?;
        let data = self.graphql("ThreadState", THREAD_STATE, &json!({"id": thread}))?;
        let outcome = if data["node"]["isResolved"] == json!(push.resolved) {
            Outcome::AlreadyApplied
        } else if push.resolved {
            self.graphql("Resolve", RESOLVE, &json!({"input": {"threadId": thread}}))?;
            Outcome::Done
        } else {
            self.graphql("Unresolve", UNRESOLVE, &json!({"input": {"threadId": thread}}))?;
            Outcome::Done
        };
        self.ack(&GithubEditAction::StateSent { id: effect.id.clone(), push: push.clone() })?;
        Ok(outcome)
    }

    /// The pull request's title or description, set to what it says here.
    fn edit(&self, push: &EditPush) -> Result<Outcome, Stop> {
        self.review(&push.target)?;
        let field = match push.field.as_str() {
            "title" => "title",
            "summary" => "body",
            _ => return Err(rejected("Unrecognized GitHub change")),
        };
        let input = json!({"pullRequestId": push.target.pr, field: push.text});
        self.graphql("UpdatePull", UPDATE_PULL, &json!({"input": input}))?;
        self.ack(&GithubEditAction::Rewritten { review: push.target.review })?;
        Ok(Outcome::Done)
    }

    /// A comment's text set to what it says here, or (`delete`) the comment gone; a comment that
    /// is already gone there is as good as deleted.
    fn rewrite_comment(&self, push: &CommentEditPush, delete: bool) -> Result<Outcome, Stop> {
        self.review(&push.target)?;
        let (name, query, input) = match (push.kind, delete) {
            (CommentKind::Issue, false) => {
                ("UpdateIssueComment", UPDATE_ISSUE_COMMENT, json!({"id": push.id, "body": push.body}))
            }
            (CommentKind::Issue, true) => ("DeleteIssueComment", DELETE_ISSUE_COMMENT, json!({"id": push.id})),
            (CommentKind::Review, false) => (
                "UpdateReviewComment",
                UPDATE_REVIEW_COMMENT,
                json!({"pullRequestReviewCommentId": push.id, "body": push.body}),
            ),
            (CommentKind::Review, true) => ("RemoveReviewComment", DELETE_REVIEW_COMMENT, json!({"id": push.id})),
            // A submitted review can't be deleted: its note is emptied.
            (CommentKind::Round, _) => {
                ("RewriteReviewNote", UPDATE_REVIEW, json!({"pullRequestReviewId": push.id, "body": push.body}))
            }
        };
        let outcome = match self.graphql(name, query, &json!({"input": input})) {
            Ok(_) => Outcome::Done,
            Err(Stop::Done(Outcome::Rejected { message })) if delete && message.contains("Could not resolve") => {
                Outcome::AlreadyApplied
            }
            Err(stop) => return Err(stop),
        };
        self.ack(&GithubEditAction::Rewritten { review: push.target.review })?;
        Ok(outcome)
    }

    fn close(&self, land: &Land) -> Result<Outcome, Stop> {
        self.review(&land.target)?;
        let state = self.pull_state(&land.target)?;
        let outcome = if state.0 == "OPEN" {
            self.graphql("Close", CLOSE, &json!({"input": {"pullRequestId": land.target.pr}}))?;
            Outcome::Done
        } else {
            Outcome::AlreadyApplied
        };
        self.ack(&GithubEditAction::Landed { review: land.target.review })?;
        Ok(outcome)
    }

    fn request_reviewer(&self, push: &ReviewerPush) -> Result<Outcome, Stop> {
        let review = self.review(&push.target)?;
        if !review.is_open() {
            return Err(rejected("The pull request is no longer open"));
        }
        let account = self.graphql("ReviewerAccount", REVIEWER_ACCOUNT, &json!({"login": push.login}))?;
        let user = account["user"]["id"].as_str().ok_or_else(|| rejected("GitHub couldn't find that reviewer"))?;
        // RequestReviews replaces the list unless union is set. Adding the same user again is a no-op.
        self.graphql(
            "RequestReviewer",
            REQUEST_REVIEWER,
            &json!({"input": {
                "pullRequestId": push.target.pr, "userIds": [user], "union": true,
            }}),
        )?;
        self.ack(&GithubEditAction::ReviewerRequested { review: push.target.review })?;
        Ok(Outcome::Done)
    }

    /// Merges it as the repository allows: squashed where it can be, else a merge commit, else a rebase.
    fn merge(&self, land: &Land) -> Result<Outcome, Stop> {
        self.review(&land.target)?;
        let (state, allowed) = self.pull_state(&land.target)?;
        let outcome = match state.as_str() {
            "MERGED" => Outcome::AlreadyApplied,
            "CLOSED" => return Err(rejected("The pull request was closed on GitHub")),
            _ => {
                let method = merge_method(allowed.0, allowed.1, allowed.2)
                    .ok_or_else(|| rejected("This repository allows no way to merge a pull request"))?;
                let mut input = json!({"pullRequestId": land.target.pr, "mergeMethod": method});
                if let Some(head) = &land.head {
                    input["expectedHeadOid"] = json!(head);
                }
                let data = self.graphql("Merge", MERGE, &json!({"input": input}))?;
                if data["mergePullRequest"]["pullRequest"]["merged"].as_bool() != Some(true) {
                    return Err(Stop::Error(SyncError::Failed("GitHub didn't confirm the merge".into())));
                }
                Outcome::Done
            }
        };
        self.ack(&GithubEditAction::Landed { review: land.target.review })?;
        Ok(outcome)
    }

    /// The pull request's state, and which merge methods its repository allows (squash, merge, rebase).
    fn pull_state(&self, target: &Target) -> Result<(String, (bool, bool, bool)), Stop> {
        let (owner, name) = target.scope.split_once('/').unwrap_or_default();
        let data = self.graphql("PullState", PULL_STATE, &json!({"id": target.pr, "owner": owner, "name": name}))?;
        let repository = &data["repository"];
        let state = if data["node"]["merged"] == json!(true) {
            "MERGED".to_owned()
        } else {
            data["node"]["state"].as_str().unwrap_or("OPEN").to_owned()
        };
        let allowed = |key: &str| repository[key].as_bool().unwrap_or(false);
        Ok((state, (allowed("squashMergeAllowed"), allowed("mergeCommitAllowed"), allowed("rebaseMergeAllowed"))))
    }

    fn ack(&self, action: &GithubEditAction) -> Result<(), Stop> {
        self.ctx.apply_effect(self.effect, action)?;
        Ok(())
    }
}

/// A pull request as GitHub gives it.
fn made(node: &Value) -> Option<Made> {
    let text = |key: &str| node[key].as_str().map(str::to_owned);
    let time = |key: &str| Some(node[key].as_str()?.parse::<jiff::Timestamp>().ok()?.as_second());
    Some(Made {
        id: text("id")?,
        number: node["number"].as_u64()?,
        url: text("url")?,
        title: text("title")?,
        body: split_marker(node["body"].as_str().unwrap_or_default()).0,
        head: text("headRefOid")?,
        base: text("baseRefOid")?,
        created: time("createdAt")?,
        updated: time("updatedAt")?,
    })
}

struct Found {
    round: RemoteId,
    pending: bool,
    comments: Vec<FoundComment>,
}

struct FoundComment {
    thread: String,
    path: String,
    first: bool,
    remote: RemoteId,
    body: String,
}

impl GithubConnector {
    /// Sends one effect of the outbox.
    pub(super) fn push_effect(&self, effect: &Effect, ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        let Some((token, from_cli)) = self.token() else { return Err(SyncError::NeedsSignIn) };
        if let Some(Failure::RateLimited(delay)) = self.rate_limit() {
            return Ok(Outcome::RetryAfter { delay, message: LIMITED.into() });
        }
        let sender = Sender { connector: self, token: &token, ctx, effect };
        // The files its texts embed go up first, and the texts then link them there.
        let sent = sender.upload().and_then(|uploaded| {
            let effect = uploaded.as_ref().unwrap_or(effect);
            let sender = Sender { connector: self, token: &token, ctx, effect };
            sender.dispatch(effect)
        });
        match sent {
            Ok(outcome) | Err(Stop::Done(outcome)) => Ok(outcome),
            Err(Stop::Error(SyncError::NeedsSignIn)) => {
                if from_cli {
                    *self.cli_cache() = None;
                }
                Err(SyncError::NeedsSignIn)
            }
            Err(Stop::Error(error)) => Err(error),
        }
    }
}

impl Sender<'_> {
    fn dispatch(&self, effect: &Effect) -> Result<Outcome, Stop> {
        let sender = self;
        match effect.kind.as_str() {
            "pr.comment" => payload(effect).and_then(|push| sender.comment(&push)),
            publish::CREATE => payload(effect).and_then(|push| sender.create(&push)),
            "pr.review" => payload(effect).and_then(|push| sender.review_push(&push)),
            "pr.request_reviewer" => payload(effect).and_then(|push| sender.request_reviewer(&push)),
            "pr.thread.reply" => payload(effect).and_then(|push| sender.reply(&push)),
            "pr.thread.resolve" | "pr.thread.unresolve" => payload(effect).and_then(|push| sender.state(effect, &push)),
            "pr.edit" => payload(effect).and_then(|push| sender.edit(&push)),
            "pr.comment.edit" => payload(effect).and_then(|push| sender.rewrite_comment(&push, false)),
            "pr.comment.delete" => payload(effect).and_then(|push| sender.rewrite_comment(&push, true)),
            "pr.close" => payload(effect).and_then(|land| sender.close(&land)),
            "pr.merge" => payload(effect).and_then(|land| sender.merge(&land)),
            _ => Err(rejected("Unrecognized GitHub change")),
        }
    }
}
