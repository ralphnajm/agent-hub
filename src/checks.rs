//! The `checks` connector on the sync engine: runs a repo's checks
//! (`ar_repo::checks`) on the head a review pinned, and keeps what the merge
//! gate reads (`ar_tasks::pull_request_checks`).
//!
//! For each review the git connector follows, on its own branch and not on a
//! host, it reads `.agent-hub/checks.json` from the base branch's newest tip
//! (so the branch under review can't weaken its own gate), fetches the base
//! when the file asks for it and it's been a minute, counts the commits of
//! the base the head lacks, and plans a run per check: queued, or skipped
//! when its path filters match none of the files the review changes. The
//! queued ones then run one at a time per repository, each as a process
//! (`ar_pty::run`, its output in a log like any process's) in a plain copy
//! of the head's files, which is removed with its last run.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ar_agents::background;
use ar_data::sync::{Connector, ConnectorStatus, Context, Outcome, Schedule, SyncError, Trigger};
use ar_data::{Action, Actor, Effect, Entity as _, Hub};
use ar_repo::checks::{self, Check};
use ar_repo::git::Repo;
use ar_store::processes;
use ar_tasks::PullRequest;
use ar_tasks::PullRequestHost;
use ar_tasks::pull_request_checks::{CONNECTOR, CheckRun, CheckSource, CheckState, ChecksAction, RepoChecks};
use ar_tasks::pull_request_git::{self, PullRequestGit};

use crate::clock::now;

/// How often the base is fetched again for a review being followed (seconds).
const FETCH_EVERY: i64 = 60;
/// How often the connector looks again with nothing to tell it to.
const EVERY: Duration = Duration::from_secs(30);
/// How long a check's process has to end once it's stopped.
const GRACE: Duration = Duration::from_secs(5);

/// The checks connector.
pub struct ChecksConnector {
    hub: Arc<Hub>,
    /// Where the copies of heads checks run in are made.
    work: PathBuf,
    /// The runs this run of the app started, by log id: a run recorded as running that isn't here
    /// was left by an earlier run of the app.
    started: Arc<Mutex<BTreeSet<String>>>,
}

impl ChecksConnector {
    pub fn new(hub: Arc<Hub>, work: PathBuf) -> Self {
        // Copies an earlier run of the app left aren't wanted: what ran in them is run again.
        let _ = std::fs::remove_dir_all(&work);
        Self { hub, work, started: Arc::new(Mutex::new(BTreeSet::new())) }
    }

    fn started(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        self.started.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The id of the process (and log) of check number `n` of review `review`'s head.
pub fn log_id(review: &str, head: &str, n: usize) -> String {
    format!("check-{review}-{}-{n}", head.get(..8).unwrap_or(head))
}

/// The reviews to check: on a branch of their own, local, pinned.
fn wanted(tasks: &ar_tasks::Tasks) -> Vec<&PullRequest> {
    pull_request_git::followed(tasks)
        .into_iter()
        .filter(|review| {
            review.host() == PullRequestHost::Local
                && review.request.merges().is_some()
                && review.request.snapshot.is_some()
                && !review.request.unpinned()
                && review.repo.is_some()
        })
        .collect()
}

/// Fetches `branch` of its remote, as the time it was and what went wrong; the base is as fresh as it gets
/// with no remote to fetch it from.
fn fetch_now(repo: &Repo, branch: &str, started: i64) -> (Option<i64>, Option<String>) {
    let Some(remote) = repo.remote_of(branch) else { return (Some(started), None) };
    match repo.fetch_branch(&remote, branch) {
        Ok(()) => (Some(started), None),
        Err(err) => {
            tracing::info!("Couldn't fetch {branch}: {err:#}");
            (Some(started), Some(format!("{err:#}")))
        }
    }
}

impl ChecksConnector {
    /// What to record of `review`'s checks, and the runs to add.
    fn read(review: &PullRequest, kept: Option<&RepoChecks>, started: i64) -> Option<(RepoChecks, Vec<CheckRun>)> {
        let snapshot = review.request.snapshot.as_ref()?;
        let base_branch = snapshot.base_branch.clone()?;
        let repo = Repo::discover(review.repo.as_deref()?).ok()?;
        let (mut tip, _) = repo.review_target(&base_branch).ok()?;
        let mut file = checks::at_rev(&repo, &tip);
        let (mut fetched_at, mut fetch_error) =
            kept.map_or((None, None), |kept| (kept.fetched_at, kept.fetch_error.clone()));
        let wants_fetch = file.as_ref().ok().and_then(Option::as_ref).is_some_and(|file| file.gate.fetch_base);
        if wants_fetch && fetched_at.is_none_or(|at| started - at >= FETCH_EVERY) {
            (fetched_at, fetch_error) = fetch_now(&repo, &base_branch, started);
            if let Ok((fresh, _)) = repo.review_target(&base_branch) {
                if fresh != tip {
                    file = checks::at_rev(&repo, &fresh);
                }
                tip = fresh;
            }
        }
        let (file, errors) = match file {
            Ok(file) => (file, Vec::new()),
            Err(errors) => (None, errors),
        };
        let behind = repo.behind_target(&snapshot.head, &tip).unwrap_or_default();
        let checks = RepoChecks {
            review: review.id,
            head: snapshot.head.clone(),
            base: base_branch,
            file,
            errors,
            fetched_at,
            fetch_error,
            behind,
            at: started,
        };
        let changed: Vec<String> = snapshot.files.iter().map(|file| file.path.clone()).collect();
        let runs = checks
            .file
            .iter()
            .flat_map(|file| file.checks.iter())
            .enumerate()
            .map(|(n, check)| plan(review, &checks.head, check, n, &changed))
            .collect();
        Some((checks, runs))
    }

    /// Starts `run` of `check` (number `n` in the file) for `review`: its files exported, its process started.
    fn start(&self, review: &PullRequest, check: &Check, n: usize, run: &CheckRun, ctx: &Context<'_>) {
        let log = log_id(&review.id.key(), &run.head, n);
        let dir = self.work.join(format!("{}-{}", review.id.key(), run.head.get(..8).unwrap_or(&run.head)));
        let fail = |reason: String| {
            let failed =
                CheckRun { state: CheckState::Failed, ended: Some(now()), reason: Some(reason), ..run.clone() };
            if let Err(err) = ctx.apply(&ChecksAction::Progress(Box::new(failed))) {
                tracing::error!("Couldn't record a check that couldn't start: {err}");
            }
        };
        if !dir.exists() {
            let exported = review
                .repo
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("The pull request has no repository"))
                .and_then(Repo::discover)
                .and_then(|repo| repo.export_tree(&run.head, &dir));
            if let Err(err) = exported {
                let _ = std::fs::remove_dir_all(&dir);
                return fail(format!("Couldn't copy the head's files: {err:#}"));
            }
        }
        let folder = check.dir.as_deref().map_or_else(|| dir.clone(), |sub| dir.join(sub));
        if !folder.is_dir() {
            return fail(format!("The folder {} isn't in the head's files", check.dir.as_deref().unwrap_or(".")));
        }
        let log_file = processes::log_file(&log);
        let _ = std::fs::remove_file(&log_file);
        let mut env: Vec<(String, String)> =
            vec![("CI".into(), "true".into()), ("AGENT_HUB_CHECK".into(), check.name.clone())];
        env.extend(check.env.iter().map(|(key, value)| (key.clone(), value.clone())));
        let spec = ar_pty::Spec {
            id: log.clone(),
            run: run.attempt + 1,
            command: check.command.clone(),
            folder,
            env,
            log: log_file,
            heading: None,
            shell: background::shell(Vec::new()),
        };
        // Recorded as running first: a command that ends at once must not be recorded over.
        let running = CheckRun {
            state: CheckState::Running,
            started: Some(now()),
            ended: None,
            exit_code: None,
            reason: None,
            log: Some(log.clone()),
            ..run.clone()
        };
        if let Err(err) = ctx.apply(&ChecksAction::Progress(Box::new(running.clone()))) {
            tracing::error!("Couldn't record a check as running: {err}");
            return;
        }
        self.started().insert(log.clone());
        let timed_out = Arc::new(AtomicBool::new(false));
        let (hub, sink_run, sink_flag, sink_started) =
            (self.hub.clone(), running.clone(), timed_out.clone(), self.started.clone());
        let begun = ar_pty::run::start(spec, move |event| {
            let ar_pty::Event::Exited { code, signal } = event else { return };
            let state = if sink_flag.load(Ordering::SeqCst) {
                CheckState::TimedOut
            } else if signal.is_some() {
                CheckState::Cancelled
            } else if code == Some(0) {
                CheckState::Passed
            } else {
                CheckState::Failed
            };
            let reason = match (&state, &signal) {
                (CheckState::TimedOut, _) => Some("It ran past its time".to_owned()),
                (_, Some(signal)) => Some(format!("Stopped by {signal}")),
                _ => None,
            };
            let finished = CheckRun { state, ended: Some(now()), exit_code: code, reason, ..sink_run.clone() };
            if let Some(id) = &sink_run.log {
                sink_started.lock().unwrap_or_else(PoisonError::into_inner).remove(id);
            }
            if let Err(err) =
                hub.apply(&Actor::Connector { name: CONNECTOR.into() }, &ChecksAction::Progress(Box::new(finished)))
            {
                tracing::error!("Couldn't record how a check went: {err}");
            }
        });
        match begun {
            Ok(pid) => {
                tracing::info!(review = %review.id, check = check.name, pid, "Started a check");
                time_out(log, run.attempt + 1, Duration::from_secs(u64::from(check.timeout_minutes()) * 60), timed_out);
            }
            Err(err) => {
                self.started().remove(&log);
                fail(format!("Couldn't start it: {err:#}"));
            }
        }
    }
}

/// Plans check `check` (number `n`) for `head` of `review`: queued, or skipped for its paths.
fn plan(review: &PullRequest, head: &str, check: &Check, _n: usize, changed: &[String]) -> CheckRun {
    let applies = check.applies(changed);
    CheckRun {
        review: review.id,
        head: head.to_owned(),
        name: check.name.clone(),
        source: CheckSource::Local,
        state: if applies { CheckState::Queued } else { CheckState::Skipped },
        required: check.required,
        attempt: 0,
        command: check.command.clone(),
        started: None,
        ended: None,
        exit_code: None,
        reason: (!applies).then(|| "No changed file matches its paths".to_owned()),
        log: None,
        url: None,
    }
}

/// Stops the run `run` of process `id` once `limit` has passed while it still runs, saying why first.
fn time_out(id: String, run: u32, limit: Duration, flag: Arc<AtomicBool>) {
    let watching = std::thread::Builder::new().name(format!("check-{id}-timeout")).spawn(move || {
        let deadline = std::time::Instant::now() + limit;
        while ar_pty::run::running(&id).is_some() {
            if std::time::Instant::now() >= deadline {
                tracing::warn!(check = id, run, "A check ran past its timeout");
                flag.store(true, Ordering::SeqCst);
                ar_pty::run::stop(&id, GRACE);
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    if let Err(err) = watching {
        tracing::error!("Couldn't watch a check's time: {err}");
    }
}

impl Connector for ChecksConnector {
    fn name(&self) -> &str {
        CONNECTOR
    }

    fn schedule(&self) -> Schedule {
        Schedule {
            interval: Some(EVERY),
            triggers: vec![
                Trigger::Change(PullRequestGit::KIND),
                Trigger::Change(CheckRun::KIND),
                Trigger::Change(<pull_request_git::PullRequestGitRequest as ar_data::Entity>::KIND),
            ],
            ..Schedule::default()
        }
    }

    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        let started = now();
        let (tasks, book) =
            ctx.read(|read| Ok((ar_tasks::data::load(read)?, ar_tasks::pull_request_checks::book(read)?)))?;
        let mut actions: Vec<Box<dyn Action>> = Vec::new();
        let reviews = wanted(&tasks);
        for review in &reviews {
            if ctx.is_stopping() {
                return Ok(actions);
            }
            let kept = book.of(review.id);
            let Some((fresh, runs)) = Self::read(review, kept, started) else { continue };
            let changed =
                kept.is_none_or(|kept| RepoChecks { at: 0, ..kept.clone() } != RepoChecks { at: 0, ..fresh.clone() });
            let new_runs = runs.iter().any(|run| !book.runs.iter().any(|old| old.id() == run.id()));
            if changed || new_runs {
                actions.push(Box::new(ChecksAction::Planned { checks: Box::new(fresh), runs }));
            }
        }
        // Reviews that are gone take their checks with them.
        for old in &book.checks {
            if tasks.review(old.review).is_none() {
                actions.push(Box::new(ChecksAction::Forget { review: old.review }));
            }
        }
        // Stop what runs on a head that isn't the review's any more, and take back what an earlier run of the app left.
        let mut busy: HashMap<PathBuf, ()> = HashMap::new();
        for run in book.runs.iter().filter(|run| run.source == CheckSource::Local) {
            let review = tasks.review(run.review);
            let current = review
                .and_then(|review| review.request.snapshot.as_ref())
                .is_some_and(|snapshot| snapshot.head == run.head);
            if run.state == CheckState::Running
                && let Some(log) = &run.log
            {
                if !current && ar_pty::run::running(log).is_some() {
                    ar_pty::run::stop(log, GRACE);
                } else if !self.started().contains(log) && ar_pty::run::running(log).is_none() {
                    let again =
                        CheckRun { state: CheckState::Queued, attempt: run.attempt + 1, started: None, ..run.clone() };
                    actions.push(Box::new(ChecksAction::Progress(Box::new(again))));
                } else if let Some(root) = review.and_then(|review| review.repo.clone()) {
                    busy.insert(root, ());
                }
            }
        }
        // One at a time per repository: the next queued run of each that isn't busy.
        for review in &reviews {
            let Some(root) = review.repo.clone() else { continue };
            let Some(checks) = book
                .of(review.id)
                .filter(|checks| Some(&checks.head) == review.request.snapshot.as_ref().map(|s| &s.head))
            else {
                continue;
            };
            let Some(file) = &checks.file else { continue };
            if busy.contains_key(&root) || ctx.is_stopping() {
                continue;
            }
            let next = book
                .runs_of(review.id, &checks.head)
                .into_iter()
                .find(|run| run.source == CheckSource::Local && run.state == CheckState::Queued);
            let Some(run) = next else { continue };
            let Some((n, check)) = file.checks.iter().enumerate().find(|(_, check)| check.name == run.name) else {
                continue;
            };
            self.start(review, check, n, run, ctx);
            busy.insert(root, ());
        }
        self.clean(&book, &tasks);
        Ok(actions)
    }

    /// It has nothing queued for it: what it does follows what it reads.
    fn push(&self, effect: &Effect, _ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Rejected { message: format!("The checks connector doesn't do {}", effect.kind) })
    }
}

impl ChecksConnector {
    /// Removes the copies of heads no run of waits for or runs in.
    fn clean(&self, book: &ar_tasks::pull_request_checks::Book, tasks: &ar_tasks::Tasks) {
        let Ok(entries) = std::fs::read_dir(&self.work) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let used = book.runs.iter().any(|run| {
                run.state.is_live()
                    && run.source == CheckSource::Local
                    && tasks.review(run.review).is_some()
                    && name == format!("{}-{}", run.review.key(), run.head.get(..8).unwrap_or(&run.head))
            });
            if !used && is_dir(&entry.path()) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn is_dir(path: &Path) -> bool {
    path.is_dir()
}
