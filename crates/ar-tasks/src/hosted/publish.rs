//! Making a local pull request one on GitHub, on the operator's word alone ([`PublishAction::Start`]).
//!
//! It goes out as two effects, each queued by the acknowledgement of the one before: its branch is
//! pushed ([`BRANCH_PUSH`], by a connector that does nothing else, [`GIT_PUSH`]), then the pull request
//! is made ([`CREATE`]). Until GitHub has answered that, it's a local one like any other, and a
//! failure on the way leaves it so: that it's being published is only the effect waiting to go out.
//! Then one write makes it the hosted one ([`become_hosted`]), under the id it had, which `PR-12`
//! still names, and queues the operator's open threads as one review.
//!
//! Nothing else said on it goes: bots' and agents' words, comments on the whole, what's resolved, and
//! what was said after the operator confirmed are marked private in that same write, before
//! anything is queued.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ar_data::sync::Unsent;
use ar_data::{Action, Actor as DataActor, Error, Reader, Refused, Tx};
use ar_repo::push::Hunks;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::github_edits::{EDIT, EditPush, GITHUB, REPLY, REVIEW, ReplyPush, ReviewPush, Target, new_thread, nonce};
use super::pull_requests::{RefreshPullRequest, keep_private, move_ticket};
use crate::PullRequestHost;
use crate::connection::{connection, repo_sync_off};
use crate::data::invalid;
use crate::model::{
    Actor, CommentThread, LineRange, PullRequestChange, PullRequestEvent, PullRequestSnapshot, ThreadComment, WaitingOn,
};
use crate::pull_request::{HostedPullRequest, PullRequest, PullRequestChecks, PullRequestId, PullRequestStatus};
use crate::pull_request_git::{self, PullRequestGit, PullRequestGitRequest};
use crate::remote::{Host, Remote};
use crate::review_delivery::{self, Kind};

/// The connector that pushes the branch, and so the outbox's name for it.
pub const GIT_PUSH: &str = "git_push";

pub const BRANCH_PUSH: &str = "branch.push";
pub const CREATE: &str = "pr.create";

/// The pull request here, and the repository (`owner/name`) it's to be made in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub review: PullRequestId,
    pub scope: String,
}

/// A thread that goes with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Going {
    /// Its number here.
    pub n: u64,
    /// How many of its comments there were when the operator confirmed: what's said later stays.
    pub comments: usize,
    /// The lines it goes on; none for its whole file.
    pub lines: Option<LineRange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchPush {
    pub target: Draft,
    pub nonce: String,
    pub repo: PathBuf,
    pub branch: String,
    /// The branch it's to be merged into.
    pub base: String,
    /// Where the work left it.
    pub merge_base: String,
    pub head: String,
    pub threads: Vec<Going>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePush {
    pub target: Draft,
    pub nonce: String,
    pub branch: String,
    pub base: String,
    pub title: String,
    /// Its summary.
    pub body: String,
    pub threads: Vec<Going>,
}

/// The pull request on GitHub, as GitHub has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub id: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    /// Without the hidden marker.
    pub body: String,
    pub head: String,
    /// The tip of its base branch.
    pub base: String,
    pub created: i64,
    pub updated: i64,
}

/// What publishing a pull request would do, as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub branch: String,
    pub base: String,
    pub head: String,
    pub threads: Vec<Going>,
    /// How many comments go with it, and how many stay.
    pub sent: usize,
    pub kept: usize,
    merge_base: String,
}

/// The kinds [`repos`] is read from.
pub const REPO_KINDS: &[&str] =
    &[<crate::Connection as ar_data::Entity>::KIND, <crate::connection::RepoSync as ar_data::Entity>::KIND];

/// The repos whose pull requests can be made on GitHub, by folder, each with its name there.
pub fn repos(read: &Reader<'_>) -> Result<BTreeMap<PathBuf, String>, Error> {
    let Some(conn) = connection(read, Host::Github)?.filter(|conn| conn.on) else { return Ok(BTreeMap::new()) };
    let off = repo_sync_off(read)?;
    let usable = conn.repos.into_iter().filter(|repo| repo.reachable && repo.push != Some(false));
    Ok(usable.filter(|repo| !off.contains(&repo.path)).map(|repo| (repo.path, repo.name)).collect())
}

/// Whether there's something of `review` to make a pull request of, wherever its repo is.
pub fn publishable(review: &PullRequest) -> bool {
    review.host() == PullRequestHost::Local && review.is_open() && review.request.merges().is_some()
}

/// What publishing `review` would do, from what `git` was last read; or why it can't be now.
pub fn offer(review: &PullRequest, git: Option<&PullRequestGit>) -> Result<Offer, String> {
    if review.host() != PullRequestHost::Local {
        return Err(format!("{} is already on GitHub", review.key()));
    }
    if !review.is_open() {
        return Err(format!("{} is {}", review.key(), review.state().label().to_lowercase()));
    }
    let Some((branch, base)) = review.request.merges() else {
        return Err(format!("{} has no branch of its own", review.key()));
    };
    if review.request.unpinned() {
        return Err(match review.request.pin_error() {
            Some(error) => format!("Couldn't pin the diff: {error}"),
            None => "Pinning the diff…".into(),
        });
    }
    if review.awaits_agent_merge() {
        return Err("Its agent is merging it".into());
    }
    let read = git.filter(|git| git.error.is_none());
    let Some((git, range)) = read.and_then(|git| Some((git, git.range.as_ref()?))) else {
        return Err("Its branch isn't read yet".into());
    };
    if git.commits.is_empty() {
        return Err(format!("{branch} has nothing to merge"));
    }
    let changed: BTreeSet<&str> = git.files.iter().map(|file| file.change.path.as_str()).collect();
    let mut threads = Vec::new();
    let mut sent = 0;
    for thread in review.request.threads.iter().filter(|thread| goes(thread)) {
        if !thread.path.as_deref().is_some_and(|path| changed.contains(path)) {
            continue;
        }
        // Where it is in the work as it's pushed.
        let place = git.threads.iter().find(|place| place.id == thread.id);
        let placed = place.map_or_else(|| thread.clone(), |place| place.applied(thread));
        sent += thread.comments.iter().filter(|said| operators(said)).count();
        threads.push(Going {
            n: thread.id,
            comments: thread.comments.len(),
            lines: placed.lines().filter(|_| !placed.outdated),
        });
    }
    let on_it = review.request.timeline.iter().filter(|event| match &event.what {
        PullRequestChange::Comment { deleted, .. } => !deleted,
        PullRequestChange::Submitted { comment, .. } => comment.is_some(),
        _ => false,
    });
    let in_threads = review.request.threads.iter().flat_map(|thread| &thread.comments).filter(|said| !said.deleted);
    Ok(Offer {
        branch: branch.to_owned(),
        base: base.to_owned(),
        head: range.head.clone(),
        merge_base: range.base.clone(),
        threads,
        sent,
        kept: (on_it.count() + in_threads.count()).saturating_sub(sent),
    })
}

/// Whether the operator said it, and it still says something.
fn operators(said: &ThreadComment) -> bool {
    said.by == Actor::Operator && !said.deleted && !said.text.trim().is_empty()
}

/// Whether a thread is one to send: open, on a file, and started by the operator.
fn goes(thread: &CommentThread) -> bool {
    !thread.resolved
        && thread.path.is_some()
        && thread.remote.is_none()
        && thread.comments.first().is_some_and(operators)
}

/// `lines` if the diff in `hunks` shows them together, which is where GitHub takes a comment.
fn shown_together(lines: LineRange, hunks: &[ar_repo::push::Hunk]) -> bool {
    hunks.iter().any(|hunk| {
        let side = |old: bool| if old { hunk.old } else { hunk.new };
        side(lines.start_old_side).has(lines.start_line) && side(lines.old_side).has(lines.line)
    })
}

/// What waits to go out for `review` to be published, or failed to, with its connector.
fn waiting(read: &Reader<'_>, review: PullRequestId) -> Result<Vec<(&'static str, Unsent)>, Error> {
    let key = review.key();
    let mut found = Vec::new();
    for (connector, kind) in [(GIT_PUSH, BRANCH_PUSH), (GITHUB, CREATE)] {
        let rows = read.unsent(connector)?.into_iter();
        let of_it =
            rows.filter(|row| row.effect.kind == kind && row.effect.payload["target"]["review"] == key.as_str());
        found.extend(of_it.map(|row| (connector, row)));
    }
    Ok(found)
}

/// The pull request a [`CREATE`] with `nonce` in it is to make, with its effect, while it waits.
pub(super) fn being_made(read: &Reader<'_>, nonce: &str) -> Result<Option<(Unsent, CreatePush)>, Error> {
    for row in read.unsent(GITHUB)?.into_iter().filter(|row| row.effect.kind == CREATE) {
        if let Ok(push) = serde_json::from_value::<CreatePush>(row.effect.payload.clone())
            && push.nonce == nonce
        {
            return Ok(Some((row, push)));
        }
    }
    Ok(None)
}

/// Why the pull request of `target` can't be made on GitHub any more, if it can't: checked before each step.
pub fn refusal(read: &Reader<'_>, target: &Draft) -> Result<Option<String>, Error> {
    let Some(review) = crate::data::review(read, target.review)? else {
        return Ok(Some("The pull request is gone".into()));
    };
    if review.host() != PullRequestHost::Local {
        return Ok(Some(format!("It's already {}", review.key())));
    }
    if !review.is_open() {
        return Ok(Some(format!("It's {} now", review.state().label().to_lowercase())));
    }
    if review.awaits_agent_merge() {
        return Ok(Some("Its agent is merging it".into()));
    }
    let there = repos(read)?;
    let same = review.repo.as_ref().and_then(|repo| there.get(repo)) == Some(&target.scope);
    Ok((!same).then(|| "Its repo no longer syncs with GitHub".into()))
}

#[derive(Debug)]
pub enum PublishAction {
    /// The operator publishes `review` as they were shown it: at `head`, with these threads and as
    /// many of their comments.
    Start { review: PullRequestId, head: String, threads: Vec<(u64, usize)> },
    /// Its branch is on GitHub, whose diff of it has these hunks.
    Pushed { push: BranchPush, hunks: Hunks },
    /// GitHub has the pull request.
    Created { push: CreatePush, made: Made },
}

impl Action for PublishAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Start { .. } => "publish.start",
            Self::Pushed { .. } => "publish.pushed",
            Self::Created { .. } => "publish.created",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let by = |connector: &str| matches!(tx.actor(), DataActor::Connector { name } if name == connector);
        let allowed = match self {
            Self::Start { .. } => *tx.actor() == DataActor::Operator,
            Self::Pushed { .. } => by(GIT_PUSH),
            Self::Created { .. } => by(GITHUB),
        };
        if !allowed {
            return Err(Refused::NotAllowed("Only the operator publishes a pull request to GitHub".into()));
        }
        match self {
            Self::Start { review, head, threads } => start(tx, *review, head, threads),
            Self::Pushed { push, hunks } => pushed(tx, push, hunks),
            Self::Created { push, made } => become_hosted(tx, push, made),
        }
    }
}

fn start(tx: &mut Tx<'_>, id: PullRequestId, head: &str, threads: &[(u64, usize)]) -> Result<(), Refused> {
    let review = crate::data::review(&tx.read(), id)
        .map_err(invalid)?
        .ok_or_else(|| Refused::NotFound("This pull request is gone".into()))?;
    let git = pull_request_git::of(&tx.read(), id).map_err(invalid)?;
    let mut offer = offer(&review, git.as_ref()).map_err(Refused::Invalid)?;
    let there = repos(&tx.read()).map_err(invalid)?;
    let Some((repo, scope)) = review.repo.as_ref().and_then(|repo| there.get_key_value(repo)) else {
        return Err(Refused::NotAllowed("Turn on GitHub for this repo in Settings → Integrations to publish".into()));
    };
    if offer.head != head {
        return Err(Refused::Invalid(format!("{} has new commits: look at them, then publish", offer.branch)));
    }
    let mut again = None;
    for (connector, row) in waiting(&tx.read(), id).map_err(invalid)? {
        if !row.failed {
            return Err(Refused::NotAllowed(format!("{id} is already being published")));
        }
        // One that GitHub made though its answer never came is found by this.
        again = row.effect.payload["nonce"].as_str().map(str::to_owned).or(again);
        tx.discard_unsent(connector, &row.effect.id)?;
    }
    // Only what the operator was shown goes.
    offer.threads.retain_mut(|going| match threads.iter().find(|(n, _)| *n == going.n) {
        Some((_, comments)) => {
            going.comments = going.comments.min(*comments);
            going.comments > 0
        }
        None => false,
    });
    let push = BranchPush {
        target: Draft { review: id, scope: scope.clone() },
        nonce: again.unwrap_or_else(nonce),
        repo: repo.clone(),
        branch: offer.branch,
        base: offer.base,
        merge_base: offer.merge_base,
        head: offer.head,
        threads: offer.threads,
    };
    tx.effect(GIT_PUSH, BRANCH_PUSH, json!(push));
    Ok(())
}

fn pushed(tx: &mut Tx<'_>, push: &BranchPush, hunks: &Hunks) -> Result<(), Refused> {
    if let Some(why) = refusal(&tx.read(), &push.target).map_err(invalid)? {
        return Err(Refused::Invalid(why));
    }
    let Some(review) = crate::data::review(&tx.read(), push.target.review).map_err(invalid)? else { return Ok(()) };
    let threads = push.threads.iter().filter_map(|going| {
        let file = hunks.get(review.request.thread(going.n)?.path.as_deref()?)?;
        Some(Going { lines: going.lines.filter(|lines| shown_together(*lines, file)), ..going.clone() })
    });
    let create = CreatePush {
        target: push.target.clone(),
        nonce: push.nonce.clone(),
        branch: push.branch.clone(),
        base: push.base.clone(),
        title: review.title.clone(),
        body: review.request.summary.clone(),
        threads: threads.collect(),
    };
    tx.effect(GITHUB, CREATE, json!(create));
    Ok(())
}

/// Makes the local pull request of `push` the one GitHub `made`, and queues what goes there with it.
/// GitHub has it by now, so nothing here refuses: one that's gone or there already stays as it is.
pub(super) fn become_hosted(tx: &mut Tx<'_>, push: &CreatePush, made: &Made) -> Result<(), Refused> {
    let id = push.target.review;
    let Some(mut review) = crate::data::review(&tx.read(), id).map_err(invalid)? else { return Ok(()) };
    if review.host() != PullRequestHost::Local {
        return Ok(());
    }
    let now = tx.now();
    let tasks = crate::data::load(&tx.read()).map_err(invalid)?;
    let author = tasks.requester(id);
    let scope = &push.target.scope;
    let key = format!("{}#{}", scope.rsplit('/').next().unwrap_or(scope), made.number);
    review.remote = Some(Remote {
        host: Host::Github,
        connection: GITHUB.into(),
        id: Some(made.id.clone()),
        key: Some(key.clone()),
        url: Some(made.url.clone()),
        scope: Some(scope.clone()),
        remote_updated: Some(made.updated),
        synced: Some(now),
    });
    // As a pull has it: the account that made it is its author, whom GitHub asks no review of.
    review.created_by = Actor::Operator;
    review.reviewers.retain(|reviewer| matches!(reviewer.party, crate::Party::Bot { .. }));
    review.status = PullRequestStatus::Open;
    (review.created, review.updated) = (made.created, made.updated);
    let request = &mut review.request;
    request.hosted = Some(HostedPullRequest {
        number: made.number,
        draft: false,
        checks: PullRequestChecks::None,
        checks_head: None,
        checks_unreported: false,
        checks_truncated: false,
        head_repo: Some(scope.clone()),
        in_scope: true,
    });
    request.snapshot = Some(PullRequestSnapshot {
        base: made.base.clone(),
        head: made.head.clone(),
        branch: Some(push.branch.clone()),
        base_branch: Some(push.base.clone()),
        files: Vec::new(),
        commits: Vec::new(),
        at: made.updated,
    });
    (request.pin, request.answer, request.merged) = (None, None, None);
    request.waiting_on = WaitingOn::Reviewer;

    // All of it stays here, but for what the operator said in the threads that go.
    keep_private(request);
    let mut sent = Vec::new();
    for going in &push.threads {
        let Some(thread) = request.threads.iter_mut().find(|thread| thread.id == going.n && goes(thread)) else {
            continue;
        };
        for said in thread.comments.iter_mut().take(going.comments).filter(|said| operators(said)) {
            said.private = false;
        }
        thread.set_lines(going.lines);
        thread.outdated = false;
        sent.push(thread.clone());
    }
    tell_apart(&mut review, &sent, made.created);
    tx.put(&review);

    let target = Target { review: id, pr: made.id.clone(), scope: scope.clone(), number: made.number };
    if !sent.is_empty() {
        let threads = sent.iter().map(new_thread).collect();
        tx.effect(
            GITHUB,
            REVIEW,
            json!(ReviewPush {
                target: target.clone(),
                nonce: nonce(),
                // GitHub takes no verdict on one's own.
                event: "COMMENT".into(),
                body: String::new(),
                at: now,
                head: Some(made.head.clone()),
                threads,
                replies: Vec::new(),
            }),
        );
    }
    for thread in &sent {
        for said in thread.comments.iter().skip(1).filter(|said| !said.private) {
            let (body, at) = (said.text.clone(), said.at);
            let reply = ReplyPush { target: target.clone(), nonce: nonce(), thread: thread.id, body, at };
            tx.effect(GITHUB, REPLY, json!(reply));
        }
    }
    // Rewritten here since it was sent.
    for (field, there, here) in
        [("title", &made.title, &review.title), ("summary", &made.body, &review.request.summary)]
    {
        if there.replace("\r\n", "\n").trim_end() != here.replace("\r\n", "\n").trim_end() {
            let edit = EditPush { target: target.clone(), field: field.into(), text: here.clone(), was: there.clone() };
            tx.sync_field_effect(GITHUB, EDIT, json!(edit), super::github_edits::text_field(id, field), json!(here));
        }
    }

    move_ticket(tx, &review, Actor::Operator)?;
    tx.put(&RefreshPullRequest { review: id, at: now });
    // In place of any pin that waited.
    tx.put(&PullRequestGitRequest { review: id, at: now, pin: None });
    if let Some(author) = author {
        let text = format!(
            "The operator published pull request {id} to GitHub: it's {key} now ({}). It's merged there, so don't merge \
             {} yourself. New commits show on it once they're on origin, and Agent Hub doesn't push them.",
            made.url, push.branch
        );
        review_delivery::deliver(tx, id, author, text, Kind::Batched)?;
    }
    Ok(())
}

/// Puts the threads that are `sent` on the timeline by themselves, out of the rounds they were part
/// of: those stay here, while GitHub says of the threads that they're there.
fn tell_apart(review: &mut PullRequest, sent: &[CommentThread], created: i64) {
    let public: BTreeSet<(u64, usize)> = sent
        .iter()
        .flat_map(|thread| {
            let said = thread.comments.iter().enumerate().filter(|(_, said)| !said.private);
            said.map(|(index, _)| (thread.id, index))
        })
        .collect();
    let timeline = &mut review.request.timeline;
    timeline.retain_mut(|event| match &mut event.what {
        PullRequestChange::Requested { .. } => false,
        PullRequestChange::Submitted { verdict, comment, threads, round, .. } => {
            let had = threads.len() + round.as_ref().map_or(0, Vec::len);
            threads.retain(|thread| !public.contains(&(*thread, 0)));
            if let Some(round) = round {
                round.retain(|said| !public.contains(&(said.thread, said.index)));
            }
            let left = threads.len() + round.as_ref().map_or(0, Vec::len);
            // It was only those.
            left == had || left > 0 || comment.is_some() || *verdict != crate::model::Verdict::Commented
        }
        _ => true,
    });
    let alone =
        |event: &PullRequestEvent, id| matches!(event.what, PullRequestChange::Commented { thread } if thread == id);
    for thread in sent {
        if !timeline.iter().any(|event| alone(event, thread.id))
            && let Some(first) = thread.comments.first()
        {
            let what = PullRequestChange::Commented { thread: thread.id };
            timeline.push(PullRequestEvent { at: first.at, by: first.by.clone(), what });
        }
    }
    let opened = PullRequestChange::Requested { version: None };
    timeline.insert(0, PullRequestEvent { at: created, by: Actor::Operator, what: opened });
    timeline.sort_by_key(|event| event.at);
}
