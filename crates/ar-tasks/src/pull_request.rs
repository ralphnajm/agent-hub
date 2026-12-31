//! A pull request, local or on GitHub: an entity of its own with its own ids
//! (`PR-3`), never a task. It was called a review, and the store still says
//! so (kind `review`, id `r3`), as do names and comments here. It's attached
//! to the ticket whose work it holds, or, when there's no ticket, to the
//! thread that asked for it (an agent asking for a look in a plain chat). A
//! ticket has one open pull request at a time, and it drives the ticket
//! ([`crate::tasks`]): asking for it moves the ticket into review, requesting
//! changes back into development, and its work landing on the base branch
//! finishes it.
//!
//! What it shows and what was said on it is its [`ReviewRequest`]; reviews
//! from when they were tasks keep their task ids as aliases, which still
//! name them ([`PullRequestRef`]).
//!
//! Whom it waits on is its [`Reviewer`]s. The first comes from where the
//! work came from, never from its author: the assignee of the ticket, so a
//! bot's worker's review waits on the bot; for a thread without a ticket,
//! whoever started the thread. Anyone but its author can add another, as on
//! a pull request; that only says whom it waits on and who hears of it:
//! anyone may still comment on it and answer it.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::model::{
    Actor, HOSTED, Party, PullRequestChange, PullRequestState, ReviewRequest, TaskId, ThreadRef, Verdict, WaitingOn,
    number, strip_key,
};
use crate::remote::{Host, Remote};

/// A review's id: `PR-3` (pull request) as people and agents see and write
/// it. The store keys it as [`Self::key`], `r3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PullRequestId(pub u64);

impl PullRequestId {
    /// What comes before the number where it's shown: `PR-3`.
    pub const PREFIX: &str = "PR-";
    /// Every prefix read before the number: what pull requests were called too.
    pub const PREFIXES: [&str; 2] = ["PR-", "CR-"];

    /// What follows the prefix `text` starts with, in any case, if it starts with one.
    pub fn strip_prefix(text: &str) -> Option<&str> {
        Self::PREFIXES.iter().find_map(|prefix| strip_key(text, prefix))
    }

    /// The id of the `n`th hosted review (a pull request), stored `q3`.
    pub fn hosted(n: u64) -> Self {
        Self(HOSTED | n)
    }

    /// Whether it's in the hosted namespace.
    pub fn is_hosted(self) -> bool {
        self.0 & HOSTED != 0
    }

    /// Its number within its namespace.
    pub fn number(self) -> u64 {
        self.0 & !HOSTED
    }

    /// A search for a pull request by the key it had (`cr-3`), as one by its key now; `None`
    /// when `query` isn't one. For where the search as typed finds nothing.
    pub fn current_query(query: &str) -> Option<String> {
        let number = strip_key(query.trim(), "CR-").filter(|number| number.bytes().all(|b| b.is_ascii_digit()))?;
        Some(format!("{}{number}", Self::PREFIX))
    }

    /// How the store keys it, in rows, what other rows say of it and the
    /// ref that keeps what it shows: `r3`, or `q3` when hosted.
    pub fn key(self) -> String {
        format!("{}{}", if self.is_hosted() { 'q' } else { 'r' }, self.number())
    }
}

/// `PR-3`; a hosted id shows as its stored key. Callers holding the review
/// show [`PullRequest::key`] instead.
impl fmt::Display for PullRequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_hosted() { f.write_str(&self.key()) } else { write!(f, "{}{}", Self::PREFIX, self.0) }
    }
}

/// Reads `PR-3` and `CR-3` in any case, and `r3`, as reviews were named before keys.
impl FromStr for PullRequestId {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        if let Some(n) = text.strip_prefix(['q', 'Q']).and_then(number) {
            return Ok(Self::hosted(n));
        }
        Self::strip_prefix(text)
            .or_else(|| text.strip_prefix(['r', 'R']))
            .and_then(number)
            .map(Self)
            .ok_or_else(|| format!("{text} isn't a pull request id, such as PR-3"))
    }
}

impl Serialize for PullRequestId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.key())
    }
}

impl<'de> Deserialize<'de> for PullRequestId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

/// What names a review: its id (`PR-3`), or the task id it had when reviews
/// were tasks (`t71`), which still names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestRef {
    Id(PullRequestId),
    Task(TaskId),
}

impl fmt::Display for PullRequestRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => id.fmt(f),
            // A name from before reviews had their own, as it was written.
            Self::Task(id) => f.write_str(&id.key()),
        }
    }
}

impl FromStr for PullRequestRef {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let trimmed = text.trim();
        if let Some(digits) = trimmed.strip_prefix(['t', 'T']) {
            return number(digits)
                .map(|n| Self::Task(TaskId(n)))
                .ok_or_else(|| format!("{trimmed} isn't a pull request id, such as PR-3"));
        }
        trimmed.parse().map(Self::Id)
    }
}

impl From<PullRequestId> for PullRequestRef {
    fn from(id: PullRequestId) -> Self {
        Self::Id(id)
    }
}

/// What a review is attached to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PullRequestOn {
    /// The ticket whose work it reviews.
    Ticket { ticket: TaskId },
    /// The thread that asked for it, which works on no ticket.
    Thread { thread: ThreadRef },
    /// A hosted review without a ticket.
    Unlinked,
}

impl PullRequestOn {
    pub const fn ticket(&self) -> Option<TaskId> {
        match self {
            Self::Ticket { ticket } => Some(*ticket),
            Self::Thread { .. } | Self::Unlinked => None,
        }
    }
}

/// Whether a pull request is active. Its draft, review and merge details live in the request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestStatus {
    #[default]
    Open,
    Closed,
}

/// The rolled-up status of the checks on a hosted review's head.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestChecks {
    #[default]
    None,
    Passing,
    Failing,
    Running,
}

/// Details the host supplies for a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedPullRequest {
    pub number: u64,
    pub draft: bool,
    pub checks: PullRequestChecks,
    /// The head commit its status checks were read for; none until they were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_head: Option<String>,
    /// Whether the host still waits for required checks that haven't reported (none is listed).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checks_unreported: bool,
    /// Whether the host has more status checks than were read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checks_truncated: bool,
    /// The repository its commits are pushed to (`owner/name`): another than its own for a fork's. None when the host
    /// has none for it, such as a fork since deleted, or wasn't asked yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_repo: Option<String>,
    /// Whether this open review belongs to the connection's chosen scope.
    pub in_scope: bool,
}

/// Where a pull request lives. GitHub is the only external pull request host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestHost {
    Local,
    Github,
}

impl PullRequestHost {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Github => "GitHub",
        }
    }

    pub const fn remote(self) -> Option<Host> {
        match self {
            Self::Local => None,
            Self::Github => Some(Host::Github),
        }
    }
}

/// A pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub id: PullRequestId,
    /// What it reviews, in a few words.
    pub title: String,
    #[serde(default)]
    pub repo: Option<PathBuf>,
    pub on: PullRequestOn,
    /// The thread this pull request belonged to before it was linked to a ticket.
    /// Unlike `requester`, it doesn't change when someone else asks for another review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_from: Option<ThreadRef>,
    /// Whom it waits on: the one its work is for first, then those added.
    #[serde(default)]
    pub reviewers: Vec<Reviewer>,
    /// The thread whose agent asked for it, which hears its answer; none
    /// when it was asked for outside a thread (then the ticket's thread does).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<ThreadRef>,
    /// Whether `requester` is a thread the app started to merge its work,
    /// which works for whom its ticket does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merger: bool,
    pub created_by: Actor,
    #[serde(default)]
    pub status: PullRequestStatus,
    /// What it shows, the conversation on it and how it ended.
    #[serde(default)]
    pub request: ReviewRequest,
    /// When it was asked for and last changed, in Unix seconds.
    pub created: i64,
    pub updated: i64,
    /// Where it lives when it's a pull request on a host; none for a local review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<Remote>,
}

impl PullRequest {
    /// What shows as its key: its key on its host (`agent-review#123`), else `PR-9`.
    pub fn key(&self) -> String {
        match &self.remote {
            // Created here and not yet on its host: no key to show until the host answers.
            Some(remote) => remote.key.clone().unwrap_or_else(|| remote.host.label().to_owned()),
            None => self.id.to_string(),
        }
    }

    /// The ticket it reviews the work of, if it's on one.
    pub fn ticket(&self) -> Option<TaskId> {
        self.on.ticket()
    }

    /// The host governs what can act on its branch, review and merge.
    pub const fn host(&self) -> PullRequestHost {
        if self.remote.is_none() { PullRequestHost::Local } else { PullRequestHost::Github }
    }

    /// Whether it still takes comments and an answer.
    pub fn is_open(&self) -> bool {
        self.status == PullRequestStatus::Open
    }

    /// Whether `name` names it: its id, or the task id it had.
    pub fn is_named(&self, name: PullRequestRef) -> bool {
        match name {
            PullRequestRef::Id(id) => id == self.id,
            PullRequestRef::Task(id) => self.request.aliases.contains(&id),
        }
    }

    /// Where it stands.
    pub fn state(&self) -> PullRequestState {
        let verdict = self.request.answer.as_ref().map(|answer| &answer.verdict);
        if self.request.merged.is_some() {
            return PullRequestState::Merged;
        }
        if !self.is_open() {
            return match verdict {
                // A branchless request can be answered without anything to merge.
                Some(Verdict::Approved) if self.request.merges().is_none() => PullRequestState::Approved,
                Some(Verdict::Chose(choice)) => PullRequestState::Chose(choice.clone()),
                _ => PullRequestState::Closed,
            };
        }
        if self.request.hosted.as_ref().is_some_and(|pr| pr.draft) {
            return PullRequestState::Draft;
        }
        match verdict {
            Some(Verdict::Approved) => PullRequestState::Approved,
            Some(Verdict::Merge) => PullRequestState::Open,
            _ if self.request.waiting_on == WaitingOn::Author => PullRequestState::ChangesRequested,
            _ if self.reviewers.iter().any(|reviewer| reviewer.answer.is_none()) => PullRequestState::WaitingOnReviewer,
            _ => PullRequestState::Open,
        }
    }

    pub fn state_label(&self) -> String {
        self.state().label()
    }

    /// Local work authorized to merge, as opposed to a GitHub approval.
    pub fn awaits_agent_merge(&self) -> bool {
        self.host() == PullRequestHost::Local && self.is_open() && self.request.awaits_merge()
    }

    /// Whether it closed with its ticket, and no longer takes edits or comments.
    pub fn closed_with_ticket(&self) -> bool {
        !self.is_open() && self.request.timeline.iter().any(|event| event.what == PullRequestChange::Cancelled)
    }

    /// Whether it's open and waits on its reviewer.
    pub fn awaits_reviewer(&self) -> bool {
        matches!(self.state(), PullRequestState::WaitingOnReviewer | PullRequestState::Approved)
            && self.is_open()
            && self.reviewers.iter().any(|reviewer| reviewer.answer.is_none())
    }

    /// Whether it waits on the operator: open, the reviewers' turn, and
    /// they're one.
    pub fn awaits_operator(&self) -> bool {
        self.awaits(&Party::operator())
    }

    /// Whether it waits on `party`: open, the reviewers' turn, and they're one.
    pub fn awaits(&self, party: &Party) -> bool {
        if self.state() == PullRequestState::ChangesRequested {
            return self.created_by.party().as_ref() == Some(party);
        }
        self.awaits_reviewer() && self.reviewer(party).is_some_and(|reviewer| reviewer.answer.is_none())
    }

    /// Records a submitted round for an assigned reviewer, not a conversation comment.
    pub fn record_reviewer_answer(&mut self, by: &Actor, verdict: &Verdict) {
        let party = by.party().or_else(|| {
            // In a local thread an agent submits a review to record the operator's feedback.
            (self.host() == PullRequestHost::Local && matches!(by, Actor::Agent { .. })).then(Party::operator)
        });
        if let Some(reviewer) = self.reviewers.iter_mut().find(|r| Some(&r.party) == party.as_ref()) {
            reviewer.record(verdict);
        }
    }

    /// Takes back the verdict `by` gave at `at`, which never reached the host. What was said with it stays.
    pub(crate) fn withdraw_answer(&mut self, by: &Actor, at: i64) -> bool {
        let timeline = &mut self.request.timeline;
        let Some(index) = timeline.iter().position(|event| {
            event.at == at
                && event.by == *by
                && matches!(&event.what, PullRequestChange::Submitted { remote: None, verdict, .. } if *verdict != Verdict::Commented)
        }) else {
            return false;
        };
        let PullRequestChange::Submitted { verdict, comment, round, .. } = &mut timeline[index].what else {
            return false;
        };
        if comment.is_none() && round.as_ref().is_none_or(Vec::is_empty) {
            timeline.remove(index);
        } else {
            *verdict = Verdict::Commented;
        }
        let party = by.party();
        if let Some(reviewer) = self.reviewers.iter_mut().find(|r| Some(&r.party) == party.as_ref()) {
            reviewer.answer = None;
        }
        true
    }

    /// Whether `actor`'s approval stands: their last verdict here, and nobody asked them again since.
    /// On GitHub, one that stayed here from when it was local doesn't count.
    pub fn approved_by(&self, actor: &Actor) -> bool {
        let last = self.request.timeline.iter().rev().find_map(|event| match &event.what {
            PullRequestChange::Submitted { verdict, private: false, .. }
                if event.by == *actor && *verdict != Verdict::Commented =>
            {
                Some(verdict)
            }
            _ => None,
        });
        let asked_again =
            || actor.party().and_then(|party| self.reviewer(&party)).is_some_and(|reviewer| reviewer.answer.is_none());
        last == Some(&Verdict::Approved) && !asked_again()
    }

    /// Whether `party` is one of its reviewers.
    pub fn has_reviewer(&self, party: &Party) -> bool {
        self.reviewers.iter().any(|reviewer| reviewer.party == *party)
    }

    /// Its reviewer `party`, if they're one.
    pub fn reviewer(&self, party: &Party) -> Option<&Reviewer> {
        self.reviewers.iter().find(|reviewer| reviewer.party == *party)
    }

    /// Its reviewers who act in the app, as actors (people from elsewhere don't).
    pub fn reviewer_actors(&self) -> Vec<Actor> {
        self.reviewers.iter().filter_map(|reviewer| reviewer.party.actor()).collect()
    }

    /// Whether `actor` is its author: who asked for it, or the agent of the
    /// thread that asked for it or works on its ticket (`working`).
    pub fn is_author(&self, actor: &Actor, working: Option<&ThreadRef>) -> bool {
        if *actor == self.created_by {
            return true;
        }
        let Actor::Agent { thread } = actor else { return false };
        let on = match &self.on {
            PullRequestOn::Thread { thread } => Some(thread),
            PullRequestOn::Ticket { .. } | PullRequestOn::Unlinked => None,
        };
        [self.requester.as_ref(), on, working].into_iter().flatten().any(|author| author == thread)
    }
}

/// Someone a review waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewer {
    pub party: Party,
    /// What they submitted in the current request. None: they're still asked to review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Verdict>,
    /// Who added them; none for the one the work is for, who it waited on from the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_by: Option<Actor>,
    /// What whoever added them said to them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Reviewer {
    /// A comment-only round answers a request without replacing an approval or objection.
    pub fn record(&mut self, verdict: &Verdict) {
        match verdict {
            Verdict::Merge => self.answer = Some(Verdict::Approved),
            Verdict::Closed => {}
            Verdict::Commented if self.answer.is_some() => {}
            _ => self.answer = Some(verdict.clone()),
        }
    }

    pub fn answer_label(&self) -> String {
        match &self.answer {
            None => "Review requested".into(),
            Some(Verdict::Approved) => "Approved".into(),
            Some(Verdict::ChangesRequested) => "Changes requested".into(),
            Some(Verdict::Commented) => "Commented".into(),
            Some(answer) => answer.label(),
        }
    }

    /// The one the work is for, whom a review waits on from the start.
    pub fn first(party: Party) -> Self {
        Self { party, answer: None, added_by: None, note: None }
    }
}

/// A review, as an agent (or the app on its behalf) asks for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewPullRequest {
    pub title: String,
    pub repo: Option<PathBuf>,
    /// The ticket whose work it reviews; none for the asking thread's own
    /// ticket, or, when it works on none, for the thread itself.
    pub ticket: Option<TaskId>,
    /// The thread that asks for it.
    pub thread: Option<ThreadRef>,
    /// What the git connector pins for it once it's recorded: the committed
    /// work of the branch checked out in a folder. None for a review that
    /// keeps the snapshot it comes with (in `request`), or shows none.
    pub pin: Option<crate::pull_request_git::PinAsk>,
    /// What it shows: summary, items, choices and the snapshot of the work.
    pub request: ReviewRequest,
    /// The comparison recorded for this request, supplied by the app.
    pub version: Option<crate::model::PullRequestVersion>,
    /// Set by the app when a request for an existing review finds its branch
    /// holding the same changes as the work reviewed, only on a newer base (a
    /// plain rebase). The review moves to the new head silently: no event,
    /// nobody is asked again.
    pub rebase_only: bool,
}

/// What happened to a review in an op, for what follows on threads (what's
/// kept is its timeline).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestNews {
    Opened,
    /// Its author asked again after changing the work.
    Updated,
    Answered {
        verdict: Verdict,
        ask_to_merge: bool,
    },
    /// Something was said in thread `thread`; `new` when that started it.
    Said {
        thread: u64,
        new: bool,
    },
    Resolved {
        thread: u64,
        resolved: bool,
    },
    /// Something was said on its conversation: the last comment in its timeline.
    Commented,
    /// `party` was asked to review it too.
    ReviewerAdded {
        party: Party,
        note: Option<String>,
    },
    Merged {
        commit: String,
    },
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_show_as_keys_read_old_forms_too_and_old_task_ids_still_name_a_review() {
        assert_eq!(PullRequestId(3).to_string(), "PR-3");
        assert_eq!(PullRequestId(3).key(), "r3");
        assert_eq!("CR-3".parse::<PullRequestId>(), Ok(PullRequestId(3)));
        for read in ["PR-3", "pr-3", "cr-3", "r3", "R3", " PR-3 "] {
            assert_eq!(read.parse::<PullRequestId>(), Ok(PullRequestId(3)), "{read}");
        }
        assert_eq!("t71".parse::<PullRequestRef>(), Ok(PullRequestRef::Task(TaskId(71))));
        assert_eq!(" cr-12 ".parse::<PullRequestId>(), Ok(PullRequestId(12)));
        assert_eq!("r3".parse::<PullRequestId>(), Ok(PullRequestId(3)));
        assert_eq!(" R12 ".parse::<PullRequestId>(), Ok(PullRequestId(12)));
        for wrong in ["t3", "3", "AH-3", "CR-", "CR-x", "WW-9512"] {
            assert!(wrong.parse::<PullRequestId>().is_err(), "{wrong}");
        }
        assert_eq!(serde_json::to_string(&PullRequestId(3)).unwrap(), "\"r3\"");
        assert_eq!(serde_json::from_str::<PullRequestId>("\"r3\"").unwrap(), PullRequestId(3));
        assert_eq!("CR-3".parse::<PullRequestRef>(), Ok(PullRequestRef::Id(PullRequestId(3))));
        assert_eq!("r3".parse::<PullRequestRef>(), Ok(PullRequestRef::Id(PullRequestId(3))));
        assert_eq!("t71".parse::<PullRequestRef>(), Ok(PullRequestRef::Task(TaskId(71))));
        assert_eq!(PullRequestRef::Id(PullRequestId(3)).to_string(), "PR-3");
        assert_eq!(PullRequestRef::Task(TaskId(71)).to_string(), "t71");
        for wrong in ["x1", "t", "tx", "AH-71"] {
            assert!(wrong.parse::<PullRequestRef>().is_err(), "{wrong}");
        }
    }
}
