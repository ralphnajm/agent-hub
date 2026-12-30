//! A local pull request made one on GitHub: who may and when, what goes with it and what never does, and that
//! it's the same one after, whatever came first.

// The method path isn't general over the reader's lifetime.
#![allow(clippy::redundant_closure_for_method_calls)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use ar_data::{Actor as DataActor, Hub};
use ar_repo::changes::ChangeKind;
use ar_repo::files::FileChange;
use ar_repo::push::{Hunk, Hunks, Span};

use super::super::github_edits::{self, GITHUB, GithubEditAction, Outgoing, ReviewPush, with_marker};
use super::super::publish::{self, BranchPush, CreatePush, GIT_PUSH, Made, PublishAction};
use super::super::pull_requests::{PulledPullRequest, RefreshPullRequest};
use super::github_push::{
    bot, comment_op, connector, edit_comment, pulled, resolve_op, review, say, store, unsent, verified,
};
use crate::connection::ConnectionAction;
use crate::model::{
    LineRange, PullRequestChange, PullRequestCommit, PullRequestSnapshot, ReviewAnswer, ReviewRequest, Verdict,
};
use crate::pull_request::{NewPullRequest, PullRequest, PullRequestId, PullRequestOn};
use crate::pull_request_git::{ChangedPath, PullRequestGit, PullRequestGitAction, Range, Tip};
use crate::review_delivery::Feedback;
use crate::{
    Actor, NewTask, Op, Party, PullRequestHost, PullRequestRef, RemoteId, Role, Status, TaskAction, ThreadRef,
};

/// In every text that must stay here.
const WORD: &str = "plumage";

fn worker() -> Role {
    Role::Agent { thread: ThreadRef { repo: "/demo".into(), id: "chat".into() } }
}

fn pusher() -> DataActor {
    DataActor::Connector { name: GIT_PUSH.into() }
}

struct World {
    hub: Hub,
    path: PathBuf,
    id: PullRequestId,
    _dir: tempfile::TempDir,
}

impl World {
    /// A pull request of `sample` into `main`, on a ticket or on the chat that asked for it.
    fn new(on_ticket: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let hub = Hub::open(&path).unwrap();
        verified(&hub, None);
        let ticket = on_ticket.then(|| {
            let new = NewTask { title: "Work".into(), ..NewTask::default() };
            let action = TaskAction::new(Role::Operator, Op::Create(new));
            hub.apply(&DataActor::Operator, &action).unwrap();
            action.take().unwrap().0.created.unwrap()
        });
        let snapshot = PullRequestSnapshot {
            base: "fork".into(),
            head: "head".into(),
            branch: Some("sample".into()),
            base_branch: Some("main".into()),
            files: Vec::new(),
            commits: Vec::new(),
            at: 2,
        };
        let request =
            ReviewRequest { summary: "Fixes it".into(), snapshot: Some(snapshot), ..ReviewRequest::default() };
        let new = NewPullRequest {
            title: "A change".into(),
            repo: Some("/demo".into()),
            ticket,
            request,
            ..NewPullRequest::default()
        };
        let role = worker();
        let action = TaskAction::new(role.clone(), Op::RequestReview { review: new, texts: BTreeMap::new() });
        hub.apply(&crate::data::actor(&role), &action).unwrap();
        let id = action.take().unwrap().0.review.unwrap();
        let world = Self { hub, path, id, _dir: dir };
        world.read_git("head", None);
        world
    }

    /// The git connector read the branch at `head`.
    fn read_git(&self, head: &str, error: Option<&str>) {
        let tip = |branch: &str, commit: &str| Some(Tip { branch: branch.into(), commit: commit.into() });
        let file = |path: &str| ChangedPath {
            change: FileChange { path: path.into(), kind: ChangeKind::Modified, additions: 1, deletions: 0 },
            blob: "blob".into(),
        };
        let commit = PullRequestCommit {
            id: head.into(),
            subject: "Work".into(),
            time: 1,
            author: "Ada".into(),
            email: "ada@home.test".into(),
        };
        let git = PullRequestGit {
            head: tip("sample", head),
            base: tip("main", "base"),
            range: Some(Range { base: "fork".into(), head: head.into() }),
            files: vec![file("README.md"), file("src/lib.rs")],
            commits: vec![commit],
            error: error.map(Into::into),
            ..PullRequestGit::new(self.id, 5)
        };
        let action = PullRequestGitAction::Read { git: Box::new(git), asked_at: 5 };
        self.hub.apply(&DataActor::Connector { name: "git".into() }, &action).unwrap();
    }

    fn review(&self) -> PullRequest {
        review(&self.hub, self.id)
    }

    fn say(&self, role: Role, op: Op) {
        say(&self.hub, role, op).unwrap();
    }

    fn line(&self, role: Role, path: &str, line: u32, text: &str) -> u64 {
        let lines = Some(LineRange::one(false, line));
        self.say(
            role,
            Op::ReviewComment {
                id: self.id,
                thread: None,
                text: Some(text.into()),
                resolve: None,
                path: Some(path.into()),
                lines,
                code: None,
            },
        );
        self.review().request.threads.last().unwrap().id
    }

    fn offer(&self) -> Result<publish::Offer, String> {
        let git = self.hub.read(|read| crate::pull_request_git::of(read, self.id)).unwrap();
        publish::offer(&self.review(), git.as_ref())
    }

    /// The operator confirms what they're shown.
    fn start_as(&self, actor: &DataActor) -> Result<(), String> {
        let offer = self.offer()?;
        let threads = offer.threads.iter().map(|going| (going.n, going.comments)).collect();
        let start = PublishAction::Start { review: self.id, head: offer.head, threads };
        self.hub.apply(actor, &start).map(|_| ()).map_err(|error| error.to_string())
    }

    fn start(&self) {
        self.start_as(&DataActor::Operator).unwrap();
    }

    fn waiting<T: serde::de::DeserializeOwned>(&self, connector: &str, kind: &str) -> Option<(String, T)> {
        let rows = self.hub.read(|read| read.unsent(connector)).unwrap();
        let row = rows.into_iter().find(|row| row.effect.kind == kind)?;
        Some((row.effect.id, serde_json::from_value(row.effect.payload).unwrap()))
    }

    fn sql(&self, sql: &str, id: &str) {
        let db = rusqlite::Connection::open(&self.path).unwrap();
        assert_eq!(db.execute(sql, [id]).unwrap(), 1);
    }

    /// The connector sent it, or gave it up.
    fn end(&self, id: &str, state: &str) {
        self.sql(&format!("UPDATE outbox SET state = '{state}', error = 'why' WHERE id = ?1"), id);
    }

    fn try_push(&self) -> Result<(), String> {
        let (id, push) = self.waiting::<BranchPush>(GIT_PUSH, publish::BRANCH_PUSH).expect("a push waits");
        let applied = self.hub.apply(&pusher(), &PublishAction::Pushed { push, hunks: hunks() });
        applied.map_err(|error| error.to_string())?;
        self.end(&id, "done");
        Ok(())
    }

    fn create(&self) -> CreatePush {
        self.waiting(GITHUB, publish::CREATE).expect("a create waits").1
    }

    /// GitHub makes it and its answer comes back.
    fn created(&self) {
        let (id, push) = self.waiting::<CreatePush>(GITHUB, publish::CREATE).expect("a create waits");
        let fresh = there(&push);
        let made = Made {
            id: fresh.id,
            number: fresh.number,
            url: fresh.url,
            title: fresh.title,
            body: push.body.clone(),
            head: fresh.head,
            base: fresh.base,
            created: fresh.created,
            updated: fresh.updated,
        };
        self.hub.apply(&connector(), &PublishAction::Created { push, made }).unwrap();
        self.end(&id, "done");
    }

    fn publish(&self) {
        self.start();
        self.try_push().unwrap();
        self.created();
    }

    /// Every row the outbox has or had for a host, but for who hears of it here.
    #[track_caller]
    fn kept_here(&self) {
        let db = rusqlite::Connection::open(&self.path).unwrap();
        let mut rows = db
            .prepare(
                "SELECT kind || ' ' || payload FROM outbox WHERE connector IN ('github', 'git_push')
                 UNION ALL SELECT value FROM outbox_fields",
            )
            .unwrap();
        for row in rows.query_map([], |row| row.get::<_, String>(0)).unwrap().map(Result::unwrap) {
            assert!(!row.to_lowercase().contains(WORD), "{row}");
        }
    }

    fn count(&self) -> usize {
        self.hub.read(|read| Ok(read.all::<PullRequest>()?.len())).unwrap()
    }
}

/// Lines 1 to 10 of README.md and 20 to 30 of src/lib.rs are in the diff.
fn hunks() -> Hunks {
    let hunk = |start, len| vec![Hunk { old: Span { start, len: 3 }, new: Span { start, len } }];
    BTreeMap::from([("README.md".into(), hunk(1, 10)), ("src/lib.rs".into(), hunk(20, 11))])
}

/// The pull request `push` makes, as a pull reads it.
fn there(push: &CreatePush) -> PulledPullRequest {
    PulledPullRequest {
        id: "PR_new".into(),
        number: 18,
        url: "https://github.com/o/demo/pull/18".into(),
        title: push.title.clone(),
        body: with_marker(&push.body, &push.nonce),
        author: Some("ada".into()),
        reviewers: Vec::new(),
        branch: push.branch.clone(),
        base_branch: push.base.clone(),
        created: 50,
        updated: 60,
        checks: crate::pull_request::PullRequestChecks::None,
        threads: Vec::new(),
        ..pulled()
    }
}

fn answer(id: PullRequestId, verdict: Verdict, comment: &str) -> Op {
    let comment = Some(comment.into());
    Op::Answer { id, answer: ReviewAnswer { verdict, comment, line_comments: Vec::new(), replies: Vec::new() } }
}

/// The texts of `review`'s threads and conversation that aren't private.
fn public(review: &PullRequest) -> Vec<String> {
    let request = &review.request;
    let in_threads = request.threads.iter().flat_map(|thread| &thread.comments).filter(|said| !said.private);
    let on_it = request.timeline.iter().filter_map(|event| match &event.what {
        PullRequestChange::Comment { text, private: false, .. } => Some(text.clone()),
        PullRequestChange::Submitted { comment, private: false, .. } => comment.clone(),
        _ => None,
    });
    in_threads.map(|said| said.text.clone()).chain(on_it).collect()
}

/// All kinds of things said on it: the first two threads are the operator's to send.
fn talk(world: &World) -> (u64, u64) {
    let me = || Role::Operator;
    let id = world.id;
    let shown = world.line(me(), "README.md", 4, "Say why");
    world.say(me(), comment_op(id, Some(shown), "And how"));
    world.say(worker(), comment_op(id, Some(shown), "Plumage, says the agent"));
    let hidden = world.line(me(), "src/lib.rs", 3, "Rename this");
    world.line(bot(), "README.md", 2, "Plumage, says the bot");
    world.say(me(), comment_op(id, Some(hidden + 1), "Plumage back to the bot"));
    world.line(me(), "elsewhere.rs", 1, "Plumage where nothing changed");
    let settled = world.line(me(), "README.md", 5, "Plumage that's settled");
    world.say(me(), resolve_op(id, settled, true));
    world.say(me(), comment_op(id, None, "Plumage on the whole"));
    world.say(me(), answer(id, Verdict::ChangesRequested, "Plumage in a verdict"));
    (shown, hidden)
}

#[test]
fn only_the_operators_open_threads_go_as_one_review_and_nothing_else_ever_does() {
    let world = World::new(true);
    let (shown, hidden) = talk(&world);
    let offer = world.offer().unwrap();
    assert_eq!((offer.sent, offer.kept), (3, 7));
    let going: Vec<_> = offer.threads.iter().map(|going| (going.n, going.comments)).collect();
    assert_eq!(going, [(shown, 3), (hidden, 1)]);
    world.start();
    // Said after they confirmed.
    world.say(Role::Operator, comment_op(world.id, Some(shown), "Plumage afterwards"));
    world.line(Role::Operator, "README.md", 6, "Plumage in a new thread");
    world.try_push().unwrap();
    world.kept_here();
    world.created();
    world.kept_here();

    let rows = unsent(&world.hub);
    assert_eq!(rows.iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>(), ["pr.review", "pr.thread.reply"]);
    let sent = &rows[0].1;
    assert_eq!(
        (sent["event"].as_str(), sent["body"].as_str(), sent["head"].as_str()),
        (Some("COMMENT"), Some(""), Some("head"))
    );
    let threads = sent["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 2);
    // On its line where the diff shows it, else on the file.
    assert_eq!((threads[0]["body"].as_str(), threads[0]["line"].as_u64()), (Some("Say why"), Some(4)));
    assert_eq!((threads[1]["body"].as_str(), threads[1]["line"].as_u64()), (Some("Rename this"), None));
    assert_eq!((rows[1].1["body"].as_str(), rows[1].1["thread"].as_u64()), (Some("And how"), Some(shown)));
    assert_eq!(public(&world.review()), ["Say why", "And how", "Rename this"]);

    // Once it's there, a pull shows each thing once, and what stayed is still here.
    let push: ReviewPush = serde_json::from_value(sent.clone()).unwrap();
    let remote = |id: String| RemoteId { id: Some(id), url: None };
    let threads = push.threads.iter().map(|t| (t.n, remote(format!("PRRT_{}", t.n)), remote(format!("PRRC_{}", t.n))));
    let sent = GithubEditAction::ReviewSent {
        threads: threads.collect(),
        round: remote("PRR_1".into()),
        replies: Vec::new(),
        push,
    };
    let before = world.review();
    world.hub.apply(&connector(), &sent).unwrap();
    assert_eq!(world.review().request.threads.len(), before.request.threads.len());
    for thread in &world.review().request.threads {
        assert_eq!(thread.is_private(), thread.remote.is_none(), "{thread:?}");
    }
    world.kept_here();
}

#[test]
fn it_stays_the_same_pull_request_with_every_key_it_had() {
    let world = World::new(true);
    let (shown, hidden) = talk(&world);
    let before = world.review();
    world.publish();
    let after = world.review();
    assert_eq!((after.host(), after.key().as_str()), (PullRequestHost::Github, "demo#18"));
    assert_eq!((after.id, &after.on, world.count()), (before.id, &before.on, 1));
    for name in ["PR-1", "CR-1", "r1"] {
        assert!(after.is_named(name.parse::<PullRequestRef>().unwrap()), "{name}");
    }
    assert_eq!(after.created_by, Actor::Operator);
    assert!(!after.has_reviewer(&Party::operator()), "GitHub asks nobody to review their own");
    assert!(after.is_open() && after.request.answer.is_none() && after.request.pin.is_none());
    let ticket = world.hub.read(|read| read.get::<crate::Task>(&after.ticket().unwrap().key())).unwrap().unwrap();
    assert_eq!(ticket.status, Status::InReview);

    // The threads that went are on the timeline by themselves, once, and in no round of ours.
    let timeline = &after.request.timeline;
    for n in [shown, hidden] {
        let alone =
            timeline.iter().filter(|e| matches!(e.what, PullRequestChange::Commented { thread } if thread == n));
        assert_eq!(alone.count(), 1);
    }
    assert!(timeline.is_sorted_by_key(|event| event.at));

    // It's read again, by both connectors, and its author hears of it without being woken.
    assert!(world.hub.read(|read| read.get::<RefreshPullRequest>("r1")).unwrap().is_some());
    let asked = world.hub.read(crate::pull_request_git::requests).unwrap();
    assert!(asked.iter().any(|request| request.review == after.id && request.pin.is_none()));
    let told: Vec<Feedback> = world
        .hub
        .pending_effects("review-delivery")
        .unwrap()
        .into_iter()
        .map(|effect| serde_json::from_value(effect.payload).unwrap())
        .collect();
    let told = told.last().unwrap();
    assert_eq!(told.kind, crate::review_delivery::Kind::Batched);
    assert!(told.text.contains("PR-1") && told.text.contains("demo#18"), "{}", told.text);

    // And an agent can't go on with it as a local one.
    let tasks = world.hub.read(crate::data::load).unwrap();
    assert!(tasks.review_for_request(&after.on).is_err());
}

#[test]
fn a_thread_out_of_a_round_leaves_the_rest_of_it_here() {
    let world = World::new(false);
    let line = |path: &str, text: &str| {
        crate::model::LineComment::on(path.into(), Some(LineRange::one(false, 4)), text.into(), None)
    };
    let round = |line_comments| Op::Answer {
        id: world.id,
        answer: ReviewAnswer { verdict: Verdict::Commented, comment: None, line_comments, replies: Vec::new() },
    };
    world.say(Role::Operator, round(vec![line("README.md", "All of a round")]));
    world.say(Role::Operator, round(vec![line("README.md", "Half of one"), line("elsewhere.rs", "Plumage")]));
    world.publish();
    let after = world.review();
    let rounds: Vec<_> = after
        .request
        .timeline
        .iter()
        .filter_map(|event| match &event.what {
            PullRequestChange::Submitted { threads, private, .. } => Some((threads.clone(), *private)),
            _ => None,
        })
        .collect();
    assert_eq!(rounds, [(vec![3], true)]);
    world.kept_here();
}

#[test]
fn a_thread_resolved_or_deleted_meanwhile_doesnt_go() {
    let world = World::new(false);
    let first = world.line(Role::Operator, "README.md", 4, "Plumage: resolved");
    world.line(Role::Operator, "README.md", 5, "Taken back");
    world.line(Role::Operator, "README.md", 6, "Still said");
    world.start();
    world.try_push().unwrap();
    world.say(Role::Operator, resolve_op(world.id, first, true));
    world.say(Role::Operator, edit_comment(world.id, "t2.0", None));
    world.created();
    let rows = unsent(&world.hub);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1["threads"].as_array().unwrap().len(), 1);
    assert_eq!(rows[0].1["threads"][0]["body"], "Still said");
    world.kept_here();
}

#[test]
fn a_pull_that_comes_before_the_answer_gives_the_same_and_only_one() {
    for (on_ticket, state) in [(true, "pending"), (false, "pending"), (false, "failed")] {
        let said = |world: &World| {
            talk(world);
            world.start();
            world.try_push().unwrap();
        };
        let (usual, early) = (World::new(on_ticket), World::new(on_ticket));
        said(&usual);
        usual.created();
        said(&early);
        let push = early.create();
        let (create, _) = early.waiting::<CreatePush>(GITHUB, publish::CREATE).unwrap();
        early.end(&create, state);
        store(&early.hub, there(&push), 70);
        early.kept_here();
        assert_eq!(early.count(), 1, "it isn't taken for another");
        assert_eq!(public(&early.review()), public(&usual.review()));
        let shape = |world: &World| {
            let mut review = world.review();
            review.remote.as_mut().unwrap().synced = None;
            review.request.threads.iter_mut().flat_map(|t| &mut t.comments).for_each(|said| said.at = 0);
            review.request.timeline.iter_mut().for_each(|event| event.at = 0);
            review.request.timeline.sort_by_key(|event| format!("{event:?}"));
            review
        };
        assert_eq!(shape(&early), shape(&usual));
        let kinds = |world: &World| {
            unsent(&world.hub)
                .into_iter()
                .map(|(kind, _)| kind)
                .filter(|kind| kind != publish::CREATE)
                .collect::<Vec<_>>()
        };
        assert_eq!(kinds(&early), kinds(&usual));
        // One given up on isn't offered again; one that waits finds it done.
        assert_eq!(early.waiting::<CreatePush>(GITHUB, publish::CREATE).is_some(), state == "pending");
        // The next pull changes nothing of what's whose, and has no marker.
        store(&early.hub, PulledPullRequest { updated: 80, ..there(&push) }, i64::MAX);
        let mine = early.review();
        assert_eq!(public(&mine), public(&usual.review()));
        assert_eq!((mine.request.summary.as_str(), early.count()), ("Fixes it", 1));
    }
}

#[test]
fn what_was_rewritten_meanwhile_goes_as_an_edit() {
    let world = World::new(false);
    world.start();
    world.try_push().unwrap();
    let edit = Op::EditReview { id: world.id, title: Some("A better name".into()), summary: None };
    world.say(Role::Operator, edit);
    world.created();
    let rows = unsent(&world.hub);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].0.as_str(), rows[0].1["field"].as_str()), (github_edits::EDIT, Some("title")));
    assert_eq!((rows[0].1["text"].as_str(), rows[0].1["was"].as_str()), (Some("A better name"), Some("A change")));
    // A pull before it's sent keeps it.
    store(
        &world.hub,
        PulledPullRequest {
            title: "A change".into(),
            body: "Fixes it".into(),
            updated: 90,
            ..there(&CreatePush {
                target: publish::Draft { review: world.id, scope: "o/demo".into() },
                nonce: "n".into(),
                branch: "sample".into(),
                base: "main".into(),
                title: "A change".into(),
                body: "Fixes it".into(),
                threads: Vec::new(),
            })
        },
        91,
    );
    assert_eq!(world.review().title, "A better name");
}

#[test]
fn only_the_operator_publishes_and_only_what_they_saw() {
    let world = World::new(false);
    for actor in [crate::data::actor(&bot()), crate::data::actor(&worker()), DataActor::App, connector(), pusher()] {
        assert!(world.start_as(&actor).is_err(), "{actor:?}");
    }
    // A connector acknowledges only its own step.
    world.start();
    let (_, push) = world.waiting::<BranchPush>(GIT_PUSH, publish::BRANCH_PUSH).unwrap();
    let pushed = PublishAction::Pushed { push, hunks: hunks() };
    assert!(world.hub.apply(&connector(), &pushed).is_err());
    assert!(world.start_as(&DataActor::Operator).unwrap_err().contains("already being published"));

    let world = World::new(false);
    let offer = world.offer().unwrap();
    world.read_git("newer", None);
    let start = PublishAction::Start { review: world.id, head: offer.head, threads: Vec::new() };
    assert!(world.hub.apply(&DataActor::Operator, &start).unwrap_err().to_string().contains("new commits"));
    // Threads they weren't shown don't go, whoever's they are.
    world.line(Role::Operator, "README.md", 4, "Plumage they didn't see");
    let start = PublishAction::Start { review: world.id, head: "newer".into(), threads: Vec::new() };
    world.hub.apply(&DataActor::Operator, &start).unwrap();
    world.try_push().unwrap();
    world.created();
    assert_eq!(unsent(&world.hub).len(), 0);
    world.kept_here();
}

#[test]
fn it_waits_for_a_branch_a_pin_and_a_connection_and_not_for_an_agent_that_merges() {
    let refused = |world: &World| world.start_as(&DataActor::Operator).unwrap_err();
    let world = World::new(false);
    world.read_git("head", Some("no repository"));
    assert_eq!(refused(&world), "Its branch isn't read yet");
    world.read_git("head", None);
    verified(&world.hub, Some(false));
    assert!(refused(&world).contains("Turn on GitHub"));
    verified(&world.hub, Some(true));
    let sync = |on| ConnectionAction::SetRepo { repo: "/demo".into(), on };
    world.hub.apply(&DataActor::Operator, &sync(false)).unwrap();
    assert!(refused(&world).contains("Turn on GitHub"));
    world.hub.apply(&DataActor::Operator, &sync(true)).unwrap();
    world.say(Role::Operator, answer(world.id, Verdict::Approved, "Go"));
    assert_eq!(refused(&world), "Its agent is merging it");

    // Approved or closed while its branch went: it goes no further, and is as it was.
    for verdict in [Verdict::Approved, Verdict::Closed] {
        let world = World::new(false);
        world.start();
        world.say(Role::Operator, answer(world.id, verdict, "Go"));
        let before = world.review();
        world.try_push().unwrap_err();
        assert_eq!(world.review(), before);
        assert!(world.waiting::<CreatePush>(GITHUB, publish::CREATE).is_none());
    }
}

#[test]
fn a_failure_leaves_it_local_and_trying_again_finds_what_github_may_have_made() {
    let world = World::new(false);
    world.line(Role::Operator, "README.md", 4, "Say why");
    let before = world.review();
    world.start();
    let publishing = || world.hub.read(|read| Outgoing::of(read, world.id)).unwrap().publishing().cloned();
    assert!(publishing().is_some_and(|row| !row.failed));
    let (id, first) = world.waiting::<BranchPush>(GIT_PUSH, publish::BRANCH_PUSH).unwrap();
    world.end(&id, "failed");
    assert!(publishing().is_some_and(|row| row.failed && row.error.as_deref() == Some("why")));
    assert_eq!(world.review(), before);
    // Retry sends the same again, whichever connector it's for.
    world.hub.apply(&DataActor::Operator, &GithubEditAction::Retry { id: id.clone() }).unwrap();
    assert!(publishing().is_some_and(|row| !row.failed));
    world.try_push().unwrap();
    let (id, _) = world.waiting::<CreatePush>(GITHUB, publish::CREATE).unwrap();
    world.end(&id, "failed");
    // Publishing anew takes the place of the failure, with the same marker.
    world.start();
    assert!(world.waiting::<CreatePush>(GITHUB, publish::CREATE).is_none());
    let (id, second) = world.waiting::<BranchPush>(GIT_PUSH, publish::BRANCH_PUSH).unwrap();
    assert_eq!(second.nonce, first.nonce);
    assert_eq!(world.review(), before);
    world.end(&id, "failed");
    world.hub.apply(&DataActor::Operator, &GithubEditAction::Discard { id }).unwrap();
    assert!(publishing().is_none());
    assert_eq!(world.review(), before);
}

#[test]
fn one_on_github_by_the_time_its_answer_comes_or_gone_is_left_as_it_is() {
    let world = World::new(true);
    world.start();
    world.try_push().unwrap();
    let push = world.create();
    // Opened by hand of the same branch.
    store(&world.hub, PulledPullRequest { body: "By hand".into(), ..there(&push) }, 70);
    let hosted = world.review();
    assert_eq!(hosted.host(), PullRequestHost::Github);
    world.created();
    assert_eq!(world.review(), hosted);
    let refusal = world.hub.read(|read| publish::refusal(read, &push.target)).unwrap();
    assert_eq!(refusal.as_deref(), Some("It's already demo#18"));
    assert!(matches!(hosted.on, PullRequestOn::Ticket { .. }));
}
