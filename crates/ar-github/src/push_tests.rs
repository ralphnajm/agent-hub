//! Sending to GitHub, through the engine and a `curl` that answers from recorded fixtures.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ar_data::sync::Engine;
use ar_data::{Actor, Hub};
use ar_tasks::connection::{ConnectionAction, HostedRepo, PullRequests};
use ar_tasks::hosted::PulledPerson;
use ar_tasks::hosted::files::HostedFiles;
use ar_tasks::hosted::github_edits::{GithubEditAction, with_marker};
use ar_tasks::hosted::pull_requests::{
    PulledPullRequest, PulledPullRequestComment, PulledPullRequests, PulledRound, PulledThread,
};
use ar_tasks::model::{
    LineRange, PullRequestChange, PullRequestSnapshot, ReviewAnswer, ReviewRequest, ThreadRef, Verdict,
};
use ar_tasks::pull_request::PullRequestChecks;
use ar_tasks::{
    Account, FileStore, Host, HostedAction, NewPullRequest, Op, PullRequest, PullRequestId, RemoteId, Role, TaskAction,
};

use super::*;

fn fixture(file: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// The nonce the marked fixtures carry, which a test swaps for the one its effect has.
const NONCE: &str = "nonce-fixture";

/// A `curl` that answers by a word of the request on its standard input: the fixtures for the
/// key, one per time it's asked (the last again after that), with a status. Each key it matched
/// is logged to `ops`, and what was asked to `bodies`.
fn fake_curl(dir: &Path, answers: &[(&str, &[&str], u16)], nonce: Option<&str>) -> Http {
    let mut script = String::from("#!/bin/sh\ninput=$(cat)\n");
    let ops = dir.join("ops");
    let bodies = dir.join("bodies");
    let _ = writeln!(script, "printf '%s\\n' \"$input\" >> '{}'", bodies.display());
    for (index, (key, files, status)) in answers.iter().enumerate() {
        let count = dir.join(format!("count{index}"));
        let mut pick = String::new();
        for (at, file) in files.iter().enumerate() {
            let body = dir.join(format!("{index}-{at}.json"));
            std::fs::write(&body, fixture(file).replace(NONCE, nonce.unwrap_or(NONCE))).unwrap();
            let _ = write!(pick, "if [ \"$n\" -le {at} ]; then cat '{}'; el", body.display());
        }
        pick.push_str("se :; fi");
        let last = dir.join(format!("{index}-{}.json", files.len() - 1));
        let _ = writeln!(
            script,
            "case \"$input\" in *'{key}'*) n=$(cat '{c}' 2>/dev/null || echo 0); echo $((n+1)) > '{c}'; echo '{key}' >> '{ops}'; \
             {pick}; if [ \"$n\" -ge {len} ]; then cat '{last}'; fi; printf '\\n%s' {status}; exit 0;; esac",
            c = count.display(),
            ops = ops.display(),
            len = files.len(),
            last = last.display(),
        );
    }
    script.push_str("printf '\\n%s' 404\n");
    let program = dir.join("curl");
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    Http::with_curl(program)
}

fn viewer() -> PulledPerson {
    PulledPerson {
        active: true,
        app: false,
        github: None,
        id: "583231".into(),
        name: "Ada".into(),
        login: Some("ada".into()),
        email: None,
        avatar: None,
        url: None,
    }
}

fn comment(id: &str, by: &str, at: i64, body: &str) -> PulledPullRequestComment {
    PulledPullRequestComment {
        remote: RemoteId { id: Some(id.into()), url: None },
        by: Some(by.into()),
        at,
        body: body.into(),
        edited: None,
        round: None,
    }
}

fn pulled() -> PulledPullRequest {
    PulledPullRequest {
        id: "PR_demo_17".into(),
        number: 17,
        url: "https://github.com/fixture/demo/pull/17".into(),
        title: "Import the demo patch".into(),
        body: String::new(),
        author: Some("grace".into()),
        reviewers: vec!["583231".into()],
        branch: "github-feature".into(),
        head_repo: None,
        head: "a".repeat(40),
        base_branch: "main".into(),
        base: "b".repeat(40),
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
        threads: vec![PulledThread {
            id: "PRRT_first".into(),
            path: "README.md".into(),
            line: Some(5),
            end_line: None,
            old_side: false,
            start_old_side: None,
            resolved: false,
            outdated: false,
            comments: vec![comment("PRRC_first", "grace", 5, "Keep this explanation with the change.")],
        }],
        comments: Vec::new(),
    }
}

struct World {
    hub: Arc<Hub>,
    engine: Option<Engine>,
    dir: tempfile::TempDir,
    review: PullRequestId,
    /// The repo folders the connector finds, for a test that reads.
    repos: Vec<PathBuf>,
}

fn connector_actor() -> Actor {
    Actor::Connector { name: "github".into() }
}

/// A hub with the pull request stored, and the engine sending through `answers`.
fn world(answers: &[(&str, &[&str], u16)]) -> World {
    let mut world = World::new();
    world.start(answers, None);
    world
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(Hub::in_memory().unwrap());
        let repo = PathBuf::from("/demo");
        hub.apply(
            &connector_actor(),
            &ConnectionAction::Verified {
                host: Host::Github,
                viewer: Account { id: "583231".into(), login: Some("ada".into()), url: None },
                teams: Vec::new(),
                repos: vec![HostedRepo {
                    name: "fixture/demo".into(),
                    path: repo.clone(),
                    reachable: true,
                    push: None,
                }],
                from_cli: false,
            },
        )
        .unwrap();
        let page = PulledPullRequests {
            repo,
            scope: "fixture/demo".into(),
            selection: PullRequests::InvolvingMe,
            viewer: viewer(),
            people: Vec::new(),
            reviews: vec![pulled()],
            missing: Vec::new(),
            backfill: false,
            asked_at: 3,
        };
        hub.apply(&connector_actor(), &HostedAction::StoreReviews(Box::new(page))).unwrap();
        let review = hub.read(|read| Ok(read.all::<PullRequest>()?[0].id)).unwrap();
        Self { hub, engine: None, dir, review, repos: Vec::new() }
    }

    /// Starts sending; `nonce` is put where the marked fixtures have theirs.
    fn start(&mut self, answers: &[(&str, &[&str], u16)], nonce: Option<&str>) {
        let mut with_user = vec![("/user\"", &["user.json"][..], 200)];
        with_user.extend_from_slice(answers);
        let http = fake_curl(self.dir.path(), &with_user, nonce);
        let repos = self.repos.clone();
        let sources = Sources {
            saved: Arc::new(|| Some("ghp_secret".into())),
            cli_allowed: Arc::new(|| true),
            cli: Arc::new(|| None),
            repos: Arc::new(move || repos.clone()),
        };
        let connector = GithubConnector::new(sources).with_http(http).with_files(self.files());
        // Nothing else to wait out between requests.
        let connector = GithubConnector { pacer: Pacer::new(Duration::ZERO), ..connector };
        self.engine = Some(Engine::start(&self.hub, vec![Box::new(connector)]).unwrap());
    }

    /// The nonce of the first effect waiting to go out.
    fn nonce(&self) -> String {
        self.unsent()[0].effect.payload["nonce"].as_str().unwrap().to_owned()
    }
}

impl World {
    fn say(&self, role: Role, op: Op) {
        let actor = ar_tasks::data::actor(&role);
        self.hub.apply(&actor, &TaskAction::new(role, op)).unwrap();
    }

    fn review(&self) -> PullRequest {
        self.hub.read(|read| ar_tasks::data::review(read, self.review)).unwrap().unwrap()
    }

    fn unsent(&self) -> Vec<ar_data::sync::Unsent> {
        self.hub.read(|read| read.unsent("github")).unwrap()
    }

    /// Waits until the outbox has nothing waiting that isn't failed.
    fn drained(&self) -> Vec<ar_data::sync::Unsent> {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let left = self.unsent();
            if left.iter().all(|row| row.failed) || Instant::now() > until {
                return left;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn ops(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("ops")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn asked(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("bodies")).unwrap_or_default()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(engine) = self.engine.take() {
            engine.shutdown();
        }
    }
}

fn comment_op(id: PullRequestId, thread: Option<u64>, text: &str) -> Op {
    Op::ReviewComment { id, thread, text: Some(text.into()), resolve: None, path: None, lines: None, code: None }
}

/// What was asked of GitHub, in order, without the check of who the token is.
fn mutations(ops: &[String]) -> Vec<&str> {
    ops.iter().map(String::as_str).filter(|op| *op != "/user\"").collect()
}

#[test]
fn a_comment_is_sent_with_its_marker_and_the_ids_come_back_and_the_token_never_does() {
    let world = world(&[
        ("FindComment", &["push_find_comment_empty.json"], 200),
        ("AddComment", &["push_add_comment.json"], 200),
    ]);
    world.say(Role::Operator, comment_op(world.review, None, "Looks good"));
    assert_eq!(world.drained().len(), 0);
    assert_eq!(mutations(&world.ops()), ["FindComment", "AddComment"]);
    let asked = world.asked();
    assert!(asked.contains("agent-hub:") && asked.contains("Looks good"));
    let mine = world.review();
    let sent = mine
        .request
        .timeline
        .iter()
        .find_map(|event| match &event.what {
            PullRequestChange::Comment { text, remote, .. } if text == "Looks good" => remote.clone(),
            _ => None,
        })
        .expect("its id is stored");
    assert_eq!(sent.id.as_deref(), Some("IC_new"));
    // The token is on curl's standard input as a header and nowhere else.
    assert!(!world.dir.path().join("ops").to_str().unwrap().contains("ghp_secret"));
}

#[test]
fn a_comment_that_went_out_before_its_answer_was_written_is_found_by_its_marker_and_not_sent_again() {
    let mut world = World::new();
    world.say(Role::Operator, comment_op(world.review, None, "Looks good"));
    let nonce = world.nonce();
    world.start(
        &[("FindComment", &["push_find_comment_marked.json"], 200), ("AddComment", &["push_add_comment.json"], 200)],
        Some(&nonce),
    );
    assert_eq!(world.drained().len(), 0);
    assert_eq!(mutations(&world.ops()), ["FindComment"], "found, not sent again");
    let id = world.review().request.timeline.iter().find_map(|event| match &event.what {
        PullRequestChange::Comment { text, remote, .. } if text == "Looks good" => remote.clone()?.id,
        _ => None,
    });
    assert_eq!(id.as_deref(), Some("IC_sent"));
}

#[test]
fn the_marker_is_what_finds_a_send_that_already_went_out() {
    let seen = |body: &str| ar_tasks::hosted::github_edits::split_marker(body);
    let marked = with_marker("Looks good", "nonce-fixture");
    assert_eq!(seen(&marked), ("Looks good".to_owned(), Some("nonce-fixture".to_owned())));
    assert_eq!(seen(&with_marker("", "n")), (String::new(), Some("n".to_owned())));
    assert_eq!(seen("Nothing hidden"), ("Nothing hidden".to_owned(), None));
    let fixture: serde_json::Value = serde_json::from_str(&fixture("push_find_comment_marked.json")).unwrap();
    let body = fixture["data"]["node"]["comments"]["nodes"][1]["body"].as_str().unwrap();
    assert_eq!(seen(body).1.as_deref(), Some("nonce-fixture"));
}

#[test]
fn a_review_with_a_thread_and_a_reply_is_one_review_and_the_ids_are_stored() {
    let mut world = World::new();
    let answer = Op::Answer {
        id: world.review,
        answer: ReviewAnswer {
            verdict: Verdict::ChangesRequested,
            comment: Some("Needs a test".into()),
            line_comments: vec![ar_tasks::model::LineComment {
                path: "src/lib.rs".into(),
                line: Some(4),
                end_line: None,
                old_side: false,
                start_old_side: None,
                code: None,
                from: None,
                text: "Rename this".into(),
                private: false,
            }],
            replies: vec![ar_tasks::model::ReviewReply {
                thread: 1,
                text: "Agreed, done.".into(),
                resolve: false,
                private: false,
            }],
        },
    };
    world.say(Role::Operator, answer);
    let nonce = world.nonce();
    world.start(
        &[
            ("FindReview", &["push_find_review_empty.json", "push_find_review_sent.json"], 200),
            ("AddReview", &["push_add_review.json"], 200),
            ("AddReply", &["push_add_reply.json"], 200),
            ("Submit", &["push_submit.json"], 200),
        ],
        Some(&nonce),
    );
    assert!(world.drained().is_empty(), "{:?}", world.unsent());
    assert_eq!(mutations(&world.ops()), ["FindReview", "AddReview", "AddReply", "Submit", "FindReview"]);
    let asked = world.asked();
    assert!(asked.contains("REQUEST_CHANGES") && asked.contains("Rename this") && asked.contains("PRRT_first"));
    let mine = world.review();
    let thread = mine.request.threads.iter().find(|thread| thread.id == 2).unwrap();
    assert_eq!(thread.remote.as_ref().and_then(|remote| remote.id.as_deref()), Some("PRRT_new"));
    assert_eq!(thread.comments[0].remote.as_ref().and_then(|remote| remote.id.as_deref()), Some("PRRC_line"));
    let reply = &mine.request.threads[0].comments.last().unwrap();
    assert_eq!(reply.remote.as_ref().and_then(|remote| remote.id.as_deref()), Some("PRRC_reply2"));
    let round = mine.request.timeline.iter().find_map(|event| match &event.what {
        PullRequestChange::Submitted { remote, .. } => remote.clone(),
        _ => None,
    });
    assert_eq!(round.and_then(|round| round.id).as_deref(), Some("PRR_new"));
}

#[test]
fn a_half_sent_review_of_ours_is_deleted_and_sent_again_and_a_submitted_one_is_not_sent_twice() {
    let answer = |world: &World| Op::Answer {
        id: world.review,
        answer: ReviewAnswer {
            verdict: Verdict::ChangesRequested,
            comment: Some("Needs a test".into()),
            line_comments: Vec::new(),
            replies: Vec::new(),
        },
    };
    // A pending review with our marker: a crash before it was submitted.
    let mut half = World::new();
    half.say(Role::Operator, answer(&half));
    let nonce = half.nonce();
    half.start(
        &[
            ("FindReview", &["push_find_review_pending.json", "push_find_review_sent.json"], 200),
            ("DeleteReview", &["push_delete_review.json"], 200),
            ("AddReview", &["push_add_review.json"], 200),
            ("Submit", &["push_submit.json"], 200),
        ],
        Some(&nonce),
    );
    assert_eq!(half.drained().len(), 0);
    assert_eq!(mutations(&half.ops()), ["FindReview", "DeleteReview", "AddReview", "Submit", "FindReview"]);
    drop(half);

    // Submitted already: only looked for.
    let mut sent = World::new();
    sent.say(Role::Operator, answer(&sent));
    let nonce = sent.nonce();
    sent.start(&[("FindReview", &["push_find_review_sent.json"], 200)], Some(&nonce));
    assert_eq!(sent.drained().len(), 0);
    assert_eq!(mutations(&sent.ops()), ["FindReview"]);
    let round = sent.review().request.timeline.iter().find_map(|event| match &event.what {
        PullRequestChange::Submitted { remote, .. } => remote.clone()?.id,
        _ => None,
    });
    assert_eq!(round.as_deref(), Some("PRR_new"));
}

#[test]
fn resolve_and_close_read_the_state_first_and_do_nothing_when_it_already_matches() {
    let world = world(&[
        ("ThreadState", &["push_thread_resolved.json"], 200),
        ("Resolve", &["push_resolve.json"], 200),
        ("PullState", &["push_pull_open.json"], 200),
        ("Close", &["push_close.json"], 200),
    ]);
    world.say(
        Role::Operator,
        Op::ReviewComment {
            id: world.review,
            thread: Some(1),
            text: None,
            resolve: Some(true),
            path: None,
            lines: None,
            code: None,
        },
    );
    world.hub.apply(&Actor::Operator, &GithubEditAction::Close { review: world.review }).unwrap();
    assert_eq!(world.drained().len(), 0);
    assert_eq!(mutations(&world.ops()), ["ThreadState", "PullState", "Close"], "the resolve was already there");
}

#[test]
fn a_merge_squashes_where_the_repository_allows_it_and_falls_back_to_a_merge_commit() {
    for (state, method) in [("push_pull_open.json", "SQUASH"), ("push_pull_open_no_squash.json", "MERGE")] {
        let world = world(&[("PullState", &[state], 200), ("Merge", &["push_merge.json"], 200)]);
        world.hub.apply(&Actor::Operator, &GithubEditAction::Merge { review: world.review }).unwrap();
        assert_eq!(world.drained().len(), 0);
        let asked = world.asked();
        assert!(asked.contains(method), "{method}");
        assert!(asked.contains(&"a".repeat(40)), "expected head");
    }
}

#[test]
fn a_merge_already_there_is_applied_and_a_refusal_shows_githubs_reason() {
    let merged = world(&[("PullState", &["push_pull_merged.json"], 200)]);
    merged.hub.apply(&Actor::Operator, &GithubEditAction::Merge { review: merged.review }).unwrap();
    assert_eq!(merged.drained().len(), 0);
    assert_eq!(mutations(&merged.ops()), ["PullState"]);
    drop(merged);

    let refused = world(&[("PullState", &["push_pull_open.json"], 200), ("Merge", &["push_merge_refused.json"], 200)]);
    refused.hub.apply(&Actor::Operator, &GithubEditAction::Merge { review: refused.review }).unwrap();
    let left = refused.drained();
    assert_eq!(left.len(), 1);
    assert!(left[0].failed);
    assert_eq!(left[0].error.as_deref(), Some("Base branch policy prohibits the merge."));
    // Nothing was applied here: the pull request is as it was.
    assert!(refused.review().is_open());
}

#[test]
fn what_github_refuses_is_shown_as_it_said_it_and_a_rate_limit_waits() {
    let forbidden = world(&[("FindComment", &["push_forbidden.json"], 200)]);
    forbidden.say(Role::Operator, comment_op(forbidden.review, None, "Hello"));
    let left = forbidden.drained();
    assert_eq!(left[0].error.as_deref(), Some("Needs write access to pull requests"));
    drop(forbidden);

    let own = world(&[
        ("FindReview", &["push_find_review_empty.json"], 200),
        ("AddReview", &["push_add_review.json"], 200),
        ("Submit", &["push_own_review.json"], 200),
        ("DeleteReview", &["push_delete_review.json"], 200),
    ]);
    own.say(
        Role::Operator,
        Op::Answer {
            id: own.review,
            answer: ReviewAnswer {
                verdict: Verdict::Approved,
                comment: None,
                line_comments: Vec::new(),
                replies: Vec::new(),
            },
        },
    );
    let left = own.drained();
    assert_eq!(left[0].error.as_deref(), Some("Can not approve your own pull request"));
    assert!(own.ops().contains(&"DeleteReview".to_owned()), "nothing is left half sent");
    // It stays here, as the review shows it.
    assert!(own.review().is_open());
    drop(own);

    let limited = world(&[("FindComment", &["push_rate_limited.json"], 200)]);
    limited.say(Role::Operator, comment_op(limited.review, None, "Hello"));
    std::thread::sleep(Duration::from_millis(500));
    let left = limited.unsent();
    assert_eq!(left.len(), 1);
    assert!(!left[0].failed, "waiting to try again, not refused");
}

#[test]
fn a_refusal_of_the_token_needs_sign_in_and_is_not_a_failure_of_the_change() {
    let world = world(&[("FindComment", &["bad_credentials.json"], 401)]);
    world.say(Role::Operator, comment_op(world.review, None, "Hello"));
    std::thread::sleep(Duration::from_millis(500));
    let left = world.unsent();
    assert_eq!(left.len(), 1);
    assert!(!left[0].failed, "it waits for a token that works");
}

impl World {
    /// Pulls the pull request again with `edit` made to what GitHub has.
    fn pull_with(&self, edit: impl FnOnce(&mut PulledPullRequest)) {
        let mut review = pulled();
        review.updated = 9;
        edit(&mut review);
        let page = PulledPullRequests {
            repo: PathBuf::from("/demo"),
            scope: "fixture/demo".into(),
            selection: PullRequests::InvolvingMe,
            viewer: viewer(),
            people: Vec::new(),
            reviews: vec![review],
            missing: Vec::new(),
            backfill: false,
            asked_at: 10,
        };
        self.hub.apply(&connector_actor(), &HostedAction::StoreReviews(Box::new(page))).unwrap();
    }
}

#[test]
fn a_new_title_and_description_are_sent_as_one_update_each_and_a_refusal_shows_githubs_reason() {
    let sent = world(&[("UpdatePull", &["push_update_pull.json"], 200)]);
    let op = Op::EditReview { id: sent.review, title: Some("A clearer title".into()), summary: Some("The why".into()) };
    sent.say(Role::Operator, op);
    assert_eq!(sent.drained().len(), 0);
    assert_eq!(mutations(&sent.ops()), ["UpdatePull", "UpdatePull"]);
    let asked = sent.asked();
    assert!(asked.contains("A clearer title") && asked.contains("The why") && asked.contains("PR_demo_17"));
    drop(sent);

    let refused = world(&[("UpdatePull", &["push_edit_refused.json", "push_update_pull.json"], 200)]);
    refused.say(Role::Operator, Op::EditReview { id: refused.review, title: Some("Fine".into()), summary: None });
    let left = refused.drained();
    assert_eq!((left.len(), left[0].failed), (1, true));
    assert_eq!(left[0].error.as_deref(), Some("Title can't be blank"));
    // What was written stays here, and retrying sends it.
    assert_eq!(refused.review().title, "Fine");
    refused.hub.apply(&Actor::Operator, &GithubEditAction::Retry { id: left[0].effect.id.clone() }).unwrap();
    assert_eq!(refused.drained().len(), 0);
    assert_eq!(mutations(&refused.ops()), ["UpdatePull", "UpdatePull"]);
}

#[test]
fn the_operators_comments_are_rewritten_and_deleted_on_github_by_their_kind() {
    let mut world = World::new();
    world.pull_with(|review| {
        review.comments.push(comment("IC_mine", "583231", 11, "Looks good"));
        review.threads[0].comments.push(comment("PRRC_mine", "583231", 12, "Because of the docs"));
        review.rounds.push(PulledRound {
            remote: RemoteId { id: Some("PRR_mine".into()), url: None },
            by: Some("583231".into()),
            at: 13,
            verdict: Verdict::ChangesRequested,
            body: "Needs work".into(),
            edited: None,
        });
    });
    world.start(
        &[
            ("UpdateIssueComment", &["push_update_issue_comment.json"], 200),
            ("UpdateReviewComment", &["push_update_review_comment.json"], 200),
            ("RewriteReviewNote", &["push_update_review_note.json"], 200),
            ("RemoveReviewComment", &["push_delete_review_comment_gone.json"], 200),
        ],
        None,
    );
    let id = world.review;
    let edit = |comment: &str, text: Option<&str>| Op::EditReviewComment {
        id,
        comment: comment.parse().unwrap(),
        text: text.map(str::to_owned),
    };
    world.say(Role::Operator, edit("c11", Some("Looks great")));
    world.say(Role::Operator, edit("t1.1", Some("Because of the readme")));
    world.say(Role::Operator, edit("a13", Some("Needs a little work")));
    // Deleting a comment GitHub no longer has is as good as deleted.
    world.say(Role::Operator, edit("t1.1", None));
    assert_eq!(world.drained().len(), 0);
    let ops = world.ops();
    assert_eq!(
        mutations(&ops),
        ["UpdateIssueComment", "UpdateReviewComment", "RewriteReviewNote", "RemoveReviewComment"]
    );
    let asked = world.asked();
    for text in ["Looks great", "Because of the readme", "Needs a little work", "PRR_mine"] {
        assert!(asked.contains(text), "{text}");
    }
    // The note of a submitted review is emptied, not deleted: a deleted note is an edit.
    world.say(Role::Operator, edit("a13", None));
    assert_eq!(world.drained().len(), 0);
    assert_eq!(world.ops().last().map(String::as_str), Some("RewriteReviewNote"));
}

#[test]
fn a_stored_pull_request_waiting_on_its_author_is_read_again_and_a_re_request_corrects_it() {
    let mut world = World::new();
    // Stored as it was before a re-request was told apart from a standing request for changes.
    let mut stale = pulled();
    stale.id = "PR_demo_19".into();
    stale.number = 19;
    stale.reviewers = Vec::new();
    stale.changes_requested = true;
    stale.threads = Vec::new();
    let page = PulledPullRequests {
        repo: "/demo".into(),
        scope: "fixture/demo".into(),
        selection: PullRequests::InvolvingMe,
        viewer: viewer(),
        people: Vec::new(),
        reviews: vec![stale],
        missing: Vec::new(),
        backfill: false,
        asked_at: 3,
    };
    world.hub.apply(&connector_actor(), &HostedAction::StoreReviews(Box::new(page))).unwrap();
    let id = world
        .hub
        .read(|read| Ok(read.all::<PullRequest>()?.into_iter().find(|review| review.key() == "demo#19").unwrap().id))
        .unwrap();
    world.review = id;
    assert!(!world.review().awaits_operator());
    let repo = world.dir.path().join("demo");
    for args in [&["init", "-q"][..], &["remote", "add", "origin", "https://github.com/fixture/demo.git"]] {
        std::fs::create_dir_all(&repo).unwrap();
        assert!(Command::new("git").args(args).current_dir(&repo).status().unwrap().success());
    }
    world.repos = vec![repo];
    // The list shows nothing changed, so only the one-time re-read gets it.
    world.start(
        &[
            ("/pulls?", &["pulls_empty.json"], 200),
            ("/repos/fixture/demo", &["user.json"], 200),
            ("PullRequest", &["pull_19_rerequested.json"], 200),
        ],
        None,
    );
    let until = Instant::now() + Duration::from_secs(20);
    while !world.review().awaits_operator() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(world.review().awaits_operator(), "{:?}", world.ops());
}

// ---- the files a text embeds ----

const HOSTED: &str = "https://github.com/user-attachments/assets/11111111-2222-3333-4444-555555555555";
const SHOT: &str = "![shot](files/ab12/shot.png)";

/// What `fake_curl` answers to requests holding a word: the fixtures, and the status.
type Answer = (&'static str, &'static [&'static str], u16);

const REPO: Answer = ("/repos/fixture/demo\"", &["push_upload_repo.json"], 200);
const UPLOAD: Answer = ("uploads.github.com", &["push_upload.json"], 201);
const FIND: Answer = ("FindComment", &["push_find_comment_empty.json"], 200);
const ADD: Answer = ("AddComment", &["push_add_comment.json"], 200);

impl World {
    fn files(&self) -> FileStore {
        FileStore::new(self.dir.path().join("tasks"))
    }

    /// Keeps a file with the pull request's texts, as adding it to a box does.
    fn keep(&self, name: &str, bytes: &[u8]) {
        let dir = self.files().review_home(&self.review()).join("files/ab12");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), bytes).unwrap();
    }

    fn comments(&self) -> Vec<String> {
        let review = self.review();
        let texts = review.request.timeline.iter().filter_map(|event| match &event.what {
            PullRequestChange::Comment { text, .. } => Some(text.clone()),
            _ => None,
        });
        texts.collect()
    }

    fn uploads(&self) -> usize {
        self.ops().iter().filter(|op| *op == "uploads.github.com").count()
    }

    fn retry(&self, id: &str) {
        self.hub.apply(&Actor::Operator, &GithubEditAction::Retry { id: id.into() }).unwrap();
    }
}

/// A world with `shot.png` kept and `text` written as a comment before anything is sent.
fn commented(text: &str, answers: &[(&str, &[&str], u16)]) -> World {
    let mut world = World::new();
    world.keep("shot.png", b"png");
    world.say(Role::Operator, comment_op(world.review, None, text));
    world.start(answers, None);
    world
}

#[test]
fn an_embedded_image_is_uploaded_and_linked_by_its_address_here_and_there() {
    let world = commented(&format!("See\n\n{SHOT}"), &[REPO, UPLOAD, FIND, ADD]);
    assert_eq!(world.drained().len(), 0);
    assert_eq!(world.uploads(), 1);
    assert_eq!(world.comments(), [format!("See\n\n![shot]({HOSTED})")]);
    let asked = world.asked();
    assert!(asked.contains(HOSTED) && !asked.contains("](files/"), "no local path goes out: {asked}");
    let hosted = world.hub.read(HostedFiles::read).unwrap();
    let local = hosted.path(HOSTED, &world.files()).unwrap();
    assert_eq!(std::fs::read(local).unwrap(), b"png");
    // The token goes to GitHub's own addresses only.
    for request in asked.split("url = \"").skip(1) {
        assert!(
            request.starts_with("https://api.github.com/") || request.starts_with("https://uploads.github.com/"),
            "{request}"
        );
    }

    // Reading it back is neither an edit of someone else's nor a second comment.
    let history = world.review().request.timeline.len();
    world.pull_with(|review| {
        review.comments = vec![comment("IC_new", "583231", 6, &format!("See\n\n![shot]({HOSTED})"))];
    });
    assert_eq!(world.comments(), [format!("See\n\n![shot]({HOSTED})")]);
    assert_eq!(world.review().request.timeline.len(), history);
}

#[test]
fn of_a_round_with_a_public_and_a_private_image_only_the_public_one_is_uploaded() {
    let mut world = World::new();
    world.keep("shot.png", b"png");
    world.keep("secret.png", b"png");
    let line = |text: &str, private| ar_tasks::model::LineComment {
        private,
        ..ar_tasks::model::LineComment::on("src/lib.rs".into(), Some(LineRange::one(false, 4)), text.into(), None)
    };
    let secret = "Plumage ![secret](files/ab12/secret.png)";
    let answer = ReviewAnswer {
        verdict: Verdict::ChangesRequested,
        comment: None,
        line_comments: vec![line(SHOT, false), line(secret, true)],
        replies: vec![ar_tasks::model::ReviewReply { thread: 1, text: secret.into(), resolve: false, private: true }],
    };
    world.say(Role::Operator, Op::Answer { id: world.review, answer });
    world.say(Role::Operator, Op::Private(Box::new(comment_op(world.review, None, secret))));
    let nonce = world.nonce();
    world.start(
        &[
            REPO,
            UPLOAD,
            ("FindReview", &["push_find_review_empty.json", "push_find_review_sent.json"], 200),
            ("AddReview", &["push_add_review.json"], 200),
            ("Submit", &["push_submit.json"], 200),
        ],
        Some(&nonce),
    );
    assert!(world.drained().is_empty(), "{:?}", world.unsent());
    assert_eq!(world.uploads(), 1);
    let asked = world.asked();
    assert!(asked.contains(HOSTED) && !asked.contains("Plumage") && !asked.contains("secret.png"), "{asked}");
}

#[test]
fn a_file_already_uploaded_is_not_uploaded_again_when_the_send_is_retried() {
    let forbidden = ("FindComment", &["push_forbidden.json", "push_find_comment_empty.json"][..], 200);
    let world = commented(SHOT, &[REPO, UPLOAD, forbidden, ADD]);
    let left = world.drained();
    assert_eq!(left[0].error.as_deref(), Some("Needs write access to pull requests"));
    world.retry(&left[0].effect.id);
    assert_eq!(world.drained().len(), 0);
    assert_eq!(world.uploads(), 1);
}

#[test]
fn a_file_that_cant_be_uploaded_keeps_the_text_unsent_with_the_reason() {
    let read_only = ("/repos/fixture/demo\"", &["push_upload_repo_read_only.json"][..], 200);
    let refused = ("uploads.github.com", &["push_upload_refused.json"][..], 422);
    let gone = ("uploads.github.com", &["not_found.json"][..], 404);
    let cases: [(&str, &[u8], &[Answer], &str); 5] = [
        (SHOT, b"png", &[read_only, UPLOAD, ADD], "Needs write access to fixture/demo to attach files"),
        (SHOT, b"png", &[REPO, gone, ADD], "Needs write access to fixture/demo to attach files"),
        (SHOT, b"png", &[REPO, refused, ADD], "GitHub refused shot.png: Validation Failed"),
        (SHOT, b"", &[REPO, UPLOAD, ADD], "shot.png is empty"),
        ("[notes](files/ab12/notes.txt)", b"", &[REPO, UPLOAD, ADD], "notes.txt is empty"),
    ];
    for (text, bytes, answers, why) in cases {
        let mut world = World::new();
        world.keep("shot.png", bytes);
        world.keep("notes.txt", bytes);
        world.say(Role::Operator, comment_op(world.review, None, text));
        world.start(answers, None);
        let left = world.drained();
        assert_eq!((left[0].failed, left[0].error.as_deref()), (true, Some(why)));
        assert!(!world.ops().contains(&"AddComment".to_owned()), "{why}");
        assert_eq!(world.comments(), [text], "it stays here as written");
    }

    let typed = commented("[notes](files/ab12/notes.txt)", &[REPO, UPLOAD, ADD]);
    typed.keep("notes.txt", b"text");
    let world = typed;
    world.drained();
    assert_eq!(world.uploads(), 0);
}

#[test]
fn a_path_only_written_in_a_text_is_neither_uploaded_nor_sent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.png");
    std::fs::write(&path, b"png").unwrap();
    let world = commented(&format!("![s]({})", path.display()), &[REPO, UPLOAD, FIND, ADD]);
    let left = world.drained();
    assert!(left[0].failed);
    assert!(left[0].error.as_deref().unwrap().ends_with("attach it to the text to send it"));
    assert_eq!(mutations(&world.ops()), Vec::<&str>::new());
}

#[test]
fn a_rate_limited_upload_waits() {
    let limited = ("uploads.github.com", &["push_upload_refused.json"][..], 429);
    let world = commented(SHOT, &[REPO, limited, FIND, ADD]);
    std::thread::sleep(Duration::from_millis(500));
    let left = world.unsent();
    assert_eq!((left.len(), left[0].failed), (1, false));
    assert!(!world.ops().contains(&"AddComment".to_owned()));
}

#[test]
fn a_later_edit_holding_the_file_is_relinked_too_and_a_pull_keeps_it_while_it_waits() {
    let mut world = World::new();
    world.keep("shot.png", b"png");
    let edit = |summary: String| Op::EditReview { id: world.review, title: None, summary: Some(summary) };
    world.say(Role::Operator, edit(format!("First {SHOT}")));
    world.say(Role::Operator, edit(format!("Second {SHOT}")));
    let update = ("UpdatePull", &["push_update_pull.json", "push_edit_refused.json"][..], 200);
    world.start(&[REPO, UPLOAD, update], None);
    let left = world.drained();
    assert_eq!((left.len(), left[0].failed), (1, true));
    let second = format!("Second ![shot]({HOSTED})");
    assert_eq!(left[0].effect.payload["text"], second.as_str());
    // GitHub still has the first: the one waiting here stands over it.
    world.pull_with(|review| review.body = format!("First ![shot]({HOSTED})"));
    assert_eq!(world.review().request.summary, second);
    assert_eq!(world.uploads(), 1);
}

#[test]
fn a_later_pass_stops_at_the_first_page_with_nothing_new() {
    let mut world = World::new();
    world.pull_with(|review| review.open = false);
    let repo = world.dir.path().join("demo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [&["init", "-q"][..], &["remote", "add", "origin", "https://github.com/fixture/demo.git"]] {
        assert!(Command::new("git").args(args).current_dir(&repo).status().unwrap().success());
    }
    world.repos = vec![repo];
    // Two pages of closed pull requests nobody follows, so none is read.
    let asked = world.dir.path().join("asked");
    let row = |number: u64, day: u32| {
        format!(
            r#"{{"number":{number},"updated_at":"2026-01-{day:02}T00:00:00Z","state":"closed","head":{{"sha":"a","ref":"h"}},"base":{{"sha":"b","ref":"main"}}}}"#
        )
    };
    let script = format!(
        "#!/bin/sh\ninput=$(cat)\ncase \"$input\" in\n\
         *'&page=1\"'*) echo 1 >> '{asked}'; printf '[%s,%s]\\nheaders:{{\"link\":[\"<u>; rel=\\\\\"next\\\\\"\"]}}\\n200' '{}' '{}';;\n\
         *'&page=2\"'*) echo 2 >> '{asked}'; printf '[%s]\\n200' '{}';;\n\
         *graphql*) printf '{{\"data\":{{\"nodes\":[{{\"id\":\"PR_demo_17\"}}]}}}}\\n200';;\n\
         */user*) cat '{}'; printf '\\n200';;\n\
         *) cat '{}'; printf '\\n200';;\nesac\n",
        row(3, 3),
        row(2, 2),
        row(1, 1),
        world.dir.path().join("user.json").display(),
        world.dir.path().join("repo.json").display(),
        asked = asked.display(),
    );
    std::fs::write(world.dir.path().join("user.json"), fixture("user.json")).unwrap();
    std::fs::write(world.dir.path().join("repo.json"), fixture("push_upload_repo.json")).unwrap();
    let program = world.dir.path().join("curl");
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let repos = world.repos.clone();
    let sources = Sources {
        saved: Arc::new(|| Some("ghp_secret".into())),
        cli_allowed: Arc::new(|| true),
        cli: Arc::new(|| None),
        repos: Arc::new(move || repos.clone()),
    };
    let connector = GithubConnector::new(sources).with_http(Http::with_curl(program)).with_files(world.files());
    let connector = GithubConnector { pacer: Pacer::new(Duration::ZERO), ..connector };
    world.engine = Some(Engine::start(&world.hub, vec![Box::new(connector)]).unwrap());
    let pages = || std::fs::read_to_string(&asked).unwrap_or_default().split_whitespace().collect::<String>();
    let wait_for = |wanted: &str| {
        let until = Instant::now() + Duration::from_secs(20);
        while pages() != wanted && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(pages(), wanted);
    };
    wait_for("12");
    world.hub.apply(&Actor::Operator, &ConnectionAction::SyncNow { host: Host::Github }).unwrap();
    wait_for("121");
}

const FIND_NONE: Answer = ("FindPull", &["push_find_pull_none.json"], 200);
const CREATED: Answer = ("CreatePull", &["push_create_pull.json"], 200);

impl World {
    /// A local pull request of `work` into `main` with a comment on a line, its branch pushed: what's
    /// left is to make it on GitHub.
    fn to_publish(summary: &str) -> Self {
        use ar_repo::push::{Hunk, Span};
        use ar_tasks::hosted::publish::{self, BranchPush, Draft, Going, PublishAction};

        let mut world = Self::new();
        // A folder the connector finds the repository of, as it checks it again.
        let repo = world.dir.path().join("demo");
        for args in [&["init", "-q"][..], &["remote", "add", "origin", "https://github.com/fixture/demo.git"]] {
            std::fs::create_dir_all(&repo).unwrap();
            assert!(Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap().success());
        }
        world.repos = vec![repo.clone()];
        let verified = ConnectionAction::Verified {
            host: Host::Github,
            viewer: Account { id: "583231".into(), login: Some("ada".into()), url: None },
            teams: Vec::new(),
            repos: vec![HostedRepo { name: "fixture/demo".into(), path: repo.clone(), reachable: true, push: None }],
            from_cli: false,
        };
        world.hub.apply(&connector_actor(), &verified).unwrap();
        let review = NewPullRequest {
            title: "A local change".into(),
            repo: Some(repo.clone()),
            thread: Some(ThreadRef { repo: "/demo".into(), id: "chat".into() }),
            request: ReviewRequest {
                summary: summary.into(),
                snapshot: Some(PullRequestSnapshot {
                    base: "b".repeat(40),
                    head: "a".repeat(40),
                    branch: Some("work".into()),
                    base_branch: Some("main".into()),
                    files: Vec::new(),
                    commits: Vec::new(),
                    at: 1,
                }),
                ..ReviewRequest::default()
            },
            ..NewPullRequest::default()
        };
        let action = TaskAction::new(Role::Operator, Op::RequestReview { review, texts: BTreeMap::new() });
        world.hub.apply(&Actor::Operator, &action).unwrap();
        world.review = action.take().unwrap().0.review.unwrap();
        let line = Some(LineRange::one(false, 4));
        let on_line = Op::ReviewComment {
            id: world.review,
            thread: None,
            text: Some("Rename this".into()),
            resolve: None,
            path: Some("src/lib.rs".into()),
            lines: line,
            code: None,
        };
        world.say(Role::Operator, on_line);
        let push = BranchPush {
            target: Draft { review: world.review, scope: "fixture/demo".into() },
            nonce: NONCE.into(),
            repo,
            branch: "work".into(),
            base: "main".into(),
            merge_base: "b".repeat(40),
            head: "a".repeat(40),
            threads: vec![Going { n: 1, comments: 1, lines: line }],
        };
        let span = Span { start: 1, len: 9 };
        let hunks = BTreeMap::from([("src/lib.rs".into(), vec![Hunk { old: span, new: span }])]);
        let pusher = Actor::Connector { name: publish::GIT_PUSH.into() };
        world.hub.apply(&pusher, &PublishAction::Pushed { push, hunks }).unwrap();
        world
    }

    fn local(&self) -> bool {
        self.review().remote.is_none()
    }
}

#[test]
fn a_local_pull_request_is_made_there_with_its_marker_and_then_its_threads_go() {
    let mut world = World::to_publish("Adds a line.");
    let review = ("AddReview", &["push_rate_limited.json"][..], 200);
    world.start(&[REPO, FIND_NONE, CREATED, ("FindReview", &["push_find_review_empty.json"], 200), review], None);
    let until = Instant::now() + Duration::from_secs(20);
    while !world.ops().iter().any(|op| op == "AddReview") && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    let sent = ["FindPull", "CreatePull", "FindReview", "AddReview"];
    let ops = world.ops();
    assert_eq!(ops.iter().filter(|op| sent.contains(&op.as_str())).collect::<Vec<_>>(), sent);
    let asked = world.asked();
    for said in [r#"\"baseRefName\":\"main\""#, r#"\"headRefName\":\"work\""#, r#"\"repositoryId\":\"R_demo\""#] {
        assert!(asked.contains(said), "{said}");
    }
    assert!(asked.contains("agent-hub:nonce-fixture") && asked.contains("Rename this"));
    let mine = world.review();
    assert_eq!((mine.key().as_str(), mine.request.summary.as_str()), ("demo#18", "Adds a line."));
    assert_eq!(mine.remote.unwrap().id.as_deref(), Some("PR_demo_18"));
}

#[test]
fn one_made_by_a_send_whose_answer_was_lost_is_found_and_never_made_twice() {
    let mut world = World::to_publish("Adds a line.");
    world.start(&[REPO, ("FindPull", &["push_find_pull_marked.json"], 200), CREATED], None);
    let until = Instant::now() + Duration::from_secs(20);
    while world.local() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(world.review().key(), "demo#18");
    assert!(!world.ops().iter().any(|op| op == "CreatePull"));
}

#[test]
fn someone_elses_of_the_branch_or_a_refusal_leaves_it_local() {
    let other: Answer = ("FindPull", &["push_find_pull_other.json"], 200);
    let refused: Answer = ("CreatePull", &["push_create_pull_refused.json"], 200);
    for (answers, why) in [
        (vec![REPO, other], "#12 is already open for work"),
        (vec![REPO, FIND_NONE, refused], "No commits between main and work"),
    ] {
        let mut world = World::to_publish("Adds a line.");
        let before = world.review();
        world.start(&answers, None);
        let left = world.drained();
        assert_eq!(left.iter().map(|row| row.error.as_deref()).collect::<Vec<_>>(), [Some(why)]);
        assert_eq!(world.review(), before);
    }
}

#[test]
fn an_image_in_the_summary_goes_up_before_the_pull_request_is_made() {
    let mut world = World::to_publish("Look: ![shot.png](<files/ab12/shot.png>)");
    world.keep("shot.png", b"png");
    world.start(&[REPO, UPLOAD, FIND_NONE, ("CreatePull", &["push_create_pull_refused.json"], 200)], None);
    world.drained();
    let asked = world.asked();
    let sent = asked.rsplit("CreatePull").next().unwrap();
    assert!(sent.contains("user-attachments/assets/11111111") && !sent.contains("files/ab12"), "{sent}");
}
