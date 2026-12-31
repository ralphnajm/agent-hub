//! A review's git, as the git connector reads it into the data layer and the
//! views read it back: pinned after the request, read again as its branches
//! move, its merge found on its base branch, merge claims checked.

use std::path::{Path, PathBuf};

use ar_data::{Actor as DataActor, Hub};
use ar_repo::git::started_here;

use super::*;
use crate::data::{self, TaskAction};
use crate::model::{LineRange, PullRequestChange, ReviewRequest, Verdict};
use crate::pull_request::{NewPullRequest, PullRequestOn};
use crate::tasks::{Applied, NewTask};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit(dir: &Path, file: &str, text: &str, message: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", message]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A repository on `main` and a worktree of it at `wt` on branch `work`, with
/// one commit there changing line 3 of `a.txt`.
struct Fixture {
    _dir: tempfile::TempDir,
    cache: tempfile::TempDir,
    main: PathBuf,
    worktree: PathBuf,
    hub: Hub,
    worker: ThreadRef,
    ticket: TaskId,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        commit(&main, "a.txt", "l1\nl2\nl3\nl4\nl5\n", "Start");
        let worktree = dir.path().join("wt");
        git(&main, &["worktree", "add", "-q", worktree.to_str().unwrap(), "-b", "work"]);
        commit(&worktree, "a.txt", "l1\nl2\nlet total = items.iter().sum::<u32>();\nl4\nl5\n", "Change line 3");
        let hub = Hub::in_memory().unwrap();
        let worker = ThreadRef { repo: main.clone(), id: "w".into() };
        let new = NewTask { title: "Fix it".into(), repo: Some(main.clone()), ready: true, ..NewTask::default() };
        let ticket = apply(&hub, &Role::Operator, Op::Create(new)).created.unwrap();
        apply(&hub, &Role::Operator, Op::Attach { id: ticket, thread: worker.clone(), executing: true });
        let claude = crate::AgentSpec { kind: ar_agents::AgentKind::Claude, model: None, effort: None };
        let agent = crate::AgentChange::Set(Some(claude));
        apply(&hub, &Role::Operator, Op::Assign { id: ticket, assignee: None, agent });
        let start = Op::SetStatus { id: ticket, status: crate::Status::InDevelopment, comment: None };
        apply(&hub, &Role::Operator, start);
        Self { _dir: dir, cache: tempfile::tempdir().unwrap(), main, worktree, hub, worker, ticket }
    }

    fn tasks(&self) -> Tasks {
        self.hub.read(data::load).unwrap()
    }

    fn review(&self, id: PullRequestId) -> PullRequest {
        self.tasks().review(id).unwrap().clone()
    }

    fn git_of(&self, id: PullRequestId) -> PullRequestGit {
        self.hub.read(|read| of(read, id)).unwrap().unwrap()
    }

    /// The agent asks for a review of its worktree's work, as `pull_request_open` does.
    fn ask(&self, target: Option<&str>) -> PullRequestId {
        self.ask_rebased(target, false)
    }

    /// The same, the app having found the work rebased with the same changes (`rebase_only`).
    fn ask_rebased(&self, target: Option<&str>, rebase_only: bool) -> PullRequestId {
        let pin = Some(PinAsk {
            folder: self.worktree.clone(),
            target: target.map(str::to_owned),
            branch: None,
            moved: None,
            threads: 0,
            ask: 0,
        });
        let request = ReviewRequest { summary: "Fixed line 3".into(), ..ReviewRequest::default() };
        let new = NewPullRequest { title: "Fix it".into(), request, pin, rebase_only, ..NewPullRequest::default() };
        let role = Role::Agent { thread: self.worker.clone() };
        let op = Op::RequestReview { review: new, texts: Texts::new() };
        apply(&self.hub, &role, op).review.unwrap()
    }

    /// What the git connector does for the requests waiting.
    fn connector_pins(&self) {
        for request in self.hub.read(requests).unwrap() {
            let review = self.review(request.review);
            let action = if let Some(asked) = request.pin.as_ref() {
                match pin(&review, asked, self.cache.path(), 10) {
                    Ok(Pinned { git, snapshot, texts }) => PullRequestGitAction::Pinned {
                        git: Box::new(git),
                        snapshot: Box::new(snapshot),
                        texts,
                        ask: asked.ask,
                    },
                    Err(error) => PullRequestGitAction::PinFailed { review: review.id, error, ask: asked.ask },
                }
            } else {
                let kept = self.hub.read(|read| of(read, review.id)).unwrap();
                let git = read(&review, kept.as_ref(), self.cache.path(), 10);
                PullRequestGitAction::Read { git: Box::new(git), asked_at: request.at }
            };
            self.hub.apply(&connector(), &action).unwrap();
        }
    }

    /// What the git connector does as the review's branches may have moved.
    fn connector_reads(&self, id: PullRequestId) {
        let review = self.review(id);
        let kept = self.hub.read(|read| of(read, id)).unwrap();
        if kept.as_ref().is_some_and(|kept| current(&review, kept, tips(&review).as_ref())) {
            return;
        }
        let git = read(&review, kept.as_ref(), self.cache.path(), 20);
        self.hub.apply(&connector(), &PullRequestGitAction::Read { git: Box::new(git), asked_at: 20 }).unwrap();
    }
}

fn connector() -> DataActor {
    DataActor::Connector { name: CONNECTOR.into() }
}

fn apply(hub: &Hub, role: &Role, op: Op) -> Applied {
    let action = TaskAction::new(role.clone(), op);
    hub.apply(&data::actor(role), &action).unwrap();
    action.take().unwrap().0
}

#[test]
fn a_request_is_recorded_at_once_and_the_connector_pins_it() {
    let fixture = Fixture::new();
    let started = started_here();
    let id = fixture.ask(None);
    // Recording the request ran no git: the connector pins.
    assert_eq!(started_here(), started);
    let asked = fixture.hub.read(requests).unwrap();
    assert_eq!((asked.len(), asked[0].pin.is_some()), (1, true));
    assert_eq!(fixture.review(id).request.snapshot, None);
    assert!(fixture.hub.read(book).unwrap().is_updating(id));
    // Only the connector says what git read.
    let nothing = Box::new(PullRequestGit::new(id, 1));
    assert!(fixture.hub.apply(&DataActor::App, &PullRequestGitAction::Read { git: nothing, asked_at: 1 }).is_err());

    fixture.connector_pins();
    let head = git(&fixture.worktree, &["rev-parse", "HEAD"]);
    let base = git(&fixture.main, &["rev-parse", "main"]);
    let snapshot = fixture.review(id).request.snapshot.unwrap();
    assert_eq!((snapshot.head.as_str(), snapshot.branch.as_deref()), (head.as_str(), Some("work")));
    assert_eq!(snapshot.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
    // The head is kept alive for the review's history.
    assert_eq!(git(&fixture.main, &["rev-parse", &format!("refs/agent-hub/reviews/{}/head", id.key())]), head);
    // What the views read: no request left, the range, its files and commits.
    let book = fixture.hub.read(book).unwrap();
    assert!(!book.is_updating(id));
    let read = book.get(id).unwrap();
    assert_eq!(read.range, Some(Range { base: base.clone(), head: head.clone() }));
    assert_eq!(read.head, Some(Tip { branch: "work".into(), commit: head.clone() }));
    assert_eq!(read.base, Some(Tip { branch: "main".into(), commit: base }));
    let files = read.changes();
    assert_eq!((files[0].path.as_str(), files[0].additions, files[0].deletions), ("a.txt", 1, 1));
    assert_eq!(read.versions()["a.txt"], git(&fixture.worktree, &["rev-parse", "HEAD:a.txt"]));
    assert_eq!(read.commits.iter().map(|commit| commit.subject.as_str()).collect::<Vec<_>>(), ["Change line 3"]);
    assert_eq!((read.landed.as_ref(), read.error.as_ref()), (None, None));
    // Its diff is cached by its commits, out of the database, for the screen.
    let content = git_content::Content::Range { base: snapshot.base.clone(), head: head.clone() };
    assert!(
        git_content::diff(fixture.cache.path(), &content)
            .unwrap()
            .patch
            .contains("+let total = items.iter().sum::<u32>();")
    );
}

#[test]
fn the_review_follows_its_branch_threads_and_all_and_an_update_says_what_changed() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    // The operator comments on line 3.
    let lines = Some(LineRange::new(false, 3, false, 3));
    let comment = Op::ReviewComment {
        id,
        thread: None,
        text: Some("Why capital?".into()),
        resolve: None,
        path: Some("a.txt".into()),
        lines,
        code: Some("let total = items.iter().sum::<u32>();".into()),
    };
    apply(&fixture.hub, &Role::Operator, comment);
    let read_before = fixture.git_of(id);

    // Nothing moved: reading again isn't needed.
    let started = started_here();
    fixture.connector_reads(id);
    assert_eq!(fixture.git_of(id), read_before);
    assert!(started_here() > started, "comparing the tips takes git");

    // A new commit on the branch: the range follows it, and the thread its line.
    commit(&fixture.worktree, "a.txt", "l0\nl1\nl2\nlet total = items.iter().sum::<u32>();\nl4\nl5\n", "Add line 0");
    let head = git(&fixture.worktree, &["rev-parse", "HEAD"]);
    fixture.connector_reads(id);
    let read = fixture.git_of(id);
    assert_eq!(read.range.as_ref().unwrap().head, head);
    assert_eq!(read.commits.len(), 2);
    let place = &read.threads[0];
    assert_eq!((place.id, place.line, place.outdated), (1, Some(4), false));
    // The review itself still shows what was asked for, until asked again.
    assert_ne!(fixture.review(id).request.snapshot.unwrap().head, head);

    // The base branch moves on: the base's tip follows, the merge-base stays.
    let base_before = read.range.clone().unwrap().base;
    let tip = commit(&fixture.main, "b.txt", "b\n", "Elsewhere");
    fixture.connector_reads(id);
    let read = fixture.git_of(id);
    assert_eq!(read.base.as_ref().unwrap().commit, tip);
    assert_eq!(read.range.unwrap().base, base_before);

    // The agent changes line 3 and asks again: the update says what changed, and the thread is outdated.
    commit(&fixture.worktree, "a.txt", "l0\nl1\nl2\nthree\nl4\nl5\n", "Lowercase");
    fixture.ask(None);
    fixture.connector_pins();
    let request = fixture.review(id).request;
    let updated = request.timeline.iter().rev().find_map(|event| match &event.what {
        PullRequestChange::Updated { changed, version } => Some((changed.clone(), version.clone())),
        _ => None,
    });
    let (changed, version) = updated.unwrap();
    assert_eq!(changed, ["a.txt"]);
    // The pin records what the request compared on its event.
    let version = version.unwrap();
    assert_eq!(version.head, git(&fixture.worktree, &["rev-parse", "HEAD"]));
    assert_eq!(version.target_tip, git(&fixture.main, &["rev-parse", "main"]));
    assert_eq!(version.merge_base, git(&fixture.main, &["merge-base", "main", "work"]));
    assert!(request.threads[0].outdated);
    assert_eq!(fixture.git_of(id).threads, []);
}

#[test]
fn a_clean_rebase_keeps_an_approval_and_pins_the_new_head_quietly() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    let answer = crate::model::ReviewAnswer {
        verdict: Verdict::Approved,
        comment: None,
        line_comments: Vec::new(),
        replies: Vec::new(),
    };
    apply(&fixture.hub, &Role::Operator, Op::Answer { id, answer });
    let old = fixture.review(id).request.snapshot.unwrap();

    // main moves on and the work is rebased onto it, unchanged.
    commit(&fixture.main, "b.txt", "b\n", "Elsewhere");
    git(&fixture.worktree, &["rebase", "-q", "main"]);
    let now = pinned::rebased_only(&fixture.worktree, "work", "main", (&old.base, &old.head))
        .expect("the same changes on a newer base");
    fixture.ask_rebased(None, true);
    fixture.connector_pins();

    let review = fixture.review(id);
    assert_eq!(review.state(), crate::model::PullRequestState::Approved);
    assert_eq!(review.request.snapshot.as_ref().unwrap().head, now.head, "it shows the new head");
    let events: Vec<_> = review.request.timeline.iter().map(|event| &event.what).collect();
    assert!(!events.iter().any(|what| matches!(what, PullRequestChange::Updated { .. })));
    assert_eq!(events.len(), 3, "asked for it, the answer, and only the author's note");
    assert!(matches!(events[2], PullRequestChange::Comment { .. }));
    // The pin fills no other request's event.
    let Some(PullRequestChange::Requested { version: first }) = events.first().copied().cloned() else { panic!() };
    assert_eq!(first.unwrap().head, old.head);
}

/// The agent, whose thread works in the main repository's folder, asks for its review again there.
fn ask_again_from_main(f: &Fixture, id: PullRequestId) -> Option<Moved> {
    let moved = moved(&f.review(id), &f.main, None, "main");
    let pin = PinAsk {
        folder: f.main.clone(),
        target: Some("main".into()),
        branch: None,
        moved: moved.as_ref().map(|moved| moved.branch.clone()),
        threads: 0,
        ask: 0,
    };
    let rebase_only = moved.as_ref().is_some_and(|moved| moved.rebase_only);
    let new = NewPullRequest { title: "Fix it".into(), pin: Some(pin), rebase_only, ..NewPullRequest::default() };
    let op = Op::RequestReview { review: new, texts: Texts::new() };
    apply(&f.hub, &Role::Agent { thread: f.worker.clone() }, op);
    f.connector_pins();
    moved
}

/// An approved review of `work`, whose repository's folder then has `other` checked out, with
/// a commit of its own, and whose `main` moved on.
fn approved_with_another_branch_checked_out() -> (Fixture, PullRequestId) {
    let f = Fixture::new();
    let id = f.ask(Some("main"));
    f.connector_pins();
    let answer = crate::model::ReviewAnswer {
        verdict: Verdict::Approved,
        comment: None,
        line_comments: Vec::new(),
        replies: Vec::new(),
    };
    apply(&f.hub, &Role::Operator, Op::Answer { id, answer });
    commit(&f.main, "b.txt", "b\n", "Elsewhere");
    git(&f.main, &["checkout", "-q", "-b", "other"]);
    commit(&f.main, "c.txt", "c\n", "Something else");
    (f, id)
}

#[test]
fn a_clean_rebase_keeps_an_approval_with_another_branch_checked_out_in_the_folder() {
    let (f, id) = approved_with_another_branch_checked_out();
    git(&f.worktree, &["rebase", "-q", "main"]);
    let head = git(&f.worktree, &["rev-parse", "HEAD"]);
    assert_eq!(ask_again_from_main(&f, id), Some(Moved { branch: "work".into(), rebase_only: true }));

    let review = f.review(id);
    assert_eq!(review.state(), crate::model::PullRequestState::Approved);
    let snapshot = review.request.snapshot.as_ref().unwrap();
    assert_eq!((snapshot.branch.as_deref(), &snapshot.head), (Some("work"), &head));
    // The request named no branch, so the review isn't tied to one from now on.
    assert_eq!(review.request.pin.as_ref().unwrap().branch, None);
    // With nothing new on its branch, the review follows the folder, as before.
    assert_eq!(moved(&review, &f.main, None, "main"), None);
}

#[test]
fn a_rebase_that_changed_something_voids_an_approval_with_another_branch_checked_out() {
    let (f, id) = approved_with_another_branch_checked_out();
    git(&f.worktree, &["rebase", "-q", "main"]);
    let head = commit(&f.worktree, "a.txt", "l1\nl2\nthree\nl4\nl5\n", "Change line 3 again");
    assert_eq!(ask_again_from_main(&f, id), Some(Moved { branch: "work".into(), rebase_only: false }));

    let review = f.review(id);
    assert!(review.is_open() && review.request.answer.is_none(), "{:?}", review.state());
    let snapshot = review.request.snapshot.as_ref().unwrap();
    assert_eq!((snapshot.branch.as_deref(), &snapshot.head), (Some("work"), &head));
}

#[test]
fn work_squash_merged_into_its_base_is_found_and_merges_the_review() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    assert_eq!(found_merges(&fixture.tasks(), &fixture.hub.read(book).unwrap()), []);
    // Someone squash-merges the branch into main; the watcher sees main move.
    git(&fixture.main, &["merge", "--squash", "-q", "work"]);
    git(&fixture.main, &["commit", "-qm", "Merge the work"]);
    let squash = git(&fixture.main, &["rev-parse", "HEAD"]);
    fixture.connector_reads(id);
    let landed = fixture.git_of(id).landed.unwrap();
    assert_eq!(landed, Landed { commit: squash.clone(), subject: "Merge the work".into() });
    // The app follows the data: no poll of its own.
    let found = found_merges(&fixture.tasks(), &fixture.hub.read(book).unwrap());
    assert_eq!(found, [(id, landed.clone())]);
    let merged = Op::ReviewMerged { id, commit: landed.commit, subject: landed.subject };
    apply(&fixture.hub, &Role::App, merged);
    let review = fixture.review(id);
    assert_eq!(review.request.merged.as_ref().map(|merged| merged.commit.as_str()), Some(squash.as_str()));
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::Done);
    assert_eq!(found_merges(&fixture.tasks(), &fixture.hub.read(book).unwrap()), []);
    // Merged, it shows what landed: read again on request, it's not followed.
    assert!(!follows(&review));
    fixture.hub.apply(&DataActor::App, &PullRequestGitAction::Ask { review: id }).unwrap();
    fixture.connector_pins();
    let read = fixture.git_of(id);
    assert_eq!(read.range.unwrap().head, squash);
    assert_eq!((read.head, read.landed), (None, None));
}

#[test]
fn a_pin_that_fails_tells_the_agent_why() {
    let fixture = Fixture::new();
    let id = fixture.ask(Some("nowhere"));
    let request = fixture.hub.read(requests).unwrap().remove(0);
    let review = fixture.review(id);
    let error = pin(&review, request.pin.as_ref().unwrap(), fixture.cache.path(), 10).err().unwrap();
    assert!(error.contains("nowhere"), "{error}");
    let failed = PullRequestGitAction::PinFailed { review: id, error, ask: request.pin.as_ref().unwrap().ask };
    let committed = fixture.hub.apply(&connector(), &failed).unwrap();
    let told: Vec<_> = committed.effects.iter().map(|effect| effect.payload["text"].as_str().unwrap()).collect();
    assert_eq!(told.len(), 1);
    assert!(
        told[0].starts_with(&format!("Agent Hub couldn't pin what pull request {id} shows: No branch named nowhere"))
    );
    assert_eq!(committed.effects[0].payload["thread"]["id"], "w");
    assert!(fixture.git_of(id).error.is_some());
    assert!(!fixture.hub.read(book).unwrap().is_updating(id));
}

fn claim(fixture: &Fixture, id: &str, of: Claimed, commit: &str) -> MergeClaim {
    MergeClaim {
        id: id.to_owned(),
        of,
        commit: commit.to_owned(),
        by: Actor::Agent { thread: fixture.worker.clone() },
        thread: fixture.worker.clone(),
        folder: fixture.worktree.clone(),
        at: 0,
        outcome: None,
    }
}

fn agent() -> DataActor {
    DataActor::Agent { thread: "w".into() }
}

/// What the connector does for claim `id`, with the review it's about.
fn check_claim(fixture: &Fixture, id: &str) -> Option<ClaimOutcome> {
    let claim = fixture.hub.read(claims).unwrap().into_iter().find(|claim| claim.id == id).unwrap();
    let review = match claim.of {
        Claimed::Review { review } => Some(fixture.review(review)),
        Claimed::Work { .. } => None,
    };
    let outcome = check(&claim, review.as_ref())?;
    let checked = PullRequestGitAction::Checked { claim: id.to_owned(), outcome: outcome.clone() };
    assert!(fixture.hub.apply(&DataActor::App, &checked).is_err());
    fixture.hub.apply(&connector(), &checked).unwrap();
    Some(outcome)
}

/// What the app does with claim `id` once it's checked.
fn settle(fixture: &Fixture, id: &str) -> Settlement {
    let settle = SettleClaim::new(id.to_owned());
    fixture.hub.apply(&DataActor::App, &settle).unwrap();
    settle.take().unwrap()
}

#[test]
fn a_merge_claim_is_checked_by_the_connector_and_followed_by_the_app() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    approve(&fixture, id).unwrap();
    let of = Claimed::Review { review: id };
    // The branch's own head isn't on main.
    let head = git(&fixture.worktree, &["rev-parse", "HEAD"]);
    let started = started_here();
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "c1", of.clone(), &head))).unwrap();
    // Recording the claim ran no git: the connector checks it.
    assert_eq!(started_here(), started);
    let Some(ClaimOutcome::Rejected { message }) = check_claim(&fixture, "c1") else { panic!("not on main") };
    assert!(message.contains("isn't on main"), "{message}");
    // The app follows it, and only the app settles it, once.
    assert!(fixture.hub.apply(&agent(), &SettleClaim::new("c1".into())).is_err());
    assert_eq!(settle(&fixture, "c1").result.err(), Some(message));
    assert!(fixture.hub.apply(&DataActor::App, &SettleClaim::new("c1".into())).is_err());
    assert_eq!(fixture.hub.read(claims).unwrap(), []);

    // A squash merge on main is verified.
    git(&fixture.main, &["merge", "--squash", "-q", "work"]);
    git(&fixture.main, &["commit", "-qm", "Merge the work"]);
    let squash = git(&fixture.main, &["rev-parse", "HEAD"]);
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "c2", of, &squash[..9]))).unwrap();
    let outcome = check_claim(&fixture, "c2");
    let short = squash[..7].to_owned();
    let expected =
        ClaimOutcome::Verified { commit: squash.clone(), short, subject: "Merge the work".into(), base: "main".into() };
    assert_eq!(outcome.as_ref(), Some(&expected));
    assert_eq!(fixture.hub.read(claims).unwrap()[0].outcome, Some(expected));
    // While its claim waits, the app doesn't take it as found by itself.
    fixture.connector_reads(id);
    assert!(fixture.git_of(id).landed.is_some());
    assert_eq!(found_merges(&fixture.tasks(), &fixture.hub.read(book).unwrap()), []);
    // Settled, the review is merged and its ticket done in the same write.
    assert!(settle(&fixture, "c2").result.is_ok());
    let merged = fixture.review(id).request.merged.unwrap();
    assert_eq!(merged.commit, squash);
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::Done);
    assert_eq!(fixture.hub.read(claims).unwrap(), []);
}

#[test]
fn a_thread_started_before_the_pin_of_an_update_is_on_the_work_as_updated() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    // A comment from a tool has no code of its own: a change to its file may be to its line.
    let comment = |text: &str| Op::ReviewComment {
        id,
        thread: None,
        text: Some(text.into()),
        resolve: None,
        path: Some("a.txt".into()),
        lines: Some(LineRange::new(false, 3, false, 3)),
        code: None,
    };
    apply(&fixture.hub, &Role::Operator, comment("Before the update"));
    commit(&fixture.worktree, "a.txt", "l1\nl2\nlet total = items.iter().sum::<u32>();\nl4\nfive\n", "Change line 5");
    fixture.ask(None);
    // Asked again, the agent comments at once, on the work as it is now, before the pin.
    apply(&fixture.hub, &Role::Agent { thread: fixture.worker.clone() }, comment("After the update"));
    fixture.connector_pins();
    let threads = fixture.review(id).request.threads;
    let outdated: Vec<(u64, bool)> = threads.iter().map(|thread| (thread.id, thread.outdated)).collect();
    assert_eq!(outdated, [(1, true), (2, false)]);
}

fn answer(fixture: &Fixture, id: PullRequestId, verdict: Verdict) -> Result<(), Error> {
    let answer = crate::model::ReviewAnswer { verdict, comment: None, line_comments: Vec::new(), replies: Vec::new() };
    let action = TaskAction::new(Role::Operator, Op::Answer { id, answer });
    fixture.hub.apply(&data::actor(&Role::Operator), &action).map(drop)
}

fn approve(fixture: &Fixture, id: PullRequestId) -> Result<(), Error> {
    answer(fixture, id, Verdict::Approved)
}

#[test]
fn a_review_waiting_on_its_pin_cant_be_approved_or_merged() {
    let fixture = Fixture::new();
    let id = fixture.ask(Some("main"));
    assert!(fixture.review(id).request.unpinned());
    // Approved before the pin, with no branch pair yet, it would look like work with nothing to merge.
    let refused = approve(&fixture, id).unwrap_err().to_string();
    assert!(refused.contains("still pinning its diff"), "{refused}");
    assert!(answer(&fixture, id, Verdict::Merge).is_err());
    let merged = TaskAction::new(Role::App, Op::ReviewMerged { id, commit: "abc".into(), subject: "Merged".into() });
    assert!(fixture.hub.apply(&DataActor::App, &merged).is_err());
    // Asking for changes or commenting needs no pin.
    answer(&fixture, id, Verdict::ChangesRequested).unwrap();
    fixture.ask(Some("main"));
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::InReview);

    fixture.connector_pins();
    assert!(!fixture.review(id).request.unpinned());
    approve(&fixture, id).unwrap();
    // Work on a branch of its own is done once it's merged.
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::InReview);
    assert!(fixture.review(id).request.awaits_merge());
}

#[test]
fn a_failed_pin_keeps_the_review_unpinned_until_its_author_asks_again() {
    let fixture = Fixture::new();
    let id = fixture.ask(Some("nowhere"));
    fixture.connector_pins();
    let request = fixture.review(id).request;
    assert!(request.unpinned());
    assert!(request.pin_error().unwrap().contains("nowhere"));
    let refused = approve(&fixture, id).unwrap_err().to_string();
    assert!(refused.contains("couldn't be pinned"), "{refused}");
    // Asked again with the right target, it's pinned against that one.
    fixture.ask(Some("main"));
    let pin = fixture.review(id).request.pin.unwrap();
    assert_eq!((pin.ask, pin.target.as_deref(), pin.error), (2, Some("main"), None));
    fixture.connector_pins();
    let request = fixture.review(id).request;
    assert_eq!(request.snapshot.as_ref().unwrap().base_branch.as_deref(), Some("main"));
    assert!(!request.unpinned());
}

#[test]
fn a_stale_pin_result_is_dropped_and_the_newest_fills_its_own_request() {
    let fixture = Fixture::new();
    let id = fixture.ask(Some("main"));
    let first = fixture.hub.read(requests).unwrap().remove(0).pin.unwrap();
    assert_eq!(first.ask, 1);
    let stale = pin(&fixture.review(id), &first, fixture.cache.path(), 10).unwrap();
    // The agent moves the branch and asks again (in the same second) while the first pin runs.
    let head = commit(&fixture.worktree, "a.txt", "l1\nl2\nthree\nl4\nl5\n", "Lowercase");
    fixture.ask(Some("main"));
    let Pinned { git: read, snapshot, texts } = stale;
    let late =
        PullRequestGitAction::Pinned { git: Box::new(read), snapshot: Box::new(snapshot), texts, ask: first.ask };
    fixture.hub.apply(&connector(), &late).unwrap();
    // It changed nothing: the review still waits on the newer request's pin.
    assert_eq!(fixture.review(id).request.snapshot, None);
    assert!(fixture.hub.read(book).unwrap().is_updating(id));
    // A late failure of the first is stale too: the agent hears nothing of it.
    let failed = PullRequestGitAction::PinFailed { review: id, error: "Gone".into(), ask: first.ask };
    assert_eq!(fixture.hub.apply(&connector(), &failed).unwrap().effects, []);
    assert_eq!(fixture.review(id).request.pin_error(), None);

    fixture.connector_pins();
    let request = fixture.review(id).request;
    assert_eq!(request.snapshot.unwrap().head, head);
    // Each request's event has the version it compared: the first none, the update the new head.
    let versions: Vec<&str> =
        request.timeline.iter().filter_map(|event| event.version()).map(|version| version.head.as_str()).collect();
    assert_eq!(versions, [head.as_str()]);
    assert_eq!(fixture.git_of(id).range.unwrap().head, head);
}

#[test]
fn a_bot_outside_git_can_report_a_reviews_merge() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    approve(&fixture, id).unwrap();
    git(&fixture.main, &["merge", "--squash", "-q", "work"]);
    git(&fixture.main, &["commit", "-qm", "Merge the work"]);
    let squash = git(&fixture.main, &["rev-parse", "HEAD"]);
    let mut claim = claim(&fixture, "bot-merge", Claimed::Review { review: id }, &squash);
    claim.folder = fixture.cache.path().to_owned();
    claim.thread = ThreadRef { repo: claim.folder.clone(), id: "bot-home".into() };
    claim.by = Actor::Bot { id: "hubie".into() };
    fixture.hub.apply(&DataActor::Bot { id: "hubie".into() }, &PullRequestGitAction::Claim(claim)).unwrap();
    assert!(
        matches!(check_claim(&fixture, "bot-merge"), Some(ClaimOutcome::Verified { commit, .. }) if commit == squash)
    );
    assert!(settle(&fixture, "bot-merge").result.is_ok());
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::Done);
}

#[test]
fn a_merge_claim_before_the_pin_waits_for_it_and_is_checked_against_it() {
    let fixture = Fixture::new();
    let id = fixture.ask(Some("main"));
    // The worktree's own head, not merged anywhere.
    let head = git(&fixture.worktree, &["rev-parse", "HEAD"]);
    let of = Claimed::Review { review: id };
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "c1", of, &head))).unwrap();
    // No branch pair yet: the claim waits.
    assert_eq!(check_claim(&fixture, "c1"), None);
    assert_eq!(fixture.hub.read(claims).unwrap()[0].outcome, None);
    fixture.connector_pins();
    let Some(ClaimOutcome::Rejected { message }) = check_claim(&fixture, "c1") else { panic!("not on main") };
    assert!(message.contains("isn't on main"), "{message}");
    assert!(settle(&fixture, "c1").result.is_err());
    assert_eq!(fixture.review(id).request.merged, None);
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::InReview);
}

#[test]
fn a_merge_claim_on_a_review_whose_pin_failed_is_answered_with_why() {
    let fixture = Fixture::new();
    let id = fixture.ask(Some("main"));
    let head = git(&fixture.worktree, &["rev-parse", "HEAD"]);
    let of = Claimed::Review { review: id };
    // Claimed while the first pin runs; then the agent asks again, naming a branch that isn't there.
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "c1", of, &head))).unwrap();
    fixture.ask(Some("nowhere"));
    fixture.connector_pins();
    assert!(fixture.review(id).request.pin_error().is_some());
    // The claim doesn't wait for a pin that won't come: it's rejected, saying what to do.
    let Some(ClaimOutcome::Rejected { message }) = check_claim(&fixture, "c1") else { panic!("left waiting") };
    assert!(
        message.starts_with(&format!("Pull request {id} has no pinned diff: No branch named nowhere")),
        "{message}"
    );
    assert!(message.ends_with("Ask for its review again with pull_request_open."), "{message}");
    assert_eq!(settle(&fixture, "c1").result.err(), Some(message.clone()));
    // A claim the app would record now is refused at once, the same way, the ticket's own included.
    assert_eq!(fixture.review(id).request.unpinned_merge_reason(id), Some(message.clone()));
    assert_eq!(fixture.tasks().work_merge_refusal(fixture.ticket), Some(message));
    // Asked again with the right target, it's reported through the review, not by commit.
    fixture.ask(Some("main"));
    let pinning = fixture.tasks().work_merge_refusal(fixture.ticket).unwrap();
    assert!(pinning.contains("still pinning its diff"), "{pinning}");
    fixture.connector_pins();
    assert_eq!(fixture.review(id).request.unpinned_merge_reason(id), None);
    let refused = fixture.tasks().work_merge_refusal(fixture.ticket).unwrap();
    assert!(refused.contains("report a pull request's merge with pull_request_review"), "{refused}");
}

#[test]
fn two_claims_about_one_review_each_get_their_own_check() {
    let fixture = Fixture::new();
    let id = fixture.ask(Some("main"));
    fixture.connector_pins();
    approve(&fixture, id).unwrap();
    git(&fixture.main, &["merge", "--squash", "-q", "work"]);
    git(&fixture.main, &["commit", "-qm", "Merge the work"]);
    let squash = git(&fixture.main, &["rev-parse", "HEAD"]);
    let head = git(&fixture.worktree, &["rev-parse", "HEAD"]);
    let of = Claimed::Review { review: id };
    // A wrong commit, then the right one, in the same second, before the connector checks the first.
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "wrong", of.clone(), &head))).unwrap();
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "right", of.clone(), &squash))).unwrap();
    // Each claim has an id of its own.
    let again = PullRequestGitAction::Claim(claim(&fixture, "right", of, &squash));
    assert!(fixture.hub.apply(&agent(), &again).is_err());
    assert!(matches!(check_claim(&fixture, "wrong"), Some(ClaimOutcome::Rejected { .. })));
    let right = fixture.hub.read(claims).unwrap().into_iter().find(|claim| claim.id == "right").unwrap();
    assert_eq!(right.outcome, None);
    assert!(matches!(check_claim(&fixture, "right"), Some(ClaimOutcome::Verified { .. })));
    // Each is followed as its own check says.
    assert!(settle(&fixture, "wrong").result.is_err());
    let settled = settle(&fixture, "right");
    assert_eq!(settled.claim.commit, squash);
    assert!(settled.result.is_ok());
    assert_eq!(fixture.review(id).request.merged.unwrap().commit, squash);
}

#[test]
fn a_verified_merge_is_recorded_in_the_write_that_settles_its_claim() {
    let fixture = Fixture::new();
    // The ticket's work is squash-merged without a review.
    git(&fixture.main, &["merge", "--squash", "-q", "work"]);
    git(&fixture.main, &["commit", "-qm", "Merge the work"]);
    let squash = git(&fixture.main, &["rev-parse", "HEAD"]);
    let of = Claimed::Work { task: fixture.ticket };
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "c1", of, &squash))).unwrap();
    assert!(matches!(check_claim(&fixture, "c1"), Some(ClaimOutcome::Verified { .. })));
    // Checked, it stays until the app has followed it, however long that takes (the app closed meanwhile).
    assert!(fixture.hub.read(claims).unwrap()[0].outcome.is_some());
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::InDevelopment);
    let settled = settle(&fixture, "c1");
    let (_, tasks) = settled.result.unwrap();
    let task = tasks.get(fixture.ticket).unwrap();
    assert_eq!(task.status, crate::Status::Done);
    assert_eq!(task.outcome.as_deref(), Some(format!("Merged into main as {}", &squash[..7]).as_str()));
    // Both landed: the claim is gone, the ticket done.
    assert_eq!(fixture.hub.read(claims).unwrap(), []);
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::Done);
}

#[test]
fn a_merge_seen_first_is_checked_and_its_claim_goes_through() {
    let fixture = Fixture::new();
    let id = fixture.ask(Some("main"));
    fixture.connector_pins();
    approve(&fixture, id).unwrap();
    git(&fixture.main, &["merge", "--squash", "-q", "work"]);
    git(&fixture.main, &["commit", "-qm", "Merge the work"]);
    let squash = git(&fixture.main, &["rev-parse", "HEAD"]);
    // Agent Hub sees the work on main and closes the review as merged before the agent says so.
    fixture.connector_reads(id);
    let (_, landed) = found_merges(&fixture.tasks(), &fixture.hub.read(book).unwrap()).remove(0);
    apply(&fixture.hub, &Role::App, Op::ReviewMerged { id, commit: landed.commit, subject: landed.subject });
    // Its claim is still checked against the pinned branches, and settles as gone through.
    let of = Claimed::Review { review: id };
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "c1", of.clone(), &squash[..9]))).unwrap();
    assert!(matches!(check_claim(&fixture, "c1"), Some(ClaimOutcome::Verified { .. })));
    let settled = settle(&fixture, "c1");
    assert_eq!(settled.result.map(|(applied, _)| applied), Ok(Applied::default()));
    assert_eq!(fixture.review(id).request.merged.unwrap().commit, squash);
    // A wrong commit is still rejected.
    let head = git(&fixture.worktree, &["rev-parse", "HEAD"]);
    fixture.hub.apply(&agent(), &PullRequestGitAction::Claim(claim(&fixture, "c2", of, &head))).unwrap();
    assert!(matches!(check_claim(&fixture, "c2"), Some(ClaimOutcome::Rejected { .. })));
}

impl Fixture {
    /// `role` asks for a review of branch `branch` of the main repository, which isn't what's
    /// checked out there, on `ticket` (or, with none, on its thread).
    fn ask_branch(&self, role: &Role, ticket: Option<TaskId>, branch: &str) -> Result<PullRequestId, Error> {
        let pin = PinAsk {
            folder: self.main.clone(),
            target: Some("main".into()),
            branch: Some(branch.into()),
            moved: None,
            threads: 0,
            ask: 0,
        };
        let request = ReviewRequest { summary: "Polish".into(), ..ReviewRequest::default() };
        let new = NewPullRequest {
            title: "Polish".into(),
            repo: Some(self.main.clone()),
            ticket,
            pin: Some(pin),
            request,
            ..NewPullRequest::default()
        };
        let action = TaskAction::new(role.clone(), Op::RequestReview { review: new, texts: Texts::new() });
        self.hub.apply(&data::actor(role), &action)?;
        Ok(action.take().unwrap().0.review.unwrap())
    }
}

#[test]
fn a_thread_reviews_a_branch_that_isnt_checked_out_anywhere_it_works() {
    let fixture = Fixture::new();
    // A bot's thread: its folder isn't the repository, and the branch isn't a ticket's.
    let bot = ThreadRef { repo: fixture.main.parent().unwrap().join("home"), id: "genie".into() };
    git(&fixture.main, &["branch", "polish", "work"]);
    let id = fixture.ask_branch(&Role::Agent { thread: bot.clone() }, None, "polish").unwrap();
    let review = fixture.review(id);
    assert_eq!(review.on, PullRequestOn::Thread { thread: bot });
    assert_eq!(review.repo.as_deref(), Some(fixture.main.as_path()));
    assert_eq!(review.request.pin.as_ref().and_then(|pin| pin.branch.as_deref()), Some("polish"));
    fixture.connector_pins();
    let snapshot = fixture.review(id).request.snapshot.unwrap();
    assert_eq!(snapshot.branch.as_deref(), Some("polish"));
    assert_eq!(snapshot.head, git(&fixture.main, &["rev-parse", "polish"]));
    assert_eq!(snapshot.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
    // What git reads of it follows the branch in that repository, not a folder.
    let read = fixture.git_of(id);
    assert_eq!(read.head.map(|tip| tip.branch), Some("polish".into()));
    assert_eq!(read.commits.iter().map(|commit| commit.subject.as_str()).collect::<Vec<_>>(), ["Change line 3"]);
    // Asked again, it keeps both.
    let again = fixture.ask_branch(&Role::Agent { thread: fixture.review(id).requester.unwrap() }, None, "polish");
    assert_eq!(again.unwrap(), id);
    let pin = fixture.review(id).request.pin.unwrap();
    assert_eq!((pin.ask, pin.branch.as_deref()), (2, Some("polish")));
    assert_eq!(fixture.review(id).repo.as_deref(), Some(fixture.main.as_path()));
}

#[test]
fn a_ticket_review_can_name_its_branch_instead_of_the_agents_worktree() {
    let fixture = Fixture::new();
    git(&fixture.main, &["branch", "other", "work"]);
    let id = fixture.ask_branch(&Role::Operator, Some(fixture.ticket), "other").unwrap();
    assert_eq!(fixture.review(id).on, PullRequestOn::Ticket { ticket: fixture.ticket });
    fixture.connector_pins();
    let snapshot = fixture.review(id).request.snapshot.unwrap();
    assert_eq!(snapshot.branch.as_deref(), Some("other"));
    assert_eq!(snapshot.head, git(&fixture.worktree, &["rev-parse", "HEAD"]));
}

#[test]
fn a_branch_that_isnt_there_fails_its_pin_in_plain_words() {
    let fixture = Fixture::new();
    let id = fixture.ask_branch(&Role::Operator, Some(fixture.ticket), "nope").unwrap();
    fixture.connector_pins();
    let review = fixture.review(id);
    assert!(review.request.unpinned());
    let error = review.request.pin_error().unwrap();
    assert!(error.contains("There's no branch nope"), "{error}");
}

impl Fixture {
    /// A bot's home, which isn't a repository, and a new branch `branch` of the work in main.
    fn bot_home_with_branch(&self, branch: &str) -> ThreadRef {
        git(&self.main, &["branch", branch, "work"]);
        ThreadRef { repo: self.main.parent().unwrap().join("home"), id: "hubie-home".into() }
    }

    /// Squash-merges `branch` into main: the commit.
    fn squash(&self, branch: &str) -> String {
        git(&self.main, &["merge", "--squash", "-q", branch]);
        git(&self.main, &["commit", "-qm", "Merge the work"]);
        git(&self.main, &["rev-parse", "HEAD"])
    }

    /// The bot says, from its home, that it merged review `id` as `commit`.
    fn bot_claims(&self, home: &ThreadRef, id: PullRequestId, commit: &str) {
        let mut claim = claim(self, "bot-merge", Claimed::Review { review: id }, commit);
        claim.folder = home.repo.clone();
        claim.thread = home.clone();
        claim.by = Actor::Bot { id: "hubie".into() };
        self.hub.apply(&DataActor::Bot { id: "hubie".into() }, &PullRequestGitAction::Claim(claim)).unwrap();
    }
}

#[test]
fn a_bot_outside_git_lands_a_named_branch_and_its_review_merges() {
    let fixture = Fixture::new();
    let home = fixture.bot_home_with_branch("landing");
    let bot = Role::Bot { id: "hubie".into() };
    let id = fixture.ask_branch(&bot, Some(fixture.ticket), "landing").unwrap();
    assert_eq!(fixture.review(id).repo.as_deref(), Some(fixture.main.as_path()));
    fixture.connector_pins();
    approve(&fixture, id).unwrap();
    let squash = fixture.squash("landing");
    fixture.bot_claims(&home, id, &squash);
    assert!(
        matches!(check_claim(&fixture, "bot-merge"), Some(ClaimOutcome::Verified { commit, .. }) if commit == squash)
    );
    assert!(settle(&fixture, "bot-merge").result.is_ok());
    assert_eq!(fixture.review(id).request.merged.unwrap().commit, squash);
    assert_eq!(fixture.tasks().get(fixture.ticket).unwrap().status, crate::Status::Done);
    assert_eq!(found_merges(&fixture.tasks(), &fixture.hub.read(book).unwrap()).len(), 0);
}

#[test]
fn asking_again_with_a_repo_and_branch_moves_the_review_to_that_repo() {
    let fixture = Fixture::new();
    let home = fixture.bot_home_with_branch("landing");
    // Opened with the folder the bot works from, which isn't the repository.
    let request = ReviewRequest { summary: "Polish".into(), ..ReviewRequest::default() };
    let new = NewPullRequest {
        title: "Polish".into(),
        repo: Some(home.repo.clone()),
        ticket: Some(fixture.ticket),
        request,
        ..NewPullRequest::default()
    };
    let op = Op::RequestReview { review: new, texts: Texts::new() };
    let id = apply(&fixture.hub, &Role::Operator, op).review.unwrap();
    assert_eq!(fixture.review(id).repo.as_deref(), Some(home.repo.as_path()));
    let again = fixture.ask_branch(&Role::Bot { id: "hubie".into() }, Some(fixture.ticket), "landing").unwrap();
    assert_eq!(again, id);
    assert_eq!(fixture.review(id).repo.as_deref(), Some(fixture.main.as_path()));
    fixture.connector_pins();
    approve(&fixture, id).unwrap();
    let squash = fixture.squash("landing");
    fixture.bot_claims(&home, id, &squash);
    assert!(matches!(check_claim(&fixture, "bot-merge"), Some(ClaimOutcome::Verified { .. })));
}

#[test]
fn an_agents_review_is_in_its_tickets_repo_not_the_folder_it_works_from() {
    let fixture = Fixture::new();
    let elsewhere = ThreadRef { repo: fixture.main.parent().unwrap().join("home"), id: "elsewhere".into() };
    let attach = Op::Attach { id: fixture.ticket, thread: elsewhere.clone(), executing: true };
    apply(&fixture.hub, &Role::Operator, attach);
    let request = ReviewRequest { summary: "Done".into(), ..ReviewRequest::default() };
    let new = NewPullRequest { title: "Fix it".into(), request, ..NewPullRequest::default() };
    let role = Role::Agent { thread: elsewhere };
    let id = apply(&fixture.hub, &role, Op::RequestReview { review: new, texts: Texts::new() }).review.unwrap();
    assert_eq!(fixture.review(id).repo.as_deref(), Some(fixture.main.as_path()));
}

/// What the connector does for a read of `id` whatever the tips: the messages it sent its author.
fn read_and_tell(fixture: &Fixture, id: PullRequestId) -> Vec<String> {
    let review = fixture.review(id);
    let kept = fixture.hub.read(|read| of(read, id)).unwrap();
    let git = read(&review, kept.as_ref(), fixture.cache.path(), 30);
    let committed =
        fixture.hub.apply(&connector(), &PullRequestGitAction::Read { git: Box::new(git), asked_at: 30 }).unwrap();
    committed.effects.iter().map(|effect| effect.payload["text"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn a_branch_behind_its_target_says_how_far_and_tells_its_author_once_per_move() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    assert_eq!(fixture.git_of(id).behind_target, None);
    assert_eq!(read_and_tell(&fixture, id), Vec::<String>::new());

    // The target moves on: the read says how far, and the author is told.
    let tip = commit(&fixture.main, "b.txt", "b\n", "Elsewhere");
    let told = read_and_tell(&fixture, id);
    let read = fixture.git_of(id);
    let behind = read.behind_target.clone().unwrap();
    assert_eq!((behind.commits, behind.tip.as_str(), behind.target()), (1, tip.as_str(), "main"));
    assert_eq!(read.behind_notified.as_deref(), Some(tip.as_str()));
    // Only the branch's own change is shown.
    assert_eq!(read.files.iter().map(|file| file.change.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
    assert_eq!(told.len(), 1);
    assert_eq!(
        told[0],
        format!(
            "Pull request {id}: work is 1 commit behind main ({}). Rebase it onto main and the pull request will update by \
             itself. Agent Hub doesn't rebase for you.",
            &tip[..8]
        )
    );
    // The same tip again: nothing more.
    assert_eq!(read_and_tell(&fixture, id), Vec::<String>::new());
    // Moved again: told once more, with the new count.
    let tip = commit(&fixture.main, "c.txt", "c\n", "Elsewhere again");
    let told = read_and_tell(&fixture, id);
    assert_eq!((told.len(), fixture.git_of(id).behind_target.unwrap().commits), (1, 2));
    assert!(told[0].contains("2 commits behind main"), "{}", told[0]);

    // A rebase: the base moves to the target's tip, and nothing is behind or remembered.
    git(&fixture.worktree, &["rebase", "-q", "main"]);
    assert_eq!(read_and_tell(&fixture, id), Vec::<String>::new());
    let read = fixture.git_of(id);
    assert_eq!((read.behind_target, read.behind_notified), (None, None));
    assert_eq!(read.range.unwrap().base, tip);
    assert_eq!(read.files.len(), 1);
    // Moving again afterwards tells again.
    commit(&fixture.main, "d.txt", "d\n", "Once more");
    assert_eq!(read_and_tell(&fixture, id).len(), 1);
}

#[test]
fn a_branch_cut_from_the_remote_is_read_against_it_and_its_moving_alone_is_noticed() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    let start = git(&fixture.main, &["rev-parse", "main"]);
    // The remote is ahead of local main: the branch was rebased onto it.
    git(&fixture.main, &["checkout", "-q", "--detach"]);
    let upstream = commit(&fixture.main, "up.txt", "up\n", "Upstream");
    git(&fixture.main, &["checkout", "-q", "main"]);
    git(&fixture.main, &["update-ref", "refs/remotes/origin/main", &upstream]);
    git(&fixture.worktree, &["rebase", "-q", &upstream]);
    let review = fixture.review(id);
    fixture.connector_reads(id);
    let read = fixture.git_of(id);
    assert_eq!(read.base.as_ref().unwrap().commit, upstream);
    assert_eq!(read.range.as_ref().unwrap().base, upstream);
    assert_eq!(read.files.iter().map(|file| file.change.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
    assert_eq!(read.behind_target, None);
    assert!(current(&review, &read, tips(&review).as_ref()));
    assert_ne!(start, upstream);

    // A fetch that moves only origin/main makes the read stale, and the branch behind it.
    git(&fixture.main, &["checkout", "-q", "--detach", &upstream]);
    let newer = commit(&fixture.main, "newer.txt", "n\n", "Newer");
    git(&fixture.main, &["checkout", "-q", "main"]);
    git(&fixture.main, &["update-ref", "refs/remotes/origin/main", &newer]);
    assert!(!current(&review, &read, tips(&review).as_ref()));
    fixture.connector_reads(id);
    let read = fixture.git_of(id);
    assert_eq!(read.behind_target.unwrap().commits, 1);
    assert_eq!(read.conflicts, None);
}

#[test]
fn a_merged_review_isnt_told_its_branch_is_behind() {
    let fixture = Fixture::new();
    let id = fixture.ask(None);
    fixture.connector_pins();
    git(&fixture.main, &["merge", "--squash", "-q", "work"]);
    git(&fixture.main, &["commit", "-qm", "Merge the work"]);
    fixture.connector_reads(id);
    let landed = fixture.git_of(id).landed.unwrap();
    apply(&fixture.hub, &Role::App, Op::ReviewMerged { id, commit: landed.commit, subject: landed.subject });
    commit(&fixture.main, "b.txt", "b\n", "Elsewhere");
    assert_eq!(read_and_tell(&fixture, id), Vec::<String>::new());
    assert_eq!(fixture.git_of(id).behind_target, None);
}

mod gate {
    use ar_data::Error;
    use ar_repo::checks::parse;

    use super::*;
    use crate::model::ReviewAnswer;
    use crate::pull_request_checks::{CheckRun, CheckSource, CheckState, ChecksAction, RepoChecks};

    fn checks_file(gate: &str) -> ar_repo::checks::ChecksFile {
        parse(&format!(r#"{{"version": 1, "gate": {gate}, "checks": [{{"name": "tests", "command": "t"}}]}}"#)).unwrap()
    }

    /// What the checks connector records of `review`'s head: the file, how far behind, and the run.
    fn record(f: &Fixture, review: PullRequestId, gate: &str, behind: usize, state: Option<CheckState>) {
        let head = f.review(review).request.snapshot.unwrap().head;
        let checks = RepoChecks {
            review,
            head: head.clone(),
            base: "main".into(),
            file: Some(checks_file(gate)),
            errors: Vec::new(),
            fetched_at: Some(crate::pull_request_checks::tests_now()),
            fetch_error: None,
            behind,
            at: 0,
        };
        let runs = state
            .map(|state| CheckRun {
                review,
                head,
                name: "tests".into(),
                source: CheckSource::Local,
                state,
                required: true,
                attempt: 0,
                command: "t".into(),
                started: None,
                ended: None,
                exit_code: None,
                reason: None,
                log: None,
                url: None,
            })
            .into_iter()
            .collect();
        let action = ChecksAction::Planned { checks: Box::new(checks), runs };
        f.hub.apply(&DataActor::Connector { name: crate::pull_request_checks::CONNECTOR.into() }, &action).unwrap();
    }

    fn operator_answers(f: &Fixture, review: PullRequestId, verdict: Verdict) -> Result<(), Error> {
        let answer = ReviewAnswer { verdict, comment: None, line_comments: Vec::new(), replies: Vec::new() };
        let action = TaskAction::new(Role::Operator, Op::Answer { id: review, answer });
        f.hub.apply(&DataActor::Operator, &action).map(|_| ())
    }

    fn override_gate(f: &Fixture, role: &Role, review: PullRequestId) -> Result<(), Error> {
        let op = Op::OverrideGate { id: review, note: "Flaky".into(), head: String::new(), reasons: Vec::new() };
        let action = TaskAction::new(role.clone(), op);
        f.hub.apply(&data::actor(role), &action).map(|_| ())
    }

    fn asked() -> (Fixture, PullRequestId) {
        let f = Fixture::new();
        let review = f.ask(Some("main"));
        f.connector_pins();
        (f, review)
    }

    #[test]
    fn a_review_with_no_checks_file_has_no_gate() {
        let (f, review) = asked();
        operator_answers(&f, review, Verdict::Approved).unwrap();
    }

    #[test]
    fn approving_waits_for_the_required_checks_on_the_current_head() {
        let (f, review) = asked();
        record(&f, review, "{}", 0, Some(CheckState::Running));
        let refused = operator_answers(&f, review, Verdict::Approved).unwrap_err().to_string();
        assert!(refused.contains("merge gate refuses") && refused.contains("waiting for check tests"), "{refused}");
        let refused = operator_answers(&f, review, Verdict::Merge).unwrap_err().to_string();
        assert!(refused.contains("waiting for check tests"), "{refused}");
        assert!(f.review(review).is_open());
        // The same checks, passed.
        record(&f, review, "{}", 0, Some(CheckState::Running));
        let passed = CheckRun {
            state: CheckState::Passed,
            ..f.hub.read(crate::pull_request_checks::book).unwrap().runs.remove(0)
        };
        f.hub
            .apply(
                &DataActor::Connector { name: crate::pull_request_checks::CONNECTOR.into() },
                &ChecksAction::Progress(Box::new(passed)),
            )
            .unwrap();
        operator_answers(&f, review, Verdict::Approved).unwrap();
    }

    #[test]
    fn a_branch_behind_its_base_is_approved_but_not_merged_until_the_option_is_off() {
        let (f, review) = asked();
        record(&f, review, "{}", 2, Some(CheckState::Passed));
        let refused = operator_answers(&f, review, Verdict::Merge).unwrap_err().to_string();
        assert!(refused.contains("behind main by 2 commits"), "{refused}");
        record(&f, review, r#"{"require_rebased": false}"#, 2, Some(CheckState::Passed));
        operator_answers(&f, review, Verdict::Merge).unwrap();

        let (f, review) = asked();
        record(&f, review, "{}", 2, Some(CheckState::Passed));
        operator_answers(&f, review, Verdict::Approved).unwrap();
        // Its author is told to catch it up first.
        let told = f.hub.read(crate::review_delivery::incoming).unwrap();
        assert!(told.is_empty(), "queued, not yet delivered");
        let approved = f.review(review);
        let behind = f.hub.read(|read| crate::pull_request_checks::behind(read, &approved)).unwrap();
        let text = crate::sync::answer_message(&approved, behind, true);
        assert!(text.contains("work is 2 commits behind main: rebase it onto main before merging"), "{text}");
    }

    #[test]
    fn a_review_approved_while_behind_then_rebased_merges_without_a_breach() {
        let (f, review) = asked();
        record(&f, review, "{}", 1, Some(CheckState::Passed));
        operator_answers(&f, review, Verdict::Approved).unwrap();
        commit(&f.main, "b.txt", "b\n", "Elsewhere");
        git(&f.worktree, &["rebase", "-q", "main"]);
        f.ask_rebased(Some("main"), true);
        f.connector_pins();
        let after = f.review(review).request;
        assert!(after.answer.is_some_and(|answer| answer.verdict.merges()), "a clean rebase keeps the approval");
        let op = Op::ReviewMerged { id: review, commit: "abc1234".into(), subject: "Merged".into() };
        f.hub.apply(&DataActor::App, &TaskAction::new(Role::App, op)).unwrap();
        let request = f.review(review).request;
        assert!(
            !request.timeline.iter().any(|event| matches!(event.what, PullRequestChange::MergedWithoutGate { .. }))
        );
    }

    #[test]
    fn only_the_operator_lets_a_review_through_and_the_timeline_says_so() {
        let (f, review) = asked();
        record(&f, review, "{}", 0, Some(CheckState::Failed));
        assert!(operator_answers(&f, review, Verdict::Merge).is_err());
        for role in [Role::App, Role::Agent { thread: f.worker.clone() }] {
            assert!(override_gate(&f, &role, review).is_err(), "{role:?}");
        }
        override_gate(&f, &Role::Operator, review).unwrap();
        let events = f.review(review).request.timeline;
        let overridden = events.iter().find_map(|event| match &event.what {
            PullRequestChange::GateOverridden { reasons, note } => Some((reasons.clone(), note.clone())),
            _ => None,
        });
        let (reasons, note) = overridden.expect("the override is on the timeline");
        assert_eq!((reasons.as_slice(), note.as_str()), (&["check tests failed".to_owned()][..], "Flaky"));
        operator_answers(&f, review, Verdict::Merge).unwrap();
    }

    #[test]
    fn nothing_to_override_is_refused_and_a_new_head_needs_a_new_override() {
        let (f, review) = asked();
        record(&f, review, "{}", 0, Some(CheckState::Passed));
        assert!(override_gate(&f, &Role::Operator, review).is_err());
        let (f, review) = asked();
        record(&f, review, "{}", 0, Some(CheckState::Failed));
        override_gate(&f, &Role::Operator, review).unwrap();
        // The override is of that head: another head isn't covered.
        let mut changed = f.review(review);
        changed.request.snapshot.as_mut().unwrap().head = "other".into();
        let read = f
            .hub
            .read(|read| {
                crate::pull_request_checks::reasons(read, &changed, crate::pull_request_checks::Gate::Merge, None)
            })
            .unwrap();
        assert_eq!(read.len(), 1, "{read:?}");
    }

    #[test]
    fn a_merge_found_without_the_gate_stands_and_is_recorded() {
        let (f, review) = asked();
        record(&f, review, "{}", 0, Some(CheckState::Failed));
        let op = Op::ReviewMerged { id: review, commit: "abc1234".into(), subject: "Merged by hand".into() };
        let action = TaskAction::new(Role::App, op);
        f.hub.apply(&DataActor::App, &action).unwrap();
        let request = f.review(review).request;
        assert!(request.merged.is_some());
        assert!(request.timeline.iter().any(|event| matches!(
            &event.what,
            PullRequestChange::MergedWithoutGate { reasons } if reasons == &["check tests failed".to_owned()]
        )));
    }

    #[test]
    fn an_approved_review_merged_after_the_gate_let_it_through_isnt_a_breach() {
        let (f, review) = asked();
        record(&f, review, "{}", 0, Some(CheckState::Passed));
        operator_answers(&f, review, Verdict::Approved).unwrap();
        // The base moved meanwhile: the gate is judged when approving.
        record(&f, review, "{}", 1, Some(CheckState::Passed));
        let op = Op::ReviewMerged { id: review, commit: "abc1234".into(), subject: "Merged".into() };
        f.hub.apply(&DataActor::App, &TaskAction::new(Role::App, op)).unwrap();
        let request = f.review(review).request;
        assert!(
            !request.timeline.iter().any(|event| matches!(event.what, PullRequestChange::MergedWithoutGate { .. }))
        );
    }
}
