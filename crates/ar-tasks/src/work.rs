//! Where a piece of work stands and the one thing to do next, for the work panel: the bar's state, its button and
//! what's in its "…" menu. It's worked out each time from what's stored ([`Seen::of`], then [`work`]) and stored
//! nowhere, so every place that shows a piece of work says the same.
//!
//! Two questions decide the button. Whom does it wait on? If it isn't the operator, there's none. Whose code is it?
//! That picks the word: [`Act::Merge`] for the operator's agents' and their own, [`Act::Approve`] for someone else's.

use std::collections::BTreeMap;

use ar_data::{Entity as _, Error, Reader};
use ar_repo::files::{Changes, WorkspaceInfo};
use ar_store::thread_data::{StoredQueue, StoredThread};
use ar_store::threads::ThreadState;

use crate::hosted::github_edits::{MERGE, Outgoing};
use crate::model::{Actor, Party, PullRequestChange, Task, ThreadRef, WaitingOn};
use crate::pull_request::{PullRequest, PullRequestChecks, PullRequestHost, PullRequestId, PullRequestOn};
use crate::pull_request_checks::{Book, CheckRun, CheckSource, Gate, gate, hosted_gate};
use crate::pull_request_git::{Claimed, MergeClaim, PullRequestGit};

/// The kinds [`agents`] reads.
pub const KINDS: &[&str] = &[PullRequest::KIND, Task::KIND, StoredThread::KIND, StoredQueue::KIND, MergeClaim::KIND];

/// Where the work stands. The first that fits wins, in this order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Merged,
    Closed,
    /// Its merge is on its way, or its author's agent was asked for it.
    Merging,
    /// The merge didn't go through, and why.
    MergeFailed(String),
    /// Comments the operator wrote and hasn't sent.
    Unsent(usize),
    Draft,
    /// Merging it would conflict, in these files.
    Conflict(Vec<String>),
    /// What failed.
    ChecksFailed(Vec<String>),
    ChangesRequested,
    /// What they wait for.
    ChecksRunning(Vec<String>),
    /// How many commits of its target it lacks.
    Behind(usize),
    /// Whom it waits on.
    Waiting(Vec<Party>),
    /// It waits on the operator.
    Ready,
    /// There's only a branch.
    NoPullRequest(String),
}

impl State {
    /// The state in words, for a tooltip and screen readers. `name` names a party and `base` is what it merges into.
    pub fn words(&self, base: Option<&str>, name: impl Fn(&Party) -> String) -> String {
        let base = base.unwrap_or("its target");
        let because = |what: &str, why: &[String]| {
            if why.is_empty() { what.to_owned() } else { format!("{what}: {}", why.join("; ")) }
        };
        match self {
            Self::Merged => "Merged".into(),
            Self::Closed => "Closed".into(),
            Self::Merging => "Merging".into(),
            Self::MergeFailed(why) => format!("Couldn't merge: {why}"),
            Self::Unsent(1) => "1 comment not sent".into(),
            Self::Unsent(count) => format!("{count} comments not sent"),
            Self::Draft => "Draft".into(),
            Self::Conflict(files) if files.is_empty() => format!("Conflicts with {base}"),
            Self::Conflict(files) => format!("Conflicts with {base}: {}", files.join(", ")),
            Self::ChecksFailed(why) => because("Checks failed", why),
            Self::ChangesRequested => "Changes requested".into(),
            Self::ChecksRunning(why) => because("Checks running", why),
            Self::Behind(commits) => format!("{} behind {base}", count_commits(*commits)),
            Self::Waiting(who) if who.is_empty() => "Waiting on its author".into(),
            Self::Waiting(who) => format!("Waiting on {}", who.iter().map(name).collect::<Vec<_>>().join(", ")),
            Self::Ready => "Ready for you".into(),
            Self::NoPullRequest(branch) => format!("No pull request for {branch}"),
        }
    }
}

fn count_commits(commits: usize) -> String {
    if commits == 1 { "1 commit".to_owned() } else { format!("{commits} commits") }
}

/// Something to do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// Approves the operator's own work and has it merged, or merges what's on GitHub.
    Merge,
    /// The same, though the merge gate stops it.
    MergeAnyway,
    /// Approves someone else's, or what has nothing to merge.
    Approve,
    /// Opens the pull request on its files, where it's answered: what a chat and a ticket have in place of the three above.
    Review,
    /// Merges it again.
    Retry,
    /// Sends the comments written, for changes.
    SendBack,
    /// Asks the agent that did the work to put it right.
    Fix,
    /// Asks it to rebase.
    Update,
    CreatePullRequest,
    RunChecks,
    Close,
}

impl Act {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Merge => "Merge",
            Self::MergeAnyway => "Merge anyway",
            Self::Approve => "Approve",
            Self::Review => "Review",
            Self::Retry => "Retry",
            Self::SendBack => "Send back",
            Self::Fix => "Fix",
            Self::Update => "Update",
            Self::CreatePullRequest => "Create PR",
            Self::RunChecks => "Run checks",
            Self::Close => "Close",
        }
    }
}

/// An [`Act`] as it's offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub act: Act,
    /// Why it can't be done now.
    pub off: Option<String>,
}

impl Offer {
    fn on(act: Act) -> Self {
        Self { act, off: None }
    }
}

/// What the panel shows of a piece of work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    pub state: State,
    /// The one thing to do next, if it's the operator's.
    pub next: Option<Offer>,
    /// What else can be done, for the menu.
    pub more: Vec<Offer>,
    /// Why one that waits on the operator can't be answered yet.
    pub held: Option<String>,
}

impl Work {
    /// The same anywhere but on the pull request's own page, such as in a chat or on a ticket. Nothing is approved or
    /// merged there: that takes having seen its files, so the button opens them.
    #[must_use]
    pub fn off_page(mut self) -> Self {
        let answers = |act: Act| matches!(act, Act::Merge | Act::MergeAnyway | Act::Approve);
        if self.next.as_ref().is_some_and(|next| answers(next.act)) {
            self.next = Some(Offer::on(Act::Review));
        }
        self.more.retain(|offer| !answers(offer.act));
        self
    }
}

/// How the checks that a merge waits on went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Checks {
    /// None are set up.
    #[default]
    None,
    Passed,
    /// What they wait for.
    Running(Vec<String>),
    /// What failed.
    Failed(Vec<String>),
}

/// How its merge goes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Merging {
    #[default]
    No,
    /// Asked for, or on its way to GitHub.
    Asked,
    /// It didn't go through, and why.
    Failed(String),
}

/// The agent that did the work, and how the merge it was asked for goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    /// The thread that did the work, which fixes it.
    pub thread: ThreadRef,
    /// Whether it's at work now.
    pub working: bool,
    /// Why the agent asked to merge isn't at it any more.
    pub gave_up: Option<String>,
}

/// What a pull request's state is worked out from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    /// Whether it's on GitHub.
    pub hosted: bool,
    /// Whether it's the operator's: their agents' work, or from their account.
    pub yours: bool,
    /// Whether it's over, by a merge or not.
    pub ended: Option<bool>,
    pub merging: Merging,
    pub unsent: usize,
    pub draft: bool,
    /// The files that conflict, when merging it would.
    pub conflicts: Option<Vec<String>>,
    pub checks: Checks,
    pub changes_requested: bool,
    pub behind: usize,
    /// Whether it's the operator's turn.
    pub your_turn: bool,
    /// Whom else it waits on.
    pub waits_on: Vec<Party>,
    /// Whether the operator approved it.
    pub approved: bool,
    /// Whether there's a branch to merge.
    pub merges: bool,
    /// Whether the agent that did the work can be asked, and if it's at work.
    pub agent: Option<bool>,
    /// Why it can't be answered at all now: its diff is being read, or it's on its way to GitHub.
    pub held: Option<String>,
    /// What stops only its merge, beside conflicts: GitHub's required checks.
    pub stopped: Option<String>,
    /// The branch it merges into.
    pub base: Option<String>,
    /// Whether its checks can run again, and if they run now.
    pub reruns: Option<bool>,
}

/// What [`Seen::of`] reads.
#[derive(Debug, Clone, Copy)]
pub struct Facts<'a> {
    pub review: &'a PullRequest,
    pub git: Option<&'a PullRequestGit>,
    pub checks: &'a Book,
    pub outgoing: &'a Outgoing,
    /// How many comments the operator wrote on it and hasn't sent.
    pub unsent: usize,
    pub agent: Option<&'a Agent>,
}

impl Seen {
    pub fn of(facts: Facts<'_>) -> Self {
        let Facts { review, git, checks: book, outgoing, unsent, agent } = facts;
        let request = &review.request;
        let hosted = review.host() == PullRequestHost::Github;
        let operator = Party::operator();
        let yours = !hosted || review.created_by == Actor::Operator;
        let pending = |party: &Party| review.reviewer(party).is_some_and(|reviewer| reviewer.answer.is_none());
        let mut waits_on: Vec<Party> =
            review.reviewers.iter().map(|r| &r.party).filter(|p| pending(p)).cloned().collect();
        waits_on.retain(|party| *party != operator);
        // GitHub's own decision counts once it's in, whoever else was asked.
        let settled = waits_on.is_empty() || (hosted && request.answer.as_ref().is_some_and(|a| a.verdict.merges()));
        let your_turn = pending(&operator) || (yours && settled);
        if waits_on.is_empty() && !yours {
            waits_on.extend(review.created_by.party());
        }
        let commit = request.snapshot.as_ref().map_or("", |snapshot| snapshot.head.as_str());
        let runs = book.runs_of(review.id, commit);
        let checked = book.of(review.id).filter(|checks| checks.gated());
        let base = git
            .and_then(|git| git.base.as_ref())
            .map(|tip| tip.branch.clone())
            .or_else(|| request.snapshot.as_ref()?.base_branch.clone());
        let publishing = !hosted && outgoing.publishing().is_some_and(|sent| !sent.failed);
        let held = if publishing {
            Some("Publishing to GitHub…".to_owned())
        } else if outgoing.closing().is_some() {
            Some("Closing on GitHub…".to_owned())
        } else if request.unpinned() {
            let failed = request.pin_error().map(|error| format!("Couldn't pin the diff: {error}"));
            Some(failed.unwrap_or_else(|| "Pinning the diff…".to_owned()))
        } else {
            None
        };
        let blocked = hosted_gate(review, &runs);
        let local = runs.iter().filter(|run| run.source == CheckSource::Local);
        let live = local.clone().any(|run| run.state.is_live());
        Self {
            hosted,
            yours,
            ended: (!review.is_open()).then(|| request.merged.is_some()),
            merging: merging(review, outgoing, agent),
            unsent: if review.is_open() { unsent } else { 0 },
            draft: request.hosted.as_ref().is_some_and(|pr| pr.draft),
            conflicts: git.and_then(|git| git.conflicts.clone()),
            checks: if hosted { hosted_checks(review, &runs, &blocked) } else { local_checks(review, book, &runs) },
            changes_requested: request.waiting_on == WaitingOn::Author,
            behind: {
                let read = git.and_then(|git| git.behind_target.as_ref()).map_or(0, |behind| behind.commits);
                read.max(checked.filter(|checks| checks.head == commit).map_or(0, |checks| checks.behind))
            },
            your_turn,
            waits_on,
            approved: review.approved_by(&Actor::Operator),
            // One whose commits were read and has none has nothing to merge.
            merges: request.merges().is_some() && git.is_none_or(|git| git.range.is_none() || !git.commits.is_empty()),
            agent: agent.map(|agent| agent.working),
            held,
            stopped: (!blocked.is_empty()).then(|| format!("Can't merge yet: {}", blocked.join("; "))),
            base,
            reruns: (local.count() > 0 && checked.is_some_and(|checks| checks.head == commit)).then_some(live),
        }
    }
}

fn merging(review: &PullRequest, outgoing: &Outgoing, agent: Option<&Agent>) -> Merging {
    if let Some(sent) = outgoing.rows.iter().find(|row| row.kind == MERGE) {
        if !sent.failed {
            return Merging::Asked;
        }
        return Merging::Failed(sent.error.clone().unwrap_or_else(|| "it couldn't be sent to GitHub".into()));
    }
    if !review.awaits_agent_merge() {
        return Merging::No;
    }
    agent.and_then(|agent| agent.gave_up.clone()).map_or(Merging::Asked, Merging::Failed)
}

/// The repo's checks that approving waits on. What the operator let through counts as passed.
fn local_checks(review: &PullRequest, book: &Book, runs: &[&CheckRun]) -> Checks {
    let checks = book.of(review.id);
    if review.request.unpinned() || !checks.is_some_and(crate::pull_request_checks::RepoChecks::gated) {
        return Checks::None;
    }
    let reasons = gate(review, checks, runs, Gate::Approve, None);
    let failed = checks.is_some_and(|checks| !checks.errors.is_empty())
        || runs.iter().any(|run| run.required && !run.state.is_clear() && !run.state.is_live());
    match (reasons.is_empty(), failed) {
        (true, _) if runs.is_empty() => Checks::None,
        (true, _) => Checks::Passed,
        (false, true) => Checks::Failed(reasons),
        (false, false) => Checks::Running(reasons),
    }
}

/// GitHub's checks: the required ones, or all where none is.
fn hosted_checks(review: &PullRequest, runs: &[&CheckRun], blocked: &[String]) -> Checks {
    let Some(hosted) = review.request.hosted.as_ref() else { return Checks::None };
    let mut required = runs.iter().filter(|run| run.source == CheckSource::Github && run.required).peekable();
    if required.peek().is_some() || !blocked.is_empty() {
        if required.any(|run| !run.state.is_clear() && !run.state.is_live()) {
            return Checks::Failed(blocked.to_vec());
        }
        return if blocked.is_empty() { Checks::Passed } else { Checks::Running(blocked.to_vec()) };
    }
    match hosted.checks {
        PullRequestChecks::None => Checks::None,
        PullRequestChecks::Passing => Checks::Passed,
        PullRequestChecks::Running => Checks::Running(Vec::new()),
        PullRequestChecks::Failing => Checks::Failed(
            runs.iter()
                .filter(|run| !run.state.is_clear() && !run.state.is_live())
                .map(|run| run.name.clone())
                .collect(),
        ),
    }
}

/// Work on `branch` that no pull request asks about.
pub fn branch(branch: &str, agent: Option<bool>) -> Work {
    Work {
        state: State::NoPullRequest(branch.to_owned()),
        next: ask_agent(Act::CreatePullRequest, agent),
        more: Vec::new(),
        held: None,
    }
}

/// What a chat, or a ticket's agent, works on.
#[derive(Debug, Clone, Copy)]
pub struct ChatWork<'a> {
    pub thread: &'a ThreadRef,
    /// The folder it works in, and what changed there.
    pub info: &'a WorkspaceInfo,
    pub changes: &'a Changes,
}

impl ChatWork<'_> {
    /// Whether there's anything: a file changed, or a commit since the base branch.
    pub fn is_there(&self) -> bool {
        !self.changes.files.is_empty() || !self.changes.commits.is_empty()
    }

    /// The branch it's on, when that's one of its own.
    fn branch(&self) -> Option<&str> {
        self.info.branch.as_deref().filter(|branch| self.info.base_branch.as_deref() != Some(*branch))
    }

    /// Whether `review` is of the branch it's on. One of someone else's may have the same name in their own copy of
    /// the repository, so its commit has to be here too.
    fn is_on(&self, review: &PullRequest) -> bool {
        let snapshot = review.request.snapshot.as_ref();
        let Some(snapshot) = snapshot.filter(|_| review.repo.as_deref() == Some(self.thread.repo.as_path())) else {
            return false;
        };
        let known = review.host() == PullRequestHost::Local
            || review.created_by == Actor::Operator
            || self.changes.commits.iter().any(|commit| commit.id == snapshot.head);
        known && self.branch().is_some() && self.branch() == snapshot.branch.as_deref()
    }

    /// Whether `review`, which is over, has all that's here: nothing was changed or committed since.
    fn ended_with(&self, review: &PullRequest) -> bool {
        let ended = review.request.merged.as_ref().map_or(review.updated, |merged| merged.at);
        let head = review.request.snapshot.as_ref().map(|snapshot| &snapshot.head);
        let last = self.changes.commits.first();
        self.changes.files.is_empty() && last.is_none_or(|last| Some(&last.id) == head || last.time <= ended)
    }
}

/// The pull request of a chat's work among `reviews`: the one its thread asked for, or whose work it did (`agent` says
/// whose did), else the one of the branch it's on. An open one goes first, and one that's over counts until something
/// new is there. With work on another branch, that's what the chat is at now.
pub fn pull_request_of<'a>(
    reviews: impl Iterator<Item = &'a PullRequest>,
    chat: ChatWork<'_>,
    agent: impl Fn(PullRequestId) -> Option<&'a ThreadRef>,
) -> Option<PullRequestId> {
    let found = reviews.filter_map(|review| {
        let on = matches!(&review.on, PullRequestOn::Thread { thread } if thread == chat.thread);
        let asked = [&review.linked_from, &review.requester].into_iter().flatten().any(|thread| thread == chat.thread);
        let own = on || asked || agent(review.id) == Some(chat.thread);
        let here = chat.is_on(review);
        // Until it's pinned its branch isn't known.
        let of = review.request.snapshot.as_ref().and_then(|snapshot| snapshot.branch.as_deref());
        let elsewhere = of.is_some() && chat.branch().is_some_and(|branch| Some(branch) != of) && chat.is_there();
        let (open, id) = (review.is_open(), review.id);
        let fits = (own && !elsewhere || here) && (open || chat.ended_with(review));
        fits.then_some((open, own, here, id))
    });
    found.max().map(|(.., id)| id)
}

/// What a ticket's work is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketWork {
    PullRequest(PullRequestId),
    /// What's on the branch in the folder of its agent, which no pull request asks about.
    Branch,
}

/// The work of `ticket`, if it has any: `own`, its latest pull request, until that's over and its agent has something
/// new in the folder it works in (`here`), then that. A folder may be left on a branch some other work was done on, as
/// when agents share a checkout, so one that a pull request among `reviews` has is that pull request's.
pub fn of_ticket<'a>(
    ticket: &Task,
    own: Option<&PullRequest>,
    here: Option<ChatWork<'_>>,
    reviews: impl Iterator<Item = &'a PullRequest>,
) -> Option<TicketWork> {
    let own_work = own.map(|own| TicketWork::PullRequest(own.id));
    // What's uncommitted in a repo's own checkout, on its base branch, may be anyone's.
    let apart = |here: &ChatWork<'_>| here.branch().is_some() || here.info.worktree_of.is_some();
    let Some(here) = here.filter(|here| ticket.is_open() && here.is_there() && apart(here)) else { return own_work };
    if own.is_some_and(|own| own.is_open() || here.ended_with(own)) {
        return own_work;
    }
    let of_branch = reviews.filter(|review| here.is_on(review) && (review.is_open() || here.ended_with(review)));
    match of_branch.max_by_key(|review| (review.is_open(), review.id)) {
        None => Some(TicketWork::Branch),
        Some(review) if review.ticket().is_none_or(|of| of == ticket.id) => Some(TicketWork::PullRequest(review.id)),
        Some(_) => own_work,
    }
}

/// What a chat's agent is told to have a pull request opened for its work.
pub fn create_message(info: &WorkspaceInfo) -> String {
    let base = info.base_branch.as_deref().unwrap_or("the base branch");
    let commit = match info.branch.as_deref().filter(|branch| *branch != base) {
        Some(branch) => format!("Open a pull request for the work on {branch}. Commit what isn't committed yet"),
        None => "Open a pull request for your work here. Commit it on a branch of its own".to_owned(),
    };
    format!(
        "{commit}, then call pull_request_open with {base} as the target, or open it as the repo's instructions say."
    )
}

/// An act the agent that did the work is asked for: none without one, and off while it works.
fn ask_agent(act: Act, agent: Option<bool>) -> Option<Offer> {
    Some(Offer { act, off: agent?.then(|| "The agent is at work".to_owned()) })
}

/// Where the pull request stands and what's to be done about it.
pub fn work(seen: &Seen) -> Work {
    let state = state(seen);
    let next = next(&state, seen);
    let more = more(&state, next.as_ref(), seen);
    let held = next.as_ref().and_then(|next| next.off.clone()).filter(|_| state == State::Ready);
    Work { state, next, more, held }
}

fn state(seen: &Seen) -> State {
    match (seen.ended, &seen.merging) {
        (Some(true), _) => return State::Merged,
        (Some(false), _) => return State::Closed,
        (None, Merging::Asked) => return State::Merging,
        (None, Merging::Failed(why)) => return State::MergeFailed(why.clone()),
        (None, Merging::No) => {}
    }
    if seen.unsent > 0 {
        return State::Unsent(seen.unsent);
    }
    if seen.draft {
        return State::Draft;
    }
    if let Some(files) = &seen.conflicts {
        return State::Conflict(files.clone());
    }
    if let Checks::Failed(why) = &seen.checks {
        return State::ChecksFailed(why.clone());
    }
    if seen.changes_requested {
        return State::ChangesRequested;
    }
    if let Checks::Running(why) = &seen.checks {
        return State::ChecksRunning(why.clone());
    }
    if seen.behind > 0 {
        return State::Behind(seen.behind);
    }
    if !seen.your_turn {
        return State::Waiting(seen.waits_on.clone());
    }
    State::Ready
}

fn next(state: &State, seen: &Seen) -> Option<Offer> {
    let agents = |act| ask_agent(act, seen.agent).filter(|_| seen.yours);
    let answer = |act| Some(Offer { act, off: seen.held.clone() });
    match state {
        // Its own button, busy.
        State::Merging => Some(Offer { act: Act::Merge, off: Some("Merging…".into()) }),
        State::MergeFailed(_) => Some(Offer::on(Act::Retry)),
        State::Unsent(_) => Some(Offer::on(Act::SendBack)),
        State::Conflict(_) | State::ChecksFailed(_) => agents(Act::Fix),
        // On a local one its agent has heard already.
        State::ChangesRequested => agents(Act::Fix).filter(|fix| seen.hosted && fix.off.is_none()),
        State::ChecksRunning(_) if !seen.yours && seen.your_turn => answer(Act::Approve),
        State::Behind(_) => agents(Act::Update),
        State::Ready if seen.yours && seen.merges => {
            let off = seen.held.clone().or_else(|| seen.stopped.clone());
            Some(Offer { act: Act::Merge, off })
        }
        State::Ready => answer(Act::Approve),
        State::Merged
        | State::Closed
        | State::Draft
        | State::ChecksRunning(_)
        | State::Waiting(_)
        | State::NoPullRequest(_) => None,
    }
}

fn more(state: &State, next: Option<&Offer>, seen: &Seen) -> Vec<Offer> {
    if seen.ended.is_some() {
        return Vec::new();
    }
    let shown = |act: Act| next.is_some_and(|next| next.act == act);
    let merging = seen.merging != Merging::No;
    let mut more = Vec::new();
    if seen.unsent > 0 {
        // What's written goes first, or stays unsent: nothing is approved or merged over it.
        if !shown(Act::SendBack) {
            more.push(Offer::on(Act::SendBack));
        }
    } else if !merging {
        if !seen.yours && !seen.approved && !shown(Act::Approve) {
            more.push(Offer { act: Act::Approve, off: seen.held.clone() });
        }
        if seen.merges && !shown(Act::Merge) {
            let base = seen.base.as_deref().unwrap_or("its target");
            let off = (seen.held.clone())
                .or_else(|| seen.draft.then(|| "It's a draft".to_owned()))
                .or_else(|| seen.conflicts.as_ref().map(|_| format!("It conflicts with {base}")))
                .or_else(|| seen.stopped.clone());
            let gated = !seen.hosted && matches!(seen.checks, Checks::Failed(_) | Checks::Running(_));
            let act = if gated && off.is_none() { Act::MergeAnyway } else { Act::Merge };
            more.push(Offer { act, off });
        }
    }
    if let Some(live) = seen.reruns {
        more.push(Offer { act: Act::RunChecks, off: live.then(|| "They're running".to_owned()) });
    }
    // Over a conflict, Fix is the rebase.
    if seen.behind > 0 && seen.yours && !merging && seen.conflicts.is_none() && !shown(Act::Update) {
        more.extend(ask_agent(Act::Update, seen.agent));
    }
    // GitHub takes one of the two at a time.
    if !(seen.hosted && *state == State::Merging) {
        more.push(Offer { act: Act::Close, off: seen.held.clone().filter(|_| seen.hosted) });
    }
    more
}

/// What the agent that did the work of `review` is asked, for the acts it's asked for. `for_bot`: it works on a bot's
/// ticket, whose pull request the bot asks for again.
pub fn message(act: Act, review: &PullRequest, seen: &Seen, for_bot: bool) -> Option<String> {
    let key = review.key();
    let (branch, target) = review.request.branches().unwrap_or(("The branch", "its target"));
    let base = seen.base.as_deref().unwrap_or(target);
    let again = if seen.hosted {
        "Commit it and push the branch."
    } else if for_bot {
        "Commit it, then call task_complete again."
    } else {
        "Commit it, then call pull_request_open again."
    };
    let rebase = if seen.hosted { again } else { "The pull request follows the branch by itself." };
    match (act, state(seen)) {
        (Act::Fix, State::Conflict(files)) => {
            let files = if files.is_empty() { String::new() } else { format!(" in {}", files.join(", ")) };
            Some(format!(
                "Pull request {key}: {branch} conflicts with {base}{files}. Rebase it onto {base} and resolve them. {again}"
            ))
        }
        (Act::Fix, State::ChecksFailed(why)) => {
            let why = if why.is_empty() { String::new() } else { format!(": {}", why.join("; ")) };
            Some(format!(
                "Pull request {key}: its checks failed{why}. Read them with pull_request_get and fix what's wrong. {again}"
            ))
        }
        (Act::Fix, State::ChangesRequested) => Some(format!(
            "Pull request {key}: changes were requested. Read them with pull_request_get and make them. {again}"
        )),
        (Act::Update, _) => Some(format!(
            "Pull request {key}: {branch} is {} behind {base}. Rebase it onto {base}. {rebase}",
            count_commits(seen.behind)
        )),
        (Act::Retry, _) => {
            let (branch, target) = review.request.merges()?;
            let how = crate::sync::merge_instructions(review.id, branch, target, review.repo.as_deref());
            Some(format!("Pull request {key} is approved and isn't merged yet.\n\n{how}"))
        }
        _ => None,
    }
}

/// The agent behind each open pull request, by what's stored of its threads.
pub fn agents(read: &Reader<'_>) -> Result<BTreeMap<PullRequestId, Agent>, Error> {
    let claims = read.all::<MergeClaim>()?;
    let mut agents = BTreeMap::new();
    for review in read.filter::<PullRequest>("json_extract(body, '$.status') = 'open'", &[])? {
        let (executing, requester) = threads_of(read, &review)?;
        let Some(thread) = executing.clone().or_else(|| requester.clone()) else { continue };
        let Some(meta) = read.get::<StoredThread>(&thread.id)? else { continue };
        let by_bot = |of: &ThreadRef| Some(of) == requester.as_ref() && asked_by_bot(&review);
        let at_work = |state| matches!(state, ThreadState::Running | ThreadState::Retrying);
        // A bot is always at something, and takes this in with it.
        let working = !by_bot(&thread) && (at_work(meta.meta.state) || meta.meta.background);
        let merger = requester.or(executing).unwrap_or_else(|| thread.clone());
        let claimed = claims.iter().any(|claim| claim.of == Claimed::Review { review: review.id });
        let gave_up = if claimed || !review.awaits_agent_merge() { None } else { gave_up(read, &review, &merger)? };
        agents.insert(review.id, Agent { thread, working, gave_up });
    }
    Ok(agents)
}

/// The thread that works on `review`'s ticket, and the one that asked for it.
fn threads_of(read: &Reader<'_>, review: &PullRequest) -> Result<(Option<ThreadRef>, Option<ThreadRef>), Error> {
    let ticket = match review.ticket() {
        Some(ticket) => read.get::<Task>(&ticket.key())?,
        None => None,
    };
    let asked = match &review.on {
        PullRequestOn::Thread { thread } => Some(thread.clone()),
        PullRequestOn::Ticket { .. } | PullRequestOn::Unlinked => review.linked_from.clone(),
    };
    Ok((ticket.and_then(|ticket| ticket.threads.executing), review.requester.clone().or(asked)))
}

/// The thread that did the work of `review`.
pub(crate) fn thread_of(read: &Reader<'_>, review: &PullRequest) -> Result<Option<ThreadRef>, Error> {
    let (executing, requester) = threads_of(read, review)?;
    Ok(executing.or(requester))
}

/// Whether a bot asked for `review` last.
fn asked_by_bot(review: &PullRequest) -> bool {
    let asked =
        review.request.timeline.iter().rev().find(|event| {
            matches!(event.what, PullRequestChange::Requested { .. } | PullRequestChange::Updated { .. })
        });
    asked.map_or(&review.created_by, |event| &event.by).party().is_some_and(|party| matches!(party, Party::Bot { .. }))
}

/// Why the agent of `merger`, asked to merge `review`, isn't at it any more: its turn since then is over and nothing
/// waits for it. A bot's turns say nothing of it, as it hands work on: only one that failed does.
fn gave_up(read: &Reader<'_>, review: &PullRequest, merger: &ThreadRef) -> Result<Option<String>, Error> {
    let asked = review.request.timeline.iter().rev().find_map(|event| match &event.what {
        PullRequestChange::Submitted { verdict, .. } if verdict.merges() => Some(event.at),
        _ => None,
    });
    let (Some(asked), Some(thread)) = (asked, read.get::<StoredThread>(&merger.id)?) else { return Ok(None) };
    let meta = thread.meta;
    // Within the second it was asked in, it's taken as after: before it, the agent starts on it at once.
    if meta.moved < asked || meta.background {
        return Ok(None);
    }
    let waiting = read
        .get::<StoredQueue>(&merger.id)?
        .is_some_and(|queue| !queue.held && (!queue.items.is_empty() || queue.notices.is_some()));
    if waiting {
        return Ok(None);
    }
    Ok(match meta.state {
        ThreadState::Failed => Some("the agent failed".into()),
        ThreadState::Interrupted => Some("the agent was stopped".into()),
        ThreadState::Idle | ThreadState::Done if !asked_by_bot(review) => {
            Some("the agent stopped without merging it".into())
        }
        _ => None,
    })
}

#[cfg(test)]
#[path = "work_tests.rs"]
mod tests;
