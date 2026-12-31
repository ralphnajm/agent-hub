//! Translate a host's pull request to a review and its local relationships in one write.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ar_data::{Action, Actor as DataActor, Entity, Error, Reader, Refused, Tx};
use ar_store::thread_data::{StoredThread, repo_key};
use serde::{Deserialize, Serialize};

use super::publish::{self, Made};
use super::{People, PulledPerson, github_edits, person_actor, store_people};
use crate::PullRequestHost;
use crate::connection::{Connection, PullRequests, connection, repo_sync_off};
use crate::data::{append_history, invalid, review};
use crate::history::{Cause, Change, Entry};
use crate::keys::{next_hosted_review, resolve_task};
use crate::model::{
    Actor, CommentThread, MergeCommit, PullRequestChange, PullRequestEvent, PullRequestSnapshot, ReviewAnswer,
    ReviewRequest, Status, SubmittedComment, TaskId, ThreadComment, Verdict, WaitingOn,
};
use crate::pull_request::{
    HostedPullRequest, PullRequest, PullRequestChecks, PullRequestId, PullRequestOn, PullRequestStatus, Reviewer,
};
use crate::pull_request_checks::{CheckRun, CheckSource, CheckState};
use crate::pull_request_git::PullRequestGitRequest;
use crate::remote::{Host, Remote, RemoteId};
use crate::tasks::Tasks;

const HOST: Host = Host::Github;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledPullRequest {
    pub id: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub body: String,
    pub author: Option<String>,
    /// Accounts GitHub still requests a review from.
    pub reviewers: Vec<String>,
    /// Submitted reviews, even after the reviewer leaves the requested list.
    pub reviewer_answers: BTreeMap<String, Verdict>,
    pub branch: String,
    /// The repository `branch` is in (`owner/name`), if it's still there.
    pub head_repo: Option<String>,
    pub head: String,
    pub base_branch: String,
    pub base: String,
    pub created: i64,
    pub updated: i64,
    pub open: bool,
    pub draft: bool,
    pub changes_requested: bool,
    pub approved: bool,
    pub involves_viewer: bool,
    pub checks: PullRequestChecks,
    /// The status checks of the head commit, as the host lists them.
    pub check_runs: Vec<PulledCheck>,
    /// Whether the host waits for required checks that haven't reported.
    pub checks_unreported: bool,
    /// Whether the host has more checks than it listed.
    pub checks_truncated: bool,
    pub merged: Option<MergeCommit>,
    pub rounds: Vec<PulledRound>,
    pub threads: Vec<PulledThread>,
    pub comments: Vec<PulledPullRequestComment>,
}

impl Made {
    fn of(fresh: &PulledPullRequest, body: String) -> Self {
        Self {
            id: fresh.id.clone(),
            number: fresh.number,
            url: fresh.url.clone(),
            title: fresh.title.clone(),
            body,
            head: fresh.head.clone(),
            base: fresh.base.clone(),
            created: fresh.created,
            updated: fresh.updated,
        }
    }
}

/// One of a pull request's status checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledCheck {
    pub name: String,
    pub state: CheckState,
    /// Whether the host's branch rules wait for it.
    pub required: bool,
    pub url: Option<String>,
    pub started: Option<i64>,
    pub ended: Option<i64>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledRound {
    pub remote: RemoteId,
    pub by: Option<String>,
    pub at: i64,
    pub verdict: Verdict,
    pub body: String,
    /// When its text was last rewritten on GitHub.
    pub edited: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledThread {
    pub id: String,
    pub path: String,
    pub line: Option<u32>,
    pub end_line: Option<u32>,
    pub old_side: bool,
    pub start_old_side: Option<bool>,
    pub resolved: bool,
    pub outdated: bool,
    pub comments: Vec<PulledPullRequestComment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledPullRequestComment {
    pub remote: RemoteId,
    pub by: Option<String>,
    pub at: i64,
    pub body: String,
    /// When it was last rewritten on GitHub.
    pub edited: Option<i64>,
    pub round: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PulledPullRequests {
    pub repo: PathBuf,
    pub scope: String,
    pub selection: PullRequests,
    pub viewer: PulledPerson,
    pub people: Vec<PulledPerson>,
    pub reviews: Vec<PulledPullRequest>,
    pub missing: Vec<PullRequestId>,
    /// Whether this is a repo's first import: a review it adds is an old one, and raises no
    /// events ([`crate::events`]).
    pub backfill: bool,
    /// The time a read started, for requests it answers.
    pub asked_at: i64,
}

/// A hosted review that needs to be read again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshPullRequest {
    pub review: PullRequestId,
    pub at: i64,
}

impl Entity for RefreshPullRequest {
    const KIND: &'static str = "host_review_refresh";
    fn id(&self) -> String {
        self.review.key()
    }
}

pub fn refresh_requests(read: &Reader<'_>) -> Result<Vec<RefreshPullRequest>, Error> {
    read.all()
}

pub fn by_repo(read: &Reader<'_>, scope: &str) -> Result<Vec<PullRequest>, Error> {
    read.filter(
        "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.remote.scope') = ?3",
        &[&HOST.key(), &scope],
    )
}

fn by_remote(read: &Reader<'_>, id: &str) -> Result<Option<PullRequest>, Error> {
    Ok(read
        .filter(
            "json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.remote.id') = ?3",
            &[&HOST.key(), &id],
        )?
        .into_iter()
        .next())
}

pub(super) fn store(tx: &mut Tx<'_>, pulled: &PulledPullRequests) -> Result<(), Refused> {
    if !matches!(tx.actor(), DataActor::Connector { name } if name == HOST.key()) {
        return Err(Refused::NotAllowed("Only the GitHub connector can store pull requests".into()));
    }
    let off = repo_sync_off(&tx.read()).map_err(invalid)?;
    let Some(conn) = connection(&tx.read(), HOST).map_err(invalid)?.filter(|conn| {
        conn.on
            && !off.contains(&pulled.repo)
            && conn.scope.pull_requests == pulled.selection
            && conn.viewer.as_ref().is_some_and(|viewer| viewer.id == pulled.viewer.id)
            && conn.repos.iter().any(|repo| {
                (repo.reachable || pulled.reviews.is_empty()) && repo.name == pulled.scope && repo.path == pulled.repo
            })
    }) else {
        return Ok(());
    };
    let people = store_people(tx, HOST, &pulled.people, Some(&pulled.viewer))?;
    for fresh in &pulled.reviews {
        store_review(tx, &conn, &people, pulled, fresh)?;
    }
    for id in &pulled.missing {
        if let Some(mut old) = review(&tx.read(), *id).map_err(invalid)?.filter(|r| {
            r.is_open()
                && r.remote
                    .as_ref()
                    .is_some_and(|remote| remote.host == HOST && remote.scope.as_deref() == Some(pulled.scope.as_str()))
        }) {
            old.status = PullRequestStatus::Closed;
            old.updated = tx.now();
            old.request.timeline.push(PullRequestEvent {
                at: old.updated,
                by: Actor::Host { host: HOST },
                what: PullRequestChange::Comment {
                    text: "This pull request is no longer available on GitHub.".into(),
                    remote: None,
                    edited: None,
                    deleted: false,
                    private: false,
                },
            });
            tx.put(&old);
        }
        retire_refresh(tx, *id, pulled.asked_at)?;
    }
    Ok(())
}

fn store_review(
    tx: &mut Tx<'_>,
    conn: &Connection,
    people: &People,
    pulled: &PulledPullRequests,
    fresh: &PulledPullRequest,
) -> Result<(), Refused> {
    let found = by_remote(&tx.read(), &fresh.id).map_err(invalid)?;
    let admitted = pulled.selection == PullRequests::AllOpen || fresh.involves_viewer;
    if found.is_none() && !(fresh.open && admitted) {
        return Ok(());
    }
    let (body, nonce) = github_edits::split_marker(&fresh.body);
    // One made from here, whose answer was lost: it becomes that one as if it had come, and is read again.
    if found.is_none()
        && let Some(nonce) = &nonce
        && let Some((waiting, push)) = publish::being_made(&tx.read(), nonce).map_err(invalid)?
        && review(&tx.read(), push.target.review).map_err(invalid)?.is_some_and(|r| r.host() == PullRequestHost::Local)
    {
        if waiting.failed {
            tx.cancel_unsent(&waiting.effect.connector, &waiting.effect.id);
        }
        return publish::become_hosted(tx, &push, &Made::of(fresh, body));
    }
    let fresh = &*match nonce {
        Some(_) => Cow::Owned(PulledPullRequest { body, ..fresh.clone() }),
        None => Cow::Borrowed(fresh),
    };
    if found.as_ref().and_then(|r| r.remote.as_ref()?.remote_updated).is_some_and(|at| at > fresh.updated) {
        return Ok(());
    }
    let tasks = crate::data::load(&tx.read()).map_err(invalid)?;
    let (mut on, local) = match &found {
        // The first link wins; only a review still Unlinked is matched again.
        Some(found) if found.on != PullRequestOn::Unlinked => (found.on.clone(), None),
        Some(_) => match matching_ticket(&tx.read(), &tasks, &pulled.repo, fresh)? {
            Some((ticket, _)) => (PullRequestOn::Ticket { ticket }, None),
            None => (PullRequestOn::Unlinked, None),
        },
        None => match matching_ticket(&tx.read(), &tasks, &pulled.repo, fresh)? {
            Some((ticket, local)) => (PullRequestOn::Ticket { ticket }, local),
            None => (PullRequestOn::Unlinked, None),
        },
    };
    let kept = found.as_ref().or(local);
    let id = kept.map_or_else(|| next_hosted_review(tx).map_err(invalid), |r| Ok(r.id))?;
    // A reopened PR can find a different review already open for its former ticket.
    if fresh.open
        && let PullRequestOn::Ticket { ticket } = on
        && tasks.open_review_of(ticket).is_some_and(|other| other.id != id)
    {
        on = PullRequestOn::Unlinked;
    }
    let author = actor(people, fresh.author.as_ref());
    let local = Local::read(tx, kept, fresh, pulled.asked_at)?;
    let mut request = review_request(kept, fresh, people, &author, admitted, &local);
    if kept.is_some_and(|old| old.host() == PullRequestHost::Local) {
        keep_private(&mut request);
    }
    let status = if fresh.open { PullRequestStatus::Open } else { PullRequestStatus::Closed };
    let mut stored = PullRequest {
        id,
        title: local.title.clone().unwrap_or_else(|| fresh.title.clone()),
        repo: Some(pulled.repo.clone()),
        on,
        linked_from: kept.and_then(|r| r.linked_from.clone()),
        requester: kept.and_then(|r| r.requester.clone()),
        merger: kept.is_some_and(|r| r.merger),
        reviewers: reviewer_list(kept, fresh, people, &local.reviewers),
        created_by: author,
        status,
        request,
        created: fresh.created,
        updated: fresh.updated,
        remote: Some(Remote {
            host: HOST,
            connection: conn.id.clone(),
            id: Some(fresh.id.clone()),
            key: Some(format!("{}#{}", pulled.scope.rsplit('/').next().unwrap_or(&pulled.scope), fresh.number)),
            url: Some(fresh.url.clone()),
            scope: Some(pulled.scope.clone()),
            remote_updated: Some(fresh.updated),
            synced: kept.and_then(|r| r.remote.as_ref()?.synced),
        }),
    };
    retire_refresh(tx, id, pulled.asked_at)?;
    // Checks change without the pull request's own update time moving.
    store_checks(tx, id, fresh)?;
    if kept == Some(&stored) {
        return Ok(());
    }
    if let Some(remote) = &mut stored.remote {
        remote.synced = Some(tx.now());
    }
    if stored.is_open() {
        super::images::want(tx, super::images::review_texts(&stored))?;
    }
    if pulled.backfill && kept.is_none() {
        tx.put_unobserved(&stored);
    } else {
        tx.put(&stored);
    }
    if kept.is_none_or(|old| {
        old.repo != stored.repo
            || old.request.snapshot != stored.request.snapshot
            || old.host() != PullRequestHost::Github
    }) {
        // This replaces a pending local pin when a local review becomes a PR.
        tx.put(&PullRequestGitRequest { review: id, at: tx.now(), pin: None });
    }
    if kept.is_none_or(|old| {
        old.on != stored.on
            || old.state() != stored.state()
            || old.request.hosted.as_ref().is_some_and(|pr| !pr.in_scope && admitted)
    }) {
        move_ticket(tx, &stored, actor(people, None))?;
    }
    Ok(())
}

/// Marks what was said on a local pull request, which GitHub never had, as it becomes one there.
pub(super) fn keep_private(request: &mut ReviewRequest) {
    for comment in request.threads.iter_mut().flat_map(|thread| &mut thread.comments) {
        comment.private |= comment.remote.is_none();
    }
    for event in &mut request.timeline {
        if let PullRequestChange::Comment { remote: None, private, .. }
        | PullRequestChange::Submitted { remote: None, private, .. } = &mut event.what
        {
            *private = true;
        }
    }
}

/// Makes the review's GitHub check runs those of its head: the local ones stay.
fn store_checks(tx: &mut Tx<'_>, id: PullRequestId, fresh: &PulledPullRequest) -> Result<(), Refused> {
    let kept = tx
        .read()
        .filter::<CheckRun>("json_extract(body, '$.review') = ?2", &[&id.key()])
        .map_err(invalid)?
        .into_iter()
        .filter(|run| run.source == CheckSource::Github);
    let mut stale: BTreeMap<String, CheckRun> = kept.map(|run| (run.id(), run)).collect();
    for check in &fresh.check_runs {
        let run = CheckRun {
            review: id,
            head: fresh.head.clone(),
            name: check.name.clone(),
            source: CheckSource::Github,
            state: check.state,
            required: check.required,
            attempt: 0,
            command: String::new(),
            started: check.started,
            ended: check.ended,
            exit_code: None,
            reason: check.reason.clone(),
            log: None,
            url: check.url.clone(),
        };
        if stale.remove(&run.id()).as_ref() != Some(&run) {
            tx.put(&run);
        }
    }
    for gone in stale.keys() {
        tx.delete::<CheckRun>(gone);
    }
    Ok(())
}

fn retire_refresh(tx: &mut Tx<'_>, id: PullRequestId, asked_at: i64) -> Result<(), Refused> {
    let key = id.key();
    if tx.read().get::<RefreshPullRequest>(&key).map_err(invalid)?.is_some_and(|r| r.at <= asked_at) {
        tx.delete::<RefreshPullRequest>(&key);
    }
    Ok(())
}

fn matching_ticket<'a>(
    read: &Reader<'_>,
    tasks: &'a Tasks,
    repo: &Path,
    fresh: &PulledPullRequest,
) -> Result<Option<(TaskId, Option<&'a PullRequest>)>, Refused> {
    // Match an existing comparison before a key in the text, and keep its identity.
    let local = |review: &&PullRequest| {
        review.host() == PullRequestHost::Local
            && review.repo.as_deref() == Some(repo)
            && review.request.branches().is_some_and(|(head, _)| head == fresh.branch)
    };
    if let Some(review) = tasks.reviews().filter(|review| review.is_open()).find(local)
        && let Some(ticket) = review.ticket()
    {
        return Ok(Some((ticket, Some(review))));
    }
    let repo = repo_key(repo);
    for task in tasks.all().filter(|task| task.is_open()) {
        let Some(thread) = &task.threads.executing else { continue };
        if read.get::<StoredThread>(&thread.id).map_err(invalid)?.is_some_and(|stored| {
            stored.repo_key == repo && stored.meta.branch.as_deref() == Some(fresh.branch.as_str())
        }) {
            return Ok(Some((task.id, tasks.open_review_of(task.id).filter(local))));
        }
    }
    for text in [&fresh.branch, &fresh.title, &fresh.body] {
        let keys = ticket_keys(text);
        if let Some(task) = tasks.all().find(|task| {
            std::iter::once(task.key())
                .chain(task.aliases.iter().cloned())
                .any(|key| keys.contains(&key.to_ascii_uppercase()))
        }) {
            return Ok(Some((task.id, None)));
        }
    }
    Ok(None)
}

/// Keys can be embedded in names like `ada/ww-9514-update-invoice`. A Linear issue URL
/// (`linear.app/<org>/issue/WW-9585/<slug>`) counts as its key alone, not its slug.
fn ticket_keys(text: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for token in text.split_whitespace() {
        let (plain, url) = token.split_once("linear.app/").unwrap_or((token, ""));
        if let Some((_, rest)) = url.split_once("/issue/") {
            keys.extend(plain_keys(rest.split('/').next().unwrap_or_default()));
        }
        keys.extend(plain_keys(plain));
    }
    keys
}

fn plain_keys(text: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for word in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        let mut parts = word.split('-').peekable();
        while let Some(prefix) = parts.next() {
            if !prefix.is_empty()
                && prefix.bytes().any(|c| c.is_ascii_alphabetic())
                && let Some(number) = parts.peek()
                && !number.is_empty()
                && number.bytes().all(|c| c.is_ascii_digit())
            {
                keys.insert(format!("{}-{number}", prefix.to_ascii_uppercase()));
            }
        }
    }
    keys
}

fn actor(people: &People, account: Option<&String>) -> Actor {
    person_actor(people, account).unwrap_or(Actor::Host { host: HOST })
}

fn reviewer_list(
    old: Option<&PullRequest>,
    fresh: &PulledPullRequest,
    people: &People,
    newer_here: &[crate::Party],
) -> Vec<Reviewer> {
    let mut list = old.map_or_else(Vec::new, |review| review.reviewers.clone());
    let requested: Vec<_> = fresh.reviewers.iter().filter_map(|id| actor(people, Some(id)).party()).collect();
    let answered: Vec<_> = fresh
        .reviewer_answers
        .iter()
        .filter_map(|(id, answer)| Some((actor(people, Some(id)).party()?, answer)))
        .collect();
    list.retain(|reviewer| {
        matches!(reviewer.party, crate::Party::Bot { .. }) || newer_here.contains(&reviewer.party)
            || requested.contains(&reviewer.party) || answered.iter().any(|(party, _)| party == &reviewer.party)
            // Older submitted reviews can drop out of GitHub's response window.
            || (old.is_some_and(|review| review.host() == PullRequestHost::Github) && reviewer.answer.is_some())
    });
    for (party, answer) in
        requested.iter().filter(|party| !newer_here.contains(party)).map(|party| (party, None)).chain(
            answered
                .iter()
                .filter(|(party, _)| !requested.contains(party) && !newer_here.contains(party))
                .map(|(party, answer)| (party, Some(*answer))),
        )
    {
        if let Some(reviewer) = list.iter_mut().find(|r| r.party == *party) {
            reviewer.answer = answer.cloned();
        } else {
            list.push(Reviewer { answer: answer.cloned(), ..Reviewer::first(party.clone()) });
        }
    }
    list
}

fn review_request(
    kept: Option<&PullRequest>,
    fresh: &PulledPullRequest,
    people: &People,
    author: &Actor,
    admitted: bool,
    local: &Local,
) -> ReviewRequest {
    let mut request = kept.map_or_else(ReviewRequest::default, |old| old.request.clone());
    request.summary.clone_from(local.summary.as_ref().unwrap_or(&fresh.body));
    request.pin = None;
    request.hosted = Some(HostedPullRequest {
        number: fresh.number,
        draft: fresh.draft,
        checks: fresh.checks,
        checks_head: Some(fresh.head.clone()),
        checks_unreported: fresh.checks_unreported,
        checks_truncated: fresh.checks_truncated,
        head_repo: fresh.head_repo.clone(),
        in_scope: admitted || !fresh.open,
    });
    let at = request
        .snapshot
        .as_ref()
        .filter(|snap| snap.head == fresh.head && snap.base == fresh.base)
        .map_or(fresh.updated, |snap| snap.at);
    request.snapshot = Some(PullRequestSnapshot {
        base: fresh.base.clone(),
        head: fresh.head.clone(),
        branch: Some(fresh.branch.clone()),
        base_branch: Some(fresh.base_branch.clone()),
        files: Vec::new(),
        commits: Vec::new(),
        at,
    });
    request.waiting_on = if fresh.draft || fresh.changes_requested { WaitingOn::Author } else { WaitingOn::Reviewer };
    request.merged.clone_from(&fresh.merged);
    let verdict = if fresh.merged.is_some() {
        Some(Verdict::Merge)
    } else if fresh.open && !fresh.draft && fresh.approved {
        Some(Verdict::Approved)
    } else {
        None
    };
    request.answer =
        verdict.map(|verdict| ReviewAnswer { verdict, comment: None, line_comments: Vec::new(), replies: Vec::new() });
    conversation(&mut request, fresh, people, author, local);
    request
}

/// What this side has that a pull hasn't seen yet: where an unsent resolve stands, and the
/// things sent whose answer hasn't come back (by their hidden marker's nonce, and when they were written).
#[derive(Default)]
struct Local {
    /// Threads (by their id on GitHub) whose resolved state here stays what it is.
    resolved: BTreeMap<String, bool>,
    pending: BTreeMap<String, i64>,
    /// Reviewers whose state here is newer than what was read: one added whose request hasn't gone
    /// out yet, and the operator when they answered since.
    reviewers: Vec<crate::Party>,
    /// The title and summary written here, not on GitHub yet.
    title: Option<String>,
    summary: Option<String>,
    /// Comments (by their id on GitHub) rewritten here, or (none) deleted, not on GitHub yet.
    bodies: BTreeMap<String, Option<String>>,
    /// When it was read, which is when what was rewritten here was.
    now: i64,
}

impl Local {
    /// What comment `remote` was rewritten to here (none: deleted) and isn't yet on GitHub.
    fn rewritten(&self, remote: &RemoteId) -> Option<&Option<String>> {
        self.bodies.get(remote.id.as_deref()?)
    }

    /// What comment `remote` says here: its text, when it was rewritten, and whether it's deleted;
    /// `pulled` and `edited` when GitHub's is the latest.
    fn said(&self, remote: &RemoteId, pulled: String, edited: Option<i64>) -> (String, Option<i64>, bool) {
        match self.rewritten(remote) {
            Some(Some(text)) => (text.clone(), Some(self.now), false),
            Some(None) => (String::new(), None, true),
            None => (pulled, edited, false),
        }
    }

    /// What review `id`'s `field` (its title or summary) says here when GitHub's `pulled` text
    /// doesn't have it yet: as Linear's fields do, GitHub still has what the edit started from
    /// (or already has what it sends), so the edit stands; anything else is a change over there.
    fn kept_text(tx: &mut Tx<'_>, id: PullRequestId, field: &str, pulled: &str) -> Result<Option<String>, Refused> {
        let field = github_edits::text_field(id, field);
        let edits = tx.unsent_field_edits(github_edits::GITHUB, &field).map_err(invalid)?;
        let (Some(first), Some(last)) = (edits.first(), edits.last()) else { return Ok(None) };
        let pulled = serde_json::json!(pulled);
        if pulled == first.payload["was"] || pulled == first.value {
            return Ok(last.value.as_str().map(str::to_owned));
        }
        tx.reconcile_remote_field(&field, &pulled)?;
        Ok(None)
    }

    fn read(
        tx: &mut Tx<'_>,
        kept: Option<&PullRequest>,
        fresh: &PulledPullRequest,
        asked_at: i64,
    ) -> Result<Self, Refused> {
        let mut local = Self { now: tx.now(), ..Self::default() };
        let Some(kept) = kept else { return Ok(local) };
        local.title = Self::kept_text(tx, kept.id, "title", &fresh.title)?;
        local.summary = Self::kept_text(tx, kept.id, "summary", &fresh.body)?;
        let clean = |text: &str| github_edits::split_marker(text).0;
        let comments = fresh
            .comments
            .iter()
            .chain(fresh.threads.iter().flat_map(|thread| &thread.comments))
            .map(|comment| (comment.remote.id.as_deref(), clean(&comment.body)))
            .chain(fresh.rounds.iter().map(|round| (round.remote.id.as_deref(), clean(&round.body))));
        for (node, pulled) in comments {
            let Some(node) = node else { continue };
            let field = github_edits::body_field(kept.id, node);
            let edits = tx.unsent_field_edits(github_edits::GITHUB, &field).map_err(invalid)?;
            let (Some(first), Some(last)) = (edits.first(), edits.last()) else { continue };
            let pulled = serde_json::json!(pulled);
            if pulled == first.payload["was"] || pulled == first.value || first.value.is_null() {
                local.bodies.insert(node.to_owned(), last.value.as_str().map(str::to_owned));
            } else {
                tx.reconcile_remote_field(&field, &pulled)?;
            }
        }
        for row in github_edits::Outgoing::of(&tx.read(), kept.id).map_err(invalid)?.rows {
            if row.kind == github_edits::REQUEST_REVIEWER
                && let Ok(party) = serde_json::from_value(row.payload["party"].clone())
            {
                local.reviewers.push(party);
            }
            if let (Some(nonce), Some(at)) = (row.payload["nonce"].as_str(), row.payload["at"].as_i64()) {
                local.pending.insert(nonce.to_owned(), at);
            }
        }
        // GitHub may have been read before the operator's answer reached it.
        if kept.request.timeline.iter().any(|event| {
            event.by == Actor::Operator
                && matches!(&event.what, PullRequestChange::Submitted { verdict, .. } if *verdict != Verdict::Commented)
                && (event.at >= asked_at || local.pending.values().any(|at| *at == event.at))
        }) {
            local.reviewers.push(crate::Party::operator());
        }
        for thread in &fresh.threads {
            let Some(mine) = kept
                .request
                .threads
                .iter()
                .find(|t| t.remote.as_ref().and_then(|r| r.id.as_deref()) == Some(thread.id.as_str()))
            else {
                continue;
            };
            let field = github_edits::state_field(kept.id, mine.id);
            let edits = tx.unsent_field_edits(github_edits::GITHUB, &field).map_err(invalid)?;
            let (Some(first), Some(last)) = (edits.first(), edits.last()) else { continue };
            let pulled = serde_json::json!(thread.resolved);
            // As Linear's fields do: GitHub still has what the edit started from (or already has
            // what it sends), so the edit stands; anything else is a change over there.
            if pulled == first.payload["was"] || pulled == first.value {
                local.resolved.insert(thread.id.clone(), last.value.as_bool().unwrap_or(thread.resolved));
            } else {
                tx.reconcile_remote_field(&field, &pulled)?;
            }
        }
        Ok(local)
    }
}

fn conversation(
    request: &mut ReviewRequest,
    fresh: &PulledPullRequest,
    people: &People,
    author: &Actor,
    local: &Local,
) {
    let clean = |text: &str| github_edits::split_marker(text).0;
    let nonce_of = |text: &str| github_edits::split_marker(text).1.filter(|nonce| local.pending.contains_key(nonce));
    let mut ids = BTreeMap::new();
    let mut next = 0;
    for thread in &request.threads {
        next = next.max(thread.id);
        if let Some(id) = thread.remote.as_ref().and_then(|remote| remote.id.as_deref()) {
            ids.insert(id, thread.id);
        }
    }
    // Gone from GitHub, or past the threads a pull reads: what was said in it only here still stands,
    // and so does the thread around it.
    let still_said = fresh.threads.iter().filter(|thread| !thread.comments.is_empty());
    let on_github: BTreeSet<&str> = still_said.map(|thread| thread.id.as_str()).collect();
    let left: Vec<CommentThread> = request
        .threads
        .iter()
        .filter(|thread| {
            let id = thread.remote.as_ref().and_then(|remote| remote.id.as_deref());
            id.is_some_and(|id| !on_github.contains(id)) && thread.comments.iter().any(|said| said.remote.is_none())
        })
        .cloned()
        .collect();
    let was_hosted: BTreeSet<_> =
        ids.values().copied().filter(|id| left.iter().all(|thread| thread.id != *id)).collect();
    request.timeline.retain(|event| match &event.what {
        PullRequestChange::Requested { .. } | PullRequestChange::Merged { .. } => false,
        PullRequestChange::Submitted { remote, .. } | PullRequestChange::Comment { remote, .. } => remote.is_none(),
        PullRequestChange::Commented { thread } => !was_hosted.contains(thread),
        _ => true,
    });
    let mut threads: Vec<_> = request.threads.iter().filter(|t| t.remote.is_none()).cloned().collect();
    threads.extend(left.iter().cloned());
    // What was said here in a thread that's on GitHub, and hasn't gone out, is still said.
    let mut unsent: BTreeMap<String, Vec<ThreadComment>> = request
        .threads
        .iter()
        .filter_map(|thread| {
            let id = thread.remote.as_ref()?.id.clone()?;
            Some((id, thread.comments.iter().filter(|comment| comment.remote.is_none()).cloned().collect()))
        })
        .collect();
    // Sent, and its answer not back: the pulled one is it. A private one never went, whatever it says.
    let mut claimed: Vec<(String, String)> = Vec::new();
    let mut reused = BTreeMap::<String, u64>::new();
    let round_nonce: BTreeMap<&str, (String, i64)> = fresh
        .rounds
        .iter()
        .filter_map(|round| {
            let nonce = nonce_of(&round.body)?;
            Some((round.remote.id.as_deref()?, (nonce.clone(), local.pending[&nonce])))
        })
        .collect();
    for (_, at) in round_nonce.values() {
        if let Some(position) = request.timeline.iter().position(|event| {
            event.at == *at && matches!(event.what, PullRequestChange::Submitted { remote: None, private: false, .. })
        }) {
            request.timeline.remove(position);
        }
    }
    for comment in &fresh.comments {
        if nonce_of(&comment.body).is_some()
            && let Some(position) = request.timeline.iter().position(|event| {
                matches!(&event.what, PullRequestChange::Comment { text, remote: None, private: false, .. }
                    if *text == clean(&comment.body))
            })
        {
            request.timeline.remove(position);
        }
    }
    for thread in &fresh.threads {
        for (index, comment) in thread.comments.iter().enumerate() {
            let in_round = comment.round.as_deref().is_some_and(|round| round_nonce.contains_key(round));
            if nonce_of(&comment.body).is_some() || in_round {
                claimed.push((thread.id.clone(), clean(&comment.body)));
                if index == 0
                    && in_round
                    && !ids.contains_key(thread.id.as_str())
                    && let Some(position) = threads.iter().position(|local| {
                        local.path.as_deref() == Some(thread.path.as_str())
                            && local.remote.is_none()
                            && !local.is_private()
                            && local.comments.first().is_some_and(|first| first.text == clean(&comment.body))
                    })
                {
                    reused.insert(thread.id.clone(), threads.remove(position).id);
                }
            }
        }
    }
    for (thread, text) in claimed {
        if let Some(comments) = unsent.get_mut(&thread)
            && let Some(position) = comments.iter().position(|comment| !comment.private && comment.text == text)
        {
            comments.remove(position);
        }
    }
    let mut comments_by_round = BTreeMap::<&str, Vec<(i64, SubmittedComment)>>::new();
    let rounds: BTreeSet<_> = fresh.rounds.iter().filter_map(|r| r.remote.id.as_deref()).collect();
    let mut timeline = std::mem::take(&mut request.timeline);
    timeline.insert(
        0,
        PullRequestEvent {
            at: fresh.created,
            by: author.clone(),
            what: PullRequestChange::Requested { version: None },
        },
    );
    for thread in &fresh.threads {
        let Some(first) = thread.comments.first() else { continue };
        // Deleted here, and not yet there: its thread goes with it, as it does there, unless something
        // was said in it that's only here.
        let mut only_here = unsent.remove(&thread.id).unwrap_or_default();
        if only_here.is_empty() && thread.comments.iter().all(|c| matches!(local.rewritten(&c.remote), Some(None))) {
            continue;
        }
        let id = ids.get(thread.id.as_str()).or_else(|| reused.get(&thread.id)).copied().unwrap_or_else(|| {
            next += 1;
            next
        });
        // What's only here goes where it was said among GitHub's, never before what started the thread.
        let mut comments: Vec<(Option<usize>, ThreadComment)> = thread
            .comments
            .iter()
            .enumerate()
            .map(|(index, c)| {
                let (text, edited, deleted) = local.said(&c.remote, clean(&c.body), c.edited);
                let said = ThreadComment {
                    by: actor(people, c.by.as_ref()),
                    at: c.at,
                    text,
                    remote: Some(c.remote.clone()),
                    edited,
                    deleted,
                    private: false,
                };
                (Some(index), said)
            })
            .collect();
        comments.extend(only_here.drain(..).map(|said| (None, said)));
        comments[1..].sort_by_key(|(_, said)| said.at);
        let place: BTreeMap<usize, usize> =
            comments.iter().enumerate().filter_map(|(at, (index, _))| Some(((*index)?, at))).collect();
        threads.push(CommentThread {
            id,
            path: Some(thread.path.clone()),
            line: thread.line,
            end_line: thread.end_line,
            old_side: thread.old_side,
            start_old_side: thread.start_old_side,
            code: None,
            comments: comments.into_iter().map(|(_, said)| said).collect(),
            remote: Some(RemoteId { id: Some(thread.id.clone()), url: first.remote.url.clone() }),
            resolved: local.resolved.get(&thread.id).copied().unwrap_or(thread.resolved),
            outdated: thread.outdated,
        });
        for (index, comment) in thread.comments.iter().enumerate() {
            if let Some(round) = comment.round.as_deref().filter(|id| rounds.contains(id)) {
                let index = place[&index];
                comments_by_round.entry(round).or_default().push((comment.at, SubmittedComment { thread: id, index }));
            } else if index == 0 {
                timeline.push(PullRequestEvent {
                    at: comment.at,
                    by: actor(people, comment.by.as_ref()),
                    what: PullRequestChange::Commented { thread: id },
                });
            }
        }
    }
    for round in &fresh.rounds {
        let mut comments = round.remote.id.as_deref().and_then(|id| comments_by_round.remove(id)).unwrap_or_default();
        comments.sort_by_key(|(at, _)| *at);
        let comments: Vec<_> = comments.into_iter().map(|(_, comment)| comment).collect();
        let (note, edited, _) = local.said(&round.remote, clean(&round.body), round.edited);
        timeline.push(PullRequestEvent {
            at: round.at,
            by: actor(people, round.by.as_ref()),
            what: PullRequestChange::Submitted {
                verdict: round.verdict.clone(),
                comment: Some(note).filter(|s| !s.is_empty()),
                threads: comments.iter().filter(|c| c.index == 0).map(|c| c.thread).collect(),
                round: Some(comments),
                remote: Some(round.remote.clone()),
                edited,
                private: false,
            },
        });
    }
    timeline.extend(fresh.comments.iter().map(|comment| {
        let (text, edited, deleted) = local.said(&comment.remote, clean(&comment.body), comment.edited);
        PullRequestEvent {
            at: comment.at,
            by: actor(people, comment.by.as_ref()),
            what: PullRequestChange::Comment {
                text,
                remote: Some(comment.remote.clone()),
                edited,
                deleted,
                private: false,
            },
        }
    }));
    if let Some(merged) = &fresh.merged {
        timeline.push(PullRequestEvent {
            at: merged.at,
            by: Actor::Host { host: HOST },
            what: PullRequestChange::Merged { commit: merged.commit.clone(), subject: merged.subject.clone() },
        });
    }
    // The round that started one of those is GitHub's to say, and it no longer says it did.
    for thread in left {
        let shown = timeline
            .iter()
            .any(|event| matches!(event.what, PullRequestChange::Commented { thread: id } if id == thread.id));
        if let Some(first) = thread.comments.first().filter(|_| !shown) {
            let what = PullRequestChange::Commented { thread: thread.id };
            timeline.push(PullRequestEvent { at: first.at, by: first.by.clone(), what });
        }
    }
    threads.sort_by_key(|thread| thread.id);
    timeline.sort_by_key(|event| event.at);
    request.threads = threads;
    request.timeline = timeline;
}

pub(super) fn move_ticket(tx: &mut Tx<'_>, review: &PullRequest, by: Actor) -> Result<(), Refused> {
    let Some(id) = review.ticket() else { return Ok(()) };
    let Some(mut task) = tx.read().get::<crate::Task>(&id.key()).map_err(invalid)?.filter(crate::Task::is_open) else {
        return Ok(());
    };
    let to = if review.request.merged.is_some() {
        Status::Done
    } else if review.is_open()
        && (review.host() == PullRequestHost::Local || review.request.hosted.as_ref().is_some_and(|pr| pr.in_scope))
    {
        if review.state() == crate::model::PullRequestState::ChangesRequested {
            Status::InDevelopment
        } else {
            Status::InReview
        }
    } else {
        return Ok(());
    };
    if task.status != to {
        let before = task.clone();
        let (from, at) = (task.status, tx.now());
        task.status = to;
        task.triaged |= to.decides();
        task.updated = at;
        task.idle = false;
        if from == Status::Blocked || !to.is_open() {
            task.asked.clear();
            task.answered.clear();
            task.unblocks_to = None;
        }
        tx.put(&task);
        if super::linear_edits::connection_on(&tx.read(), &task).map_err(invalid)? {
            super::linear_edits::queue_issue(tx, &before, &task)?;
        }
        let cause = if to == Status::InReview {
            Cause::ReviewRequested { review: review.id }
        } else {
            Cause::Reviewed { review: review.id }
        };
        append_history(tx, id, &[Entry { at, actor: by, change: Change::Status { from, to, cause: Some(cause) } }])?;
    }
    Ok(())
}

/// Link a pull request to an existing ticket, in the local store only.
#[derive(Debug)]
pub struct LinkPullRequest {
    pub review: PullRequestId,
    pub ticket: String,
}

impl Action for LinkPullRequest {
    fn name(&self) -> &'static str {
        "review.link_ticket"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !matches!(tx.actor(), DataActor::App | DataActor::Operator) {
            return Err(Refused::NotAllowed("Only the operator can link a pull request".into()));
        }
        let tasks = crate::data::load(&tx.read()).map_err(invalid)?;
        let key = self.ticket.trim();
        let ticket = resolve_task(&tx.read(), key)
            .map_err(invalid)?
            .filter(|id| tasks.get(*id).is_some())
            .ok_or_else(|| Refused::Invalid(format!("There's no ticket {key}")))?;
        let mut review = tasks
            .review(self.review)
            .cloned()
            .filter(|review| review.ticket().is_none())
            .ok_or_else(|| Refused::Invalid("This pull request no longer needs a ticket".into()))?;
        if review.is_open() && tasks.open_review_of(ticket).is_some() {
            return Err(Refused::Invalid(format!("{} already has an open pull request", tasks.key_of(ticket))));
        }
        if let PullRequestOn::Thread { thread } = &review.on {
            review.linked_from = Some(thread.clone());
            review.requester.get_or_insert_with(|| thread.clone());
        }
        review.on = PullRequestOn::Ticket { ticket };
        tx.put(&review);
        move_ticket(tx, &review, Actor::Operator)
    }
}

#[cfg(test)]
mod tests {
    use ar_data::Hub;

    use super::*;
    use crate::connection::{ConnectionAction, HostedRepo};
    use crate::{Account, NewPullRequest, NewTask, Op, Role, TaskAction};

    fn connector() -> DataActor {
        DataActor::Connector { name: HOST.key().into() }
    }

    fn task(hub: &Hub, title: &str) -> TaskId {
        let action = TaskAction::new(Role::Operator, Op::Create(NewTask { title: title.into(), ..NewTask::default() }));
        hub.apply(&DataActor::Operator, &action).unwrap();
        action.take().unwrap().1.all().last().unwrap().id
    }

    #[test]
    fn a_thread_updates_its_own_pull_request_after_it_is_linked_to_a_ticket() {
        let hub = Hub::in_memory().unwrap();
        let ticket = task(&hub, "Patch ticket");
        let thread = crate::ThreadRef { repo: "/demo".into(), id: "chat".into() };
        let actor = DataActor::Agent { thread: thread.id.clone() };
        let ask = |summary: &str| {
            let op = Op::RequestReview {
                review: NewPullRequest {
                    title: "Patch".into(),
                    request: ReviewRequest { summary: summary.into(), ..ReviewRequest::default() },
                    ..NewPullRequest::default()
                },
                texts: BTreeMap::new(),
            };
            let action = TaskAction::new(Role::Agent { thread: thread.clone() }, op);
            hub.apply(&actor, &action).unwrap();
            action.take().unwrap()
        };
        let (opened, tasks) = ask("First pass");
        let id = opened.review.unwrap();
        assert_eq!(tasks.review(id).unwrap().on, PullRequestOn::Thread { thread: thread.clone() });
        hub.apply(&DataActor::Operator, &LinkPullRequest { review: id, ticket: ticket.key() }).unwrap();
        let (updated, tasks) = ask("Updated from the same chat");
        assert!(tasks.executed_by(&thread).is_none());
        assert_eq!(updated.review, Some(id));
        assert!(!updated.review_opened);
        assert_eq!(tasks.reviews().count(), 1);
        assert_eq!(tasks.review(id).unwrap().ticket(), Some(ticket));
        assert!(matches!(&tasks.review(id).unwrap().request.timeline.last().unwrap().what,
            PullRequestChange::Comment { text, .. } if text == "Updated from the same chat"
        ));
    }

    #[test]
    fn asking_for_a_named_tickets_pull_request_doesnt_make_it_the_calling_threads_own() {
        let hub = Hub::in_memory().unwrap();
        let ticket = task(&hub, "Patch ticket");
        let thread = crate::ThreadRef { repo: "/demo".into(), id: "chat".into() };
        let actor = DataActor::Agent { thread: thread.id.clone() };
        let ask = |ticket| {
            let op = Op::RequestReview {
                review: NewPullRequest { title: "Patch".into(), ticket, ..NewPullRequest::default() },
                texts: BTreeMap::new(),
            };
            let action = TaskAction::new(Role::Agent { thread: thread.clone() }, op);
            hub.apply(&actor, &action).unwrap();
            action.take().unwrap()
        };
        let (named, tasks) = ask(Some(ticket));
        assert_eq!(tasks.review(named.review.unwrap()).unwrap().requester.as_ref(), Some(&thread));
        let (own, tasks) = ask(None);
        assert!(own.review_opened);
        assert_ne!(own.review, named.review);
        assert_eq!(tasks.reviews().count(), 2);
        assert_eq!(tasks.review(own.review.unwrap()).unwrap().on, PullRequestOn::Thread { thread });
    }

    #[test]
    fn a_repo_whose_pull_requests_are_switched_off_stores_none() {
        let hub = Hub::in_memory().unwrap();
        let viewer = PulledPerson {
            app: false,
            github: None,
            active: true,
            id: "ada".into(),
            name: "Ada".into(),
            login: Some("ada".into()),
            email: None,
            avatar: None,
            url: None,
        };
        let repo = PathBuf::from("/demo");
        hub.apply(
            &connector(),
            &ConnectionAction::Verified {
                host: HOST,
                viewer: Account { id: viewer.id.clone(), login: viewer.login.clone(), url: None },
                teams: Vec::new(),
                repos: vec![HostedRepo { name: "o/demo".into(), path: repo.clone(), reachable: true, push: None }],
                from_cli: false,
            },
        )
        .unwrap();
        let fresh = PulledPullRequest {
            id: "node".into(),
            number: 17,
            url: "https://github.com/o/demo/pull/17".into(),
            title: "A change".into(),
            body: String::new(),
            author: Some(viewer.id.clone()),
            reviewers: Vec::new(),
            branch: "sample".into(),
            head_repo: None,
            head: "head".into(),
            base_branch: "main".into(),
            base: "base".into(),
            created: 1,
            updated: 2,
            open: true,
            draft: false,
            changes_requested: false,
            approved: false,
            reviewer_answers: BTreeMap::new(),
            involves_viewer: true,
            checks: PullRequestChecks::Passing,
            check_runs: Vec::new(),
            checks_unreported: false,
            checks_truncated: false,
            merged: None,
            rounds: Vec::new(),
            threads: Vec::new(),
            comments: Vec::new(),
        };
        let page = PulledPullRequests {
            repo: repo.clone(),
            scope: "o/demo".into(),
            selection: PullRequests::InvolvingMe,
            viewer,
            people: Vec::new(),
            reviews: vec![fresh],
            missing: Vec::new(),
            backfill: false,
            asked_at: 3,
        };
        let store = || hub.apply(&connector(), &crate::HostedAction::StoreReviews(Box::new(page.clone()))).unwrap();
        let count = || hub.read(|read| Ok(read.all::<PullRequest>()?.len())).unwrap();
        let set = |on| hub.apply(&DataActor::Operator, &ConnectionAction::SetRepo { repo: repo.clone(), on }).unwrap();
        set(false);
        store();
        assert_eq!(count(), 0, "the repo's own switch is read where the pull is stored");
        set(true);
        store();
        assert_eq!(count(), 1);
    }

    #[test]
    fn branch_promotes_a_local_review_before_a_title_key_and_replays_in_place() {
        let hub = Hub::in_memory().unwrap();
        let viewer = PulledPerson {
            app: false,
            github: None,
            active: true,
            id: "ada".into(),
            name: "Ada".into(),
            login: Some("ada".into()),
            email: None,
            avatar: None,
            url: None,
        };
        let repo = PathBuf::from("/demo");
        hub.apply(
            &connector(),
            &ConnectionAction::Verified {
                host: HOST,
                viewer: Account { id: viewer.id.clone(), login: viewer.login.clone(), url: None },
                teams: Vec::new(),
                repos: vec![HostedRepo { name: "o/demo".into(), path: repo.clone(), reachable: true, push: None }],
                from_cli: false,
            },
        )
        .unwrap();
        let branch = task(&hub, "Branch ticket");
        let title = task(&hub, "Mentioned ticket");
        let snapshot = PullRequestSnapshot {
            base: "base".into(),
            head: "head".into(),
            branch: Some("sample".into()),
            base_branch: Some("main".into()),
            files: Vec::new(),
            commits: Vec::new(),
            at: 2,
        };
        let action = TaskAction::new(
            Role::Operator,
            Op::RequestReview {
                review: NewPullRequest {
                    title: "Local work".into(),
                    repo: Some(repo.clone()),
                    ticket: Some(branch),
                    request: ReviewRequest { snapshot: Some(snapshot.clone()), ..ReviewRequest::default() },
                    ..NewPullRequest::default()
                },
                texts: BTreeMap::new(),
            },
        );
        hub.apply(&DataActor::Operator, &action).unwrap();
        let id = action.take().unwrap().0.review.unwrap();
        // What was said on it while it was local never went to GitHub.
        let said = |path: Option<&str>| Op::ReviewComment {
            id,
            thread: None,
            text: Some("Said here".into()),
            resolve: None,
            path: path.map(Into::into),
            lines: None,
            code: None,
        };
        for op in [said(None), said(Some("a.rs"))] {
            hub.apply(&DataActor::Operator, &TaskAction::new(Role::Operator, op)).unwrap();
        }
        let fresh = PulledPullRequest {
            id: "node".into(),
            number: 17,
            url: "https://github.com/o/demo/pull/17".into(),
            title: format!("Work on {title}"),
            body: "A description".into(),
            author: Some(viewer.id.clone()),
            reviewers: Vec::new(),
            branch: "sample".into(),
            head_repo: None,
            head: "head".into(),
            base_branch: "main".into(),
            base: "base".into(),
            created: 1,
            updated: 2,
            open: true,
            draft: false,
            changes_requested: true,
            approved: false,
            reviewer_answers: BTreeMap::new(),
            involves_viewer: true,
            checks: PullRequestChecks::Failing,
            check_runs: Vec::new(),
            checks_unreported: false,
            checks_truncated: false,
            merged: None,
            rounds: Vec::new(),
            threads: Vec::new(),
            comments: Vec::new(),
        };
        let mut page = PulledPullRequests {
            repo,
            scope: "o/demo".into(),
            selection: PullRequests::InvolvingMe,
            viewer,
            people: Vec::new(),
            reviews: vec![fresh],
            missing: Vec::new(),
            backfill: false,
            asked_at: 3,
        };
        let store = |page: &PulledPullRequests| {
            hub.apply(&connector(), &crate::HostedAction::StoreReviews(Box::new(page.clone()))).unwrap()
        };
        store(&page);
        let got = || hub.read(|read| review(read, id)).unwrap().unwrap();
        assert_eq!(got().ticket(), Some(branch));
        assert_eq!(got().key(), "demo#17");
        assert!(got().request.threads[0].is_private());
        assert!(got().request.timeline.iter().any(PullRequestEvent::is_private));
        assert!(got().awaits_operator());
        let saved = got();
        store(&page);
        assert_eq!(got(), saved);
        let change = TaskAction::new(
            Role::Operator,
            Op::ReviewComment {
                id,
                thread: None,
                text: Some("A comment".into()),
                resolve: None,
                path: None,
                lines: None,
                code: None,
            },
        );
        // A pull request is commented on here too, and the comment goes to GitHub.
        hub.apply(&DataActor::Operator, &change).unwrap();
        assert_eq!(hub.read(|read| Ok(read.all::<PullRequest>()?.len())).unwrap(), 1);
        assert_eq!(
            hub.read(|read| read.get::<crate::Task>(&branch.key())).unwrap().unwrap().status,
            Status::InDevelopment
        );

        page.reviews[0].changes_requested = false;
        page.reviews[0].approved = true;
        store(&page);
        let approved = got();
        assert_eq!(approved.state(), crate::model::PullRequestState::Approved);
        assert!(approved.is_open() && approved.request.awaits_merge());
        assert!(!approved.awaits_agent_merge());
        assert!(!crate::sync::answer_message(&approved, 0, true).contains("Squash-merge"));
        assert!(hub.read(crate::data::load).unwrap().review_for_request(&approved.on).is_err());

        let pr = &mut page.reviews[0];
        pr.open = false;
        pr.updated = 4;
        pr.merged = Some(MergeCommit { commit: "merged".into(), subject: "Land the patch".into(), at: 4 });
        store(&page);
        assert_eq!(got().state(), crate::model::PullRequestState::Merged);
        assert_eq!(hub.read(|read| read.get::<crate::Task>(&branch.key())).unwrap().unwrap().status, Status::Done);
    }

    fn pulled(number: u64, branch: &str, title: &str, body: &str) -> PulledPullRequest {
        PulledPullRequest {
            id: format!("node{number}"),
            number,
            url: format!("https://github.com/o/demo/pull/{number}"),
            title: title.into(),
            body: body.into(),
            author: Some("ada".into()),
            reviewers: Vec::new(),
            branch: branch.into(),
            head_repo: None,
            head: "head".into(),
            base_branch: "main".into(),
            base: "base".into(),
            created: 1,
            updated: 2,
            open: true,
            draft: false,
            changes_requested: false,
            approved: false,
            reviewer_answers: BTreeMap::new(),
            involves_viewer: true,
            checks: PullRequestChecks::Passing,
            check_runs: Vec::new(),
            checks_unreported: false,
            checks_truncated: false,
            merged: None,
            rounds: Vec::new(),
            threads: Vec::new(),
            comments: Vec::new(),
        }
    }

    #[test]
    fn a_pull_keeps_responded_people_pending_people_and_local_bots() {
        let mut pr = pulled(1, "work", "Work", "");
        let operator = crate::Party::operator();
        let bot = crate::Party::Bot { id: "helper".into() };
        let waiting = crate::Party::Person { id: "pat".into() };
        let people = BTreeMap::from([("ada".into(), crate::model::OPERATOR.to_owned()), ("pat".into(), "pat".into())]);
        let old = PullRequest {
            id: PullRequestId(1),
            title: "Work".into(),
            repo: None,
            on: PullRequestOn::Unlinked,
            reviewers: vec![Reviewer { answer: Some(Verdict::Commented), ..Reviewer::first(bot.clone()) }],
            linked_from: None,
            requester: None,
            merger: false,
            created_by: Actor::App,
            status: PullRequestStatus::Open,
            request: ReviewRequest::default(),
            created: 1,
            updated: 1,
            remote: None,
        };
        pr.reviewers = vec!["pat".into()];
        pr.reviewer_answers.insert("ada".into(), Verdict::Approved);
        let refreshed = PullRequest { reviewers: reviewer_list(Some(&old), &pr, &people, &[]), ..old };
        assert_eq!(refreshed.reviewer(&operator).unwrap().answer, Some(Verdict::Approved));
        assert_eq!(refreshed.reviewer(&bot).unwrap().answer, Some(Verdict::Commented));
        assert!(refreshed.awaits(&waiting));
        assert!(!refreshed.awaits(&operator));
        assert!(!refreshed.awaits(&bot));
        pr.reviewers.push("ada".into());
        let reviewers = reviewer_list(Some(&refreshed), &pr, &people, &[]);
        assert_eq!(reviewers.iter().find(|r| r.party == operator).unwrap().answer, None, "asked again");
    }

    #[test]
    fn an_approval_stands_until_its_giver_answers_otherwise_or_is_asked_again() {
        let said = |by: &Actor, verdict| PullRequestEvent {
            at: 1,
            by: by.clone(),
            what: PullRequestChange::Submitted {
                verdict,
                comment: None,
                threads: Vec::new(),
                round: None,
                remote: None,
                edited: None,
                private: false,
            },
        };
        let me = Actor::Operator;
        let pat = Actor::Person { id: "pat".into() };
        let mut review = PullRequest {
            id: PullRequestId(1),
            title: "Work".into(),
            repo: None,
            on: PullRequestOn::Unlinked,
            reviewers: Vec::new(),
            linked_from: None,
            requester: None,
            merger: false,
            created_by: Actor::App,
            status: PullRequestStatus::Open,
            request: ReviewRequest::default(),
            created: 1,
            updated: 1,
            remote: None,
        };
        review.request.timeline.push(said(&pat, Verdict::Approved));
        assert!(!review.approved_by(&me), "someone else's");
        review.request.timeline.push(said(&me, Verdict::Approved));
        review.request.timeline.push(said(&me, Verdict::Commented));
        assert!(review.approved_by(&me), "though they were never asked, and commented since");
        review.reviewers = vec![Reviewer::first(crate::Party::operator())];
        assert!(!review.approved_by(&me), "asked again");
        review.reviewers[0].answer = Some(Verdict::Approved);
        assert!(review.approved_by(&me));
        review.request.timeline.push(said(&me, Verdict::ChangesRequested));
        assert!(!review.approved_by(&me));
    }

    fn linked(hub: &Hub, remote: &str) -> Option<TaskId> {
        hub.read(|read| Ok(by_remote(read, remote)?.unwrap().ticket())).unwrap()
    }

    fn key_of(hub: &Hub, id: TaskId) -> String {
        hub.read(|read| Ok(read.get::<crate::Task>(&id.key())?.unwrap().key())).unwrap()
    }

    #[test]
    fn description_and_url_keys_link_and_unlinked_reviews_match_again() {
        let hub = Hub::in_memory().unwrap();
        let viewer = PulledPerson {
            app: false,
            github: None,
            active: true,
            id: "ada".into(),
            name: "Ada".into(),
            login: Some("ada".into()),
            email: None,
            avatar: None,
            url: None,
        };
        let repo = PathBuf::from("/demo");
        hub.apply(
            &connector(),
            &ConnectionAction::Verified {
                host: HOST,
                viewer: Account { id: viewer.id.clone(), login: viewer.login.clone(), url: None },
                teams: Vec::new(),
                repos: vec![HostedRepo { name: "o/demo".into(), path: repo.clone(), reachable: true, push: None }],
                from_cli: false,
            },
        )
        .unwrap();
        let store = |reviews: Vec<PulledPullRequest>| {
            let page = PulledPullRequests {
                repo: repo.clone(),
                scope: "o/demo".into(),
                selection: PullRequests::InvolvingMe,
                viewer: viewer.clone(),
                people: Vec::new(),
                reviews,
                missing: Vec::new(),
                backfill: false,
                asked_at: 3,
            };
            hub.apply(&connector(), &crate::HostedAction::StoreReviews(Box::new(page))).unwrap();
        };
        let described = task(&hub, "Described");
        let url = task(&hub, "By URL");
        let late = task(&hub, "Late");
        let branchy = task(&hub, "By branch");
        let (described_key, url_key) = (key_of(&hub, described), key_of(&hub, url));

        // A key in the description links, after the branch and title found nothing.
        store(vec![pulled(1, "work", "A change", &format!("Part of {described_key}."))]);
        assert_eq!(linked(&hub, "node1"), Some(described));

        // A Linear issue URL counts as its key, not its slug.
        let text = format!("See https://linear.app/org/issue/{url_key}/fix-thing-{}-now", 1);
        store(vec![pulled(2, "other", "A change", &text)]);
        assert_eq!(linked(&hub, "node2"), Some(url));

        // The branch is read before the title and the description.
        let branch = format!("ada/{}-x", key_of(&hub, branchy).to_lowercase());
        store(vec![pulled(3, &branch, "A change", &url_key)]);
        assert_eq!(linked(&hub, "node3"), Some(branchy));

        // A ticket that already has an open pull request isn't linked a second time.
        store(vec![pulled(6, "again", "A change", &described_key)]);
        assert_eq!(linked(&hub, "node6"), None);

        // A look-alike that names no ticket stays Unlinked.
        store(vec![pulled(4, "work", "ISO-9001 audit", "Follows ISO-9001 and v2-3")]);
        assert_eq!(linked(&hub, "node4"), None);

        // Once its ticket exists, the next pull links it.
        let late_key = key_of(&hub, late);
        store(vec![pulled(5, "late", "A change", "Nothing yet")]);
        assert_eq!(linked(&hub, "node5"), None);
        let mut again = pulled(5, "late", "A change", &format!("Fixes {late_key}"));
        again.updated = 3;
        store(vec![again]);
        assert_eq!(linked(&hub, "node5"), Some(late));

        // A review already on a ticket stays there when its text names another.
        let mut moved = pulled(1, "work", "A change", &format!("Part of {url_key}"));
        moved.updated = 3;
        store(vec![moved]);
        assert_eq!(linked(&hub, "node1"), Some(described));
        assert_eq!(linked(&hub, "node4"), None);
    }
}
