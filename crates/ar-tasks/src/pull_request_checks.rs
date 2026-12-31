//! A review's checks and the merge gate, in the data layer.
//!
//! - **The repo's checks** (`ar_repo::checks`, `.agent-hub/checks.json` on the
//!   review's base branch): what the `checks` connector (`src/checks.rs`)
//!   read of it for a review's pinned head is a [`RepoChecks`], with
//!   whether the base was fetched just now and how far behind it the head is.
//! - **Runs** ([`CheckRun`], one per check per head commit): queued, running
//!   and finished as the connector carries them out, each tied to the head it
//!   ran on, so a new head needs new runs ([`ChecksAction`]). A run has a
//!   [`CheckSource`]: the local ones are the connector's; a hosted review's
//!   status checks come from its host into the same list.
//! - **The merge gate** ([`reasons`]): approving a review is refused, with
//!   the reasons, unless every required check passed on its head; merging it
//!   also unless the base was fetched now and the head has the base's newest
//!   commits ([`Gate`]). Only the operator lets a review through anyway
//!   (`Op::OverrideGate`), which the review's timeline records.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use ar_data::{Action, Entity, Error, Reader, Refused, Tx};
use ar_repo::checks::{self, ChecksFile};
use ar_store::git_data::CONNECTOR as GIT;

use crate::PullRequestHost;
use crate::model::Verdict;
use crate::pull_request::{PullRequest, PullRequestChecks, PullRequestId};

/// The connector's name.
pub const CONNECTOR: &str = "checks";
/// What the views follow.
pub const KINDS: &[&str] = &[RepoChecks::KIND, CheckRun::KIND];
/// How long ago the base may have been fetched for the gate (seconds).
pub const FRESH_SECS: i64 = 120;

/// Where a check comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSource {
    /// Run by Agent Hub from the repo's checks file.
    Local,
    /// A pull request's status check on GitHub.
    Github,
}

impl CheckSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Github => "GitHub",
        }
    }
}

/// Where a check stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Queued,
    Running,
    Passed,
    Failed,
    /// Its path filters match nothing the review changes.
    Skipped,
    /// It ran past its time and was stopped.
    TimedOut,
    /// Stopped (by the operator, or the app quitting) before it finished.
    Cancelled,
}

impl CheckState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Passed => "Passed",
            Self::Failed => "Failed",
            Self::Skipped => "Skipped",
            Self::TimedOut => "Timed out",
            Self::Cancelled => "Cancelled",
        }
    }

    /// Whether it's waiting or running.
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    /// Whether it doesn't stop a merge: it passed, or doesn't apply.
    pub const fn is_clear(self) -> bool {
        matches!(self, Self::Passed | Self::Skipped)
    }
}

/// One check of a review's head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    pub review: PullRequestId,
    /// The head commit it's about: it counts for that head alone.
    pub head: String,
    pub name: String,
    pub source: CheckSource,
    pub state: CheckState,
    /// Whether a merge waits for it.
    pub required: bool,
    /// Counts how often it was asked to run again; a result of an earlier attempt is dropped.
    #[serde(default)]
    pub attempt: u32,
    /// The command it runs, for the review to show.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Why it was skipped, or couldn't run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Its log's id (`ar_store::processes::log_file`), while it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// Where it's shown on its host, for a hosted one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Entity for CheckRun {
    const KIND: &'static str = "check_run";
    fn id(&self) -> String {
        run_id(self.review, &self.head, &self.name)
    }
}

/// The id of the run of check `name` on `head` of review `review`.
pub fn run_id(review: PullRequestId, head: &str, name: &str) -> String {
    format!("{}:{head}:{name}", review.key())
}

/// What the connector read of a review's repo checks for its pinned head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoChecks {
    pub review: PullRequestId,
    /// The head commit this was read for.
    pub head: String,
    /// The base branch the work merges into, as a person names it.
    pub base: String,
    /// The checks file on the base branch; none when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ChecksFile>,
    /// What's wrong with the file, when it's there and invalid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    /// When the base was last fetched (Unix seconds): when it was read, for a repo with no remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<i64>,
    /// Why the fetch failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_error: Option<String>,
    /// How many commits of the base's newest tip the head lacks.
    #[serde(default)]
    pub behind: usize,
    /// When it was read (Unix seconds).
    pub at: i64,
}

impl Entity for RepoChecks {
    const KIND: &'static str = "repo_checks";
    fn id(&self) -> String {
        self.review.key()
    }
}

impl RepoChecks {
    /// Whether the repo's file asks for anything of the review.
    pub fn gated(&self) -> bool {
        self.file.is_some() || !self.errors.is_empty()
    }
}

/// What the views read of checks: by review.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Book {
    pub checks: Vec<RepoChecks>,
    pub runs: Vec<CheckRun>,
}

impl Book {
    pub fn of(&self, review: PullRequestId) -> Option<&RepoChecks> {
        self.checks.iter().find(|checks| checks.review == review)
    }

    /// The runs of `review`'s head `head`, in the file's order, then hosted ones.
    pub fn runs_of(&self, review: PullRequestId, head: &str) -> Vec<&CheckRun> {
        let mut runs: Vec<&CheckRun> =
            self.runs.iter().filter(|run| run.review == review && run.head == head).collect();
        let order = |run: &CheckRun| {
            self.of(review)
                .and_then(|checks| checks.file.as_ref())
                .and_then(|file| file.checks.iter().position(|check| check.name == run.name))
                .unwrap_or(usize::MAX)
        };
        runs.sort_by_key(|run| (run.source != CheckSource::Local, order(run), run.name.clone()));
        runs
    }
}

/// Reads [`Book`].
pub fn book(read: &Reader<'_>) -> Result<Book, Error> {
    Ok(Book { checks: read.all::<RepoChecks>()?, runs: read.all::<CheckRun>()? })
}

/// What the gate is asked to let through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Approving judges the work at its head: a branch behind its base is caught up before merging.
    Approve,
    /// Merging also waits for the base to be fetched and the head to have its newest commits.
    Merge,
}

impl Gate {
    /// What answering with `verdict` is held to.
    pub const fn of(verdict: &Verdict) -> Self {
        match verdict {
            Verdict::Approved => Self::Approve,
            _ => Self::Merge,
        }
    }
}

/// How many commits of its base `review`'s branch lacks, as the git connector
/// or the checks connector (for this head) last read it: 0 when neither says so.
pub fn behind(read: &Reader<'_>, review: &PullRequest) -> Result<usize, Error> {
    let git = crate::pull_request_git::of(read, review.id)?.and_then(|git| git.behind_target).map_or(0, |b| b.commits);
    let head = review.request.snapshot.as_ref().map(|snapshot| snapshot.head.as_str());
    let checks = read.get::<RepoChecks>(&review.id.key())?;
    let checked = checks.filter(|checks| Some(checks.head.as_str()) == head).map_or(0, |checks| checks.behind);
    Ok(git.max(checked))
}

/// Why `review` can't be approved or merged (`gate`) yet, as the gate says: nothing when it can,
/// when no checks file asks for anything, or when the operator let its head through.
///
/// With `now` none, how long ago the base was fetched isn't judged (a merge
/// already made can't be asked to fetch first).
pub fn reasons(read: &Reader<'_>, review: &PullRequest, to: Gate, now: Option<i64>) -> Result<Vec<String>, Error> {
    let Some(snapshot) = review.request.snapshot.as_ref() else { return Ok(Vec::new()) };
    let Some(checks) = read.get::<RepoChecks>(&review.id.key())? else { return Ok(Vec::new()) };
    let key = review.id.key();
    let runs = read.filter::<CheckRun>(
        "json_extract(body, '$.review') = ?2 AND json_extract(body, '$.head') = ?3",
        &[&key, &snapshot.head],
    )?;
    Ok(gate(review, Some(&checks), &runs, to, now))
}

/// [`reasons`] for what was read already.
pub fn gate<R: std::borrow::Borrow<CheckRun>>(
    review: &PullRequest,
    checks: Option<&RepoChecks>,
    runs: &[R],
    to: Gate,
    now: Option<i64>,
) -> Vec<String> {
    let request = &review.request;
    let Some(snapshot) = request.snapshot.as_ref() else { return Vec::new() };
    // Hosted pull requests merge on their host; a review with no branch of its own has nothing to merge.
    if review.host() != PullRequestHost::Local || request.merges().is_none() {
        return Vec::new();
    }
    if request.gate_override.as_deref() == Some(snapshot.head.as_str()) {
        return Vec::new();
    }
    let Some(checks) = checks.filter(|checks| checks.gated()) else { return Vec::new() };
    let now = now.or(checks.fetched_at).unwrap_or_default();
    evaluate(checks, &snapshot.head, runs, to, now)
}

/// What stops a merge of a pull request on GitHub, from the checks GitHub reports: nothing when
/// it isn't one or isn't open. Optional checks never stop it, as on GitHub; a required one does
/// until it passes. Approving isn't gated (as on GitHub), only the merge.
pub fn hosted_reasons(read: &Reader<'_>, review: &PullRequest) -> Result<Vec<String>, Error> {
    if review.host() != PullRequestHost::Github || !review.is_open() {
        return Ok(Vec::new());
    }
    let Some(snapshot) = review.request.snapshot.as_ref() else { return Ok(Vec::new()) };
    let runs = read.filter::<CheckRun>(
        "json_extract(body, '$.review') = ?2 AND json_extract(body, '$.head') = ?3",
        &[&review.id.key(), &snapshot.head],
    )?;
    Ok(hosted_gate(review, &runs))
}

/// [`hosted_reasons`] for what was read already.
pub fn hosted_gate<R: std::borrow::Borrow<CheckRun>>(review: &PullRequest, runs: &[R]) -> Vec<String> {
    let (Some(snapshot), Some(hosted)) = (review.request.snapshot.as_ref(), review.request.hosted.as_ref()) else {
        return Vec::new();
    };
    if review.host() != PullRequestHost::Github || !review.is_open() {
        return Vec::new();
    }
    if hosted.checks_head.as_deref() != Some(snapshot.head.as_str()) {
        return vec!["GitHub's checks haven't been read for the current head yet: try again in a moment".into()];
    }
    let mut reasons = Vec::new();
    let runs: Vec<&CheckRun> = runs
        .iter()
        .map(std::borrow::Borrow::borrow)
        .filter(|run| run.source == CheckSource::Github && run.head == snapshot.head)
        .collect();
    for run in runs.iter().filter(|run| run.required) {
        match run.state {
            state if state.is_clear() => {}
            CheckState::Queued | CheckState::Running => reasons.push(format!("waiting for GitHub check {}", run.name)),
            CheckState::TimedOut => reasons.push(format!("GitHub check {} timed out", run.name)),
            CheckState::Cancelled => reasons.push(format!("GitHub check {} was cancelled", run.name)),
            _ => reasons.push(format!("GitHub check {} failed", run.name)),
        }
    }
    // A required check that hasn't started isn't listed: GitHub's rollup still waits for it.
    if reasons.is_empty() && hosted.checks_unreported {
        reasons.push("GitHub waits for required checks that haven't reported yet".into());
    }
    if hosted.checks_truncated && hosted.checks != PullRequestChecks::Passing {
        reasons.push(format!("GitHub has more checks than Agent Hub reads ({HOSTED_LIMIT})"));
    }
    reasons
}

/// How many checks of a pull request are read.
pub const HOSTED_LIMIT: usize = 100;

/// The gate's reasons for `head`, given what was read.
pub fn evaluate<R: std::borrow::Borrow<CheckRun>>(
    checks: &RepoChecks,
    head: &str,
    runs: &[R],
    to: Gate,
    now: i64,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if !checks.errors.is_empty() {
        reasons.push(format!("{} on {} is invalid: {}", checks::FILE, checks.base, checks.errors.join("; ")));
        return reasons;
    }
    let Some(file) = &checks.file else { return reasons };
    if checks.head != head {
        reasons.push("its checks haven't been read for the current head yet: try again in a moment".into());
        return reasons;
    }
    if to == Gate::Merge && file.gate.fetch_base {
        match (&checks.fetch_error, checks.fetched_at) {
            (Some(error), _) => reasons.push(format!("{} couldn't be fetched ({error})", checks.base)),
            (None, Some(at)) if now - at <= FRESH_SECS => {}
            _ => reasons.push(format!("{} wasn't fetched in the last {} minutes", checks.base, FRESH_SECS / 60)),
        }
    }
    if to == Gate::Merge && file.gate.require_rebased && checks.behind > 0 {
        let commits = if checks.behind == 1 { "1 commit" } else { &format!("{} commits", checks.behind) };
        reasons.push(format!(
            "the branch is behind {} by {commits}: rebase it, then ask for its review again",
            checks.base
        ));
    }
    for check in file.required() {
        let run = runs
            .iter()
            .map(std::borrow::Borrow::borrow)
            .find(|run| run.source == CheckSource::Local && run.name == check.name);
        match run.map(|run| run.state) {
            Some(state) if state.is_clear() => {}
            Some(CheckState::Queued | CheckState::Running) => reasons.push(format!("waiting for check {}", check.name)),
            Some(state) => reasons.push(format!("check {} {}", check.name, state.label().to_lowercase())),
            None => reasons.push(format!("check {} hasn't run on this head", check.name)),
        }
    }
    reasons
}

/// What `pull_request_get` says of a review's checks: each run of its current head, and what the merge
/// gate stops it on; none when the repo's checks file asks nothing of it and GitHub has none read.
pub fn describe(review: &PullRequest, book: &Book, now: i64) -> Option<String> {
    let head = &review.request.snapshot.as_ref()?.head;
    let checks = book.of(review.id).filter(|checks| checks.gated());
    let runs = book.runs_of(review.id, head);
    let hosted = review.host() == PullRequestHost::Github && runs.iter().any(|run| run.source == CheckSource::Github);
    if checks.is_none() && !hosted {
        return None;
    }
    let mut text = String::from(match (checks.is_some(), hosted) {
        (true, true) => "Checks (the repo's checks file and GitHub):",
        (false, _) => "Checks (GitHub's):",
        _ => "Checks (the repo's checks file):",
    });
    if runs.is_empty() {
        text.push_str(match checks {
            Some(checks) if checks.head != *head => "\n- not read for this head yet",
            _ => "\n- none apply",
        });
    }
    for run in &runs {
        let required = if run.required { "" } else { ", optional" };
        let why = run.reason.as_deref().map_or_else(String::new, |reason| format!(": {reason}"));
        let state = run.state.label().to_lowercase();
        let _ = write!(text, "\n- {} ({}{required}): {state}{why}", run.name, run.source.label());
    }
    let mut reasons = gate(review, checks, &runs, Gate::Merge, Some(now));
    reasons.extend(hosted_gate(review, &runs));
    if reasons.is_empty() {
        text.push_str("\nMerge gate: nothing stops it");
    } else {
        let _ = write!(text, "\nMerge gate: stopped by {}", reasons.join("; "));
    }
    Some(text)
}

/// The refusal of a merge on GitHub for `reasons` (never empty).
pub fn hosted_refusal(id: PullRequestId, reasons: &[String]) -> String {
    format!(
        "GitHub's required checks stop merging pull request {id}: {}. Ask again once they pass.",
        reasons.join("; ")
    )
}

/// The refusal for `reasons` (never empty), for an agent or a tooltip.
pub fn refusal(id: PullRequestId, reasons: &[String]) -> String {
    format!(
        "The merge gate refuses pull request {id}: {}. Fix that and ask again; only the operator can merge anyway.",
        reasons.join("; ")
    )
}

/// The changes to a review's checks.
#[derive(Debug, Clone)]
pub enum ChecksAction {
    /// What the connector read of a review's checks for a head, and the runs
    /// to have: a run that's there already stays as it is; those of other
    /// heads go.
    Planned { checks: Box<RepoChecks>, runs: Vec<CheckRun> },
    /// How a run is going (dropped for an attempt asked again since).
    Progress(Box<CheckRun>),
    /// Asks for a review's checks on its current head to run again: all of
    /// them, or one by name.
    Rerun { review: PullRequestId, name: Option<String> },
    /// A review that isn't followed any more: its checks and runs go.
    Forget { review: PullRequestId },
}

impl Action for ChecksAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Planned { .. } => "review_checks.planned",
            Self::Progress(_) => "review_checks.progress",
            Self::Rerun { .. } => "review_checks.rerun",
            Self::Forget { .. } => "review_checks.forget",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let connector = matches!(tx.actor(), ar_data::Actor::Connector { name } if name == CONNECTOR || name == GIT);
        let operator = matches!(tx.actor(), ar_data::Actor::App | ar_data::Actor::Operator);
        let invalid = |err: Error| Refused::Invalid(err.to_string());
        match self {
            Self::Planned { checks, runs } => {
                if !connector {
                    return Err(only_connector());
                }
                for old in tx.read().filter::<CheckRun>(REVIEW, &[&review_key(checks.review)]).map_err(invalid)? {
                    if old.head != checks.head && old.source == CheckSource::Local {
                        tx.delete::<CheckRun>(&old.id());
                    }
                }
                tx.put(checks.as_ref());
                for run in runs {
                    if tx.read().get::<CheckRun>(&run.id()).map_err(invalid)?.is_none() {
                        tx.put(run);
                    }
                }
            }
            Self::Progress(run) => {
                if !connector {
                    return Err(only_connector());
                }
                let kept = tx.read().get::<CheckRun>(&run.id()).map_err(invalid)?;
                if kept.is_some_and(|kept| kept.attempt <= run.attempt) {
                    tx.put(run.as_ref());
                }
            }
            Self::Rerun { review, name } => {
                if !operator {
                    return Err(Refused::NotAllowed("Only the app or the operator runs checks again".into()));
                }
                for mut run in tx.read().filter::<CheckRun>(REVIEW, &[&review_key(*review)]).map_err(invalid)? {
                    let wanted = name.as_ref().is_none_or(|name| *name == run.name);
                    let current = tx
                        .read()
                        .get::<RepoChecks>(&review.key())
                        .map_err(invalid)?
                        .is_some_and(|checks| checks.head == run.head);
                    if wanted && current && run.source == CheckSource::Local && !run.state.is_live() {
                        run.attempt += 1;
                        run.state = CheckState::Queued;
                        run.started = None;
                        run.ended = None;
                        run.exit_code = None;
                        run.reason = None;
                        tx.put(&run);
                    }
                }
            }
            Self::Forget { review } => {
                if !connector {
                    return Err(only_connector());
                }
                for old in tx.read().filter::<CheckRun>(REVIEW, &[&review_key(*review)]).map_err(invalid)? {
                    if old.source == CheckSource::Local {
                        tx.delete::<CheckRun>(&old.id());
                    }
                }
                tx.delete::<RepoChecks>(&review.key());
            }
        }
        Ok(())
    }
}

const REVIEW: &str = "json_extract(body, '$.review') = ?2";

fn review_key(id: PullRequestId) -> String {
    id.key()
}

fn only_connector() -> Refused {
    Refused::NotAllowed("Only the checks connector says how checks went".into())
}

/// The time the data layer's tests use as now (so a fetch just made is fresh).
#[cfg(test)]
pub(crate) fn tests_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_repo::checks::parse;

    fn id() -> PullRequestId {
        PullRequestId(1)
    }

    fn read(file: &str, behind: usize, fetched: Option<i64>) -> RepoChecks {
        RepoChecks {
            review: id(),
            head: "h1".into(),
            base: "main".into(),
            file: Some(parse(file).unwrap()),
            errors: Vec::new(),
            fetched_at: fetched,
            fetch_error: None,
            behind,
            at: 0,
        }
    }

    fn run(name: &str, state: CheckState) -> CheckRun {
        CheckRun {
            review: id(),
            head: "h1".into(),
            name: name.into(),
            source: CheckSource::Local,
            state,
            required: true,
            attempt: 0,
            command: String::new(),
            started: None,
            ended: None,
            exit_code: None,
            reason: None,
            log: None,
            url: None,
        }
    }

    const FILE: &str = r#"{"version": 1, "checks": [
        {"name": "tests", "command": "t"},
        {"name": "lint", "command": "l", "required": false},
        {"name": "docs", "command": "d", "paths": ["docs/**"]}
    ]}"#;

    #[test]
    fn it_lets_a_green_fetched_rebased_head_through() {
        let checks = read(FILE, 0, Some(100));
        let runs =
            [run("tests", CheckState::Passed), run("lint", CheckState::Failed), run("docs", CheckState::Skipped)];
        assert_eq!(evaluate(&checks, "h1", &runs, Gate::Merge, 130), Vec::<String>::new());
    }

    #[test]
    fn it_says_each_thing_that_stops_a_merge() {
        let checks = read(FILE, 2, Some(100));
        let runs = [run("tests", CheckState::Failed), run("docs", CheckState::Running)];
        let reasons = evaluate(&checks, "h1", &runs, Gate::Merge, 1000);
        assert_eq!(reasons.len(), 4, "{reasons:?}");
        assert!(reasons[0].contains("main wasn't fetched in the last 2 minutes"));
        assert!(reasons[1].contains("behind main by 2 commits"));
        assert!(reasons[2].contains("check tests failed"));
        assert!(reasons[3].contains("waiting for check docs"));
        // A required check with no run at all.
        let reasons = evaluate(&read(FILE, 0, Some(100)), "h1", &Vec::<CheckRun>::new(), Gate::Merge, 100);
        assert!(reasons.iter().any(|reason| reason.contains("check tests hasn't run on this head")));
    }

    #[test]
    fn approving_leaves_the_base_out_and_keeps_the_required_checks() {
        let passed = [run("tests", CheckState::Passed), run("docs", CheckState::Skipped)];
        // Behind, and fetched long ago.
        let checks = read(FILE, 2, Some(100));
        assert_eq!(evaluate(&checks, "h1", &passed, Gate::Approve, 1000), Vec::<String>::new());
        assert_eq!(evaluate(&checks, "h1", &passed, Gate::Merge, 1000).len(), 2);
        // The fetch failed.
        let mut failed_fetch = read(FILE, 0, None);
        failed_fetch.fetch_error = Some("no route to host".into());
        assert_eq!(evaluate(&failed_fetch, "h1", &passed, Gate::Approve, 100), Vec::<String>::new());
        assert_eq!(evaluate(&failed_fetch, "h1", &passed, Gate::Merge, 100).len(), 1);
        // A required check that failed stops both.
        let failed = [run("tests", CheckState::Failed), run("docs", CheckState::Skipped)];
        for to in [Gate::Approve, Gate::Merge] {
            assert_eq!(evaluate(&read(FILE, 0, Some(100)), "h1", &failed, to, 100), ["check tests failed"]);
        }
    }

    #[test]
    fn a_gate_option_turned_off_doesnt_stop_it() {
        let file = r#"{"version": 1, "gate": {"fetch_base": false, "require_rebased": false},
                       "checks": [{"name": "tests", "command": "t"}]}"#;
        let checks = read(file, 5, None);
        assert_eq!(
            evaluate(&checks, "h1", &[run("tests", CheckState::Passed)], Gate::Merge, 100),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_fetch_error_and_a_read_for_another_head_stop_it() {
        let mut checks = read(FILE, 0, Some(100));
        checks.fetch_error = Some("no route to host".into());
        let reasons = evaluate(&checks, "h1", &Vec::<CheckRun>::new(), Gate::Merge, 100);
        assert!(reasons[0].contains("couldn't be fetched (no route to host)"));
        let reasons = evaluate(&checks, "h2", &Vec::<CheckRun>::new(), Gate::Merge, 100);
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("current head"));
    }

    #[test]
    fn an_invalid_file_stops_it_whatever_else() {
        let mut checks = read(FILE, 0, Some(100));
        checks.file = None;
        checks.errors = vec!["checks[0].name: can't be empty".into()];
        let reasons = evaluate(&checks, "h1", &Vec::<CheckRun>::new(), Gate::Merge, 100);
        assert!(reasons[0].contains("is invalid: checks[0].name"));
    }

    #[test]
    fn review_get_lists_the_runs_and_what_stops_the_gate() {
        use crate::model::{PullRequestSnapshot, ReviewRequest};
        let snapshot = PullRequestSnapshot {
            base: "b".into(),
            head: "h1".into(),
            branch: Some("work".into()),
            base_branch: Some("main".into()),
            files: Vec::new(),
            commits: Vec::new(),
            at: 0,
        };
        let request = ReviewRequest { snapshot: Some(snapshot), ..ReviewRequest::default() };
        let mut review: PullRequest = serde_json::from_value(serde_json::json!({
            "id": "r1", "title": "Work", "on": {"type": "ticket", "ticket": "t1"},
            "created_by": {"type": "app"}, "created": 1, "updated": 1,
        }))
        .unwrap();
        review.request = request;
        let book = Book {
            checks: vec![read(FILE, 0, Some(100))],
            runs: vec![run("tests", CheckState::Failed), run("docs", CheckState::Skipped)],
        };
        let text = describe(&review, &book, 100).unwrap();
        assert!(text.contains("- tests (local): failed"), "{text}");
        assert!(text.contains("- docs (local): skipped"), "{text}");
        assert!(text.contains("Merge gate: stopped by check tests failed"), "{text}");
        assert_eq!(describe(&review, &Book::default(), 100), None);
    }

    #[test]
    fn a_result_of_an_earlier_head_or_attempt_is_not_the_runs_state() {
        let mut stale = run("tests", CheckState::Passed);
        stale.head = "h0".into();
        assert_ne!(stale.id(), run("tests", CheckState::Passed).id());
    }

    fn hosted(head: &str, checks: PullRequestChecks, truncated: bool) -> PullRequest {
        use crate::model::{PullRequestSnapshot, ReviewRequest};
        use crate::remote::{Host, Remote};
        let request = ReviewRequest {
            snapshot: Some(PullRequestSnapshot {
                base: "b".into(),
                head: "h1".into(),
                branch: None,
                base_branch: None,
                files: Vec::new(),
                commits: Vec::new(),
                at: 0,
            }),
            hosted: Some(crate::pull_request::HostedPullRequest {
                number: 1,
                draft: false,
                checks,
                checks_head: Some(head.into()),
                checks_unreported: checks == PullRequestChecks::Running,
                checks_truncated: truncated,
                head_repo: None,
                in_scope: true,
            }),
            ..ReviewRequest::default()
        };
        PullRequest {
            id: id(),
            title: "t".into(),
            repo: None,
            on: crate::pull_request::PullRequestOn::Unlinked,
            reviewers: Vec::new(),
            linked_from: None,
            requester: None,
            merger: false,
            created_by: crate::model::Actor::App,
            status: crate::pull_request::PullRequestStatus::Open,
            request,
            created: 0,
            updated: 0,
            remote: Some(Remote {
                host: Host::Github,
                connection: "c".into(),
                id: None,
                key: None,
                url: None,
                scope: None,
                remote_updated: None,
                synced: None,
            }),
        }
    }

    fn github(name: &str, state: CheckState, required: bool) -> CheckRun {
        CheckRun { source: CheckSource::Github, required, ..run(name, state) }
    }

    #[test]
    fn github_gate_waits_on_required_checks_only() {
        let review = hosted("h1", PullRequestChecks::Failing, false);
        let runs = [
            github("CI / tests", CheckState::Failed, true),
            github("lint", CheckState::Failed, false),
            github("slow", CheckState::Running, true),
            github("timeout", CheckState::TimedOut, true),
            github("stopped", CheckState::Cancelled, true),
            github("neutral", CheckState::Skipped, true),
        ];
        assert_eq!(
            hosted_gate(&review, &runs),
            [
                "GitHub check CI / tests failed",
                "waiting for GitHub check slow",
                "GitHub check timeout timed out",
                "GitHub check stopped was cancelled"
            ]
        );
        let optional = hosted_gate(&review, &[github("lint", CheckState::Failed, false)]);
        assert_eq!(optional.len(), 0, "{optional:?}");
        assert!(
            gate(&review, None, &runs, Gate::Approve, Some(0)).is_empty(),
            "approving isn't gated for a pull request"
        );
    }

    #[test]
    fn github_gate_covers_unread_heads_unreported_and_truncated_checks() {
        let unread = hosted("older", PullRequestChecks::Passing, false);
        assert!(hosted_gate(&unread, &[] as &[CheckRun])[0].contains("haven't been read for the current head"));
        let expected = hosted("h1", PullRequestChecks::Running, false);
        assert!(hosted_gate(&expected, &[github("lint", CheckState::Passed, false)])[0].contains("haven't reported"));
        let many = hosted("h1", PullRequestChecks::Failing, true);
        assert!(hosted_gate(&many, &[] as &[CheckRun])[0].contains("more checks than Agent Hub reads"));
        let many_passing = hosted("h1", PullRequestChecks::Passing, true);
        let passing = hosted_gate(&many_passing, &[] as &[CheckRun]);
        assert_eq!(passing.len(), 0, "{passing:?}");
    }

    #[test]
    fn describe_lists_github_checks_and_the_gate() {
        let review = hosted("h1", PullRequestChecks::Failing, false);
        let book = Book { checks: Vec::new(), runs: vec![github("CI / tests", CheckState::Failed, true)] };
        let text = describe(&review, &book, 0).unwrap();
        assert!(text.starts_with("Checks (GitHub's):"), "{text}");
        assert!(text.contains("- CI / tests (GitHub): failed"), "{text}");
        assert!(text.contains("Merge gate: stopped by GitHub check CI / tests failed"), "{text}");
    }
}
