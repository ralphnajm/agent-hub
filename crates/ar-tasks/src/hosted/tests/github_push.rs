//! What reviewing a pull request from GitHub queues for it, and how a pull treats what hasn't
//! gone out yet.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ar_data::{Actor as DataActor, Hub};
use serde_json::json;

use super::super::PulledPerson;
use super::super::github_edits::{self, GITHUB, GithubEditAction};
use super::super::pull_requests::{
    PulledCheck, PulledPullRequest, PulledPullRequestComment, PulledPullRequests, PulledRound, PulledThread,
};
use crate::connection::{ConnectionAction, HostedRepo, PullRequests};
use crate::model::{MergeCommit, PullRequestChange, ReviewAnswer, Verdict};
use crate::pull_request::{PullRequestChecks, PullRequestId};
use crate::pull_request_checks::{CheckRun, CheckSource, CheckState};
use crate::{Account, HostedAction, Op, PullRequest, RemoteId, Role, Status, TaskAction};

pub(super) fn connector() -> DataActor {
    DataActor::Connector { name: GITHUB.into() }
}

fn viewer() -> PulledPerson {
    PulledPerson {
        active: true,
        app: false,
        github: None,
        id: "ada".into(),
        name: "Ada".into(),
        login: Some("ada".into()),
        email: None,
        avatar: None,
        url: None,
    }
}

pub(super) fn comment(id: &str, by: &str, at: i64, body: &str) -> PulledPullRequestComment {
    PulledPullRequestComment {
        remote: RemoteId { id: Some(id.into()), url: None },
        by: Some(by.into()),
        at,
        body: body.into(),
        edited: None,
        round: None,
    }
}

pub(super) fn pulled() -> PulledPullRequest {
    PulledPullRequest {
        id: "PR_1".into(),
        number: 17,
        url: "https://github.com/o/demo/pull/17".into(),
        title: "A change".into(),
        body: String::new(),
        author: Some("grace".into()),
        reviewers: vec!["ada".into()],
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
        threads: vec![PulledThread {
            id: "PRRT_1".into(),
            path: "README.md".into(),
            line: Some(3),
            end_line: None,
            old_side: false,
            start_old_side: None,
            resolved: false,
            outdated: false,
            comments: vec![comment("PRRC_1", "grace", 5, "Why this?")],
        }],
        comments: Vec::new(),
    }
}

pub(super) fn store(hub: &Hub, review: PulledPullRequest, asked_at: i64) {
    let page = PulledPullRequests {
        repo: PathBuf::from("/demo"),
        scope: "o/demo".into(),
        selection: PullRequests::InvolvingMe,
        viewer: viewer(),
        people: Vec::new(),
        reviews: vec![review],
        missing: Vec::new(),
        backfill: false,
        asked_at,
    };
    hub.apply(&connector(), &HostedAction::StoreReviews(Box::new(page))).unwrap();
}

fn world() -> (Hub, PullRequestId) {
    let hub = Hub::in_memory().unwrap();
    let id = connected(&hub);
    (hub, id)
}

/// GitHub connected in `hub`, with one pull request there.
pub(super) fn connected(hub: &Hub) -> PullRequestId {
    verified(hub, None);
    store(hub, pulled(), 3);
    hub.read(|read| Ok(read.all::<PullRequest>()?[0].id)).unwrap()
}

/// GitHub connected in `hub`, for the repo in `/demo`; `push` is whether the account can write there.
pub(super) fn verified(hub: &Hub, push: Option<bool>) {
    hub.apply(
        &connector(),
        &ConnectionAction::Verified {
            host: crate::Host::Github,
            viewer: Account { id: "ada".into(), login: Some("ada".into()), url: None },
            teams: Vec::new(),
            repos: vec![HostedRepo { name: "o/demo".into(), path: PathBuf::from("/demo"), reachable: true, push }],
            from_cli: false,
        },
    )
    .unwrap();
}

pub(super) fn review(hub: &Hub, id: PullRequestId) -> PullRequest {
    hub.read(|read| crate::data::review(read, id)).unwrap().unwrap()
}

pub(super) fn say(hub: &Hub, role: Role, op: Op) -> Result<ar_data::Applied, ar_data::Error> {
    let actor = crate::data::actor(&role);
    hub.apply(&actor, &TaskAction::new(role, op))
}

pub(super) fn comment_op(id: PullRequestId, thread: Option<u64>, text: &str) -> Op {
    Op::ReviewComment { id, thread, text: Some(text.into()), resolve: None, path: None, lines: None, code: None }
}

pub(super) fn resolve_op(id: PullRequestId, thread: u64, resolve: bool) -> Op {
    Op::ReviewComment {
        id,
        thread: Some(thread),
        text: None,
        resolve: Some(resolve),
        path: None,
        lines: None,
        code: None,
    }
}

pub(super) fn unsent(hub: &Hub) -> Vec<(String, serde_json::Value)> {
    hub.read(|read| Ok(read.unsent(GITHUB)?.into_iter().map(|row| (row.effect.kind, row.effect.payload)).collect()))
        .unwrap()
}

pub(super) fn bot() -> Role {
    Role::Bot { id: "hubie".into() }
}

#[test]
fn the_operators_words_on_a_pull_request_are_queued_and_a_bots_stay_here_unless_posted_for_them() {
    let (hub, id) = world();
    let say = |role: Role, op: Op| say(&hub, role, op);

    say(Role::Operator, comment_op(id, None, "Looks good overall")).unwrap();
    say(Role::Operator, comment_op(id, Some(1), "Because of the docs")).unwrap();
    let kinds: Vec<_> = unsent(&hub).into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, ["pr.comment", "pr.thread.reply"]);
    assert!(unsent(&hub)[0].1["nonce"].as_str().is_some_and(|nonce| nonce.len() >= 32));

    // A bot's own words stay here, on the review, and nothing is queued for them.
    let before = unsent(&hub).len();
    say(bot(), comment_op(id, None, "My note")).unwrap();
    say(bot(), comment_op(id, Some(1), "My reply")).unwrap();
    assert_eq!(unsent(&hub).len(), before);
    assert!(review(&hub, id).request.threads[0].comments.iter().any(|c| c.text == "My reply"));

    // Asked for, they go, as the operator's.
    say(bot(), Op::ForOperator(Box::new(comment_op(id, None, "Post this")))).unwrap();
    let rows = unsent(&hub);
    assert_eq!(rows.len(), before + 1);
    assert_eq!(rows.last().unwrap().1["body"], "Post this");
}

#[test]
fn a_resolve_goes_to_github_and_a_bots_resolve_is_refused_unless_posted_for_the_operator() {
    let (hub, id) = world();
    assert!(say(&hub, bot(), resolve_op(id, 1, true)).is_err(), "it would be undone by the next pull");
    assert!(!review(&hub, id).request.threads[0].resolved);
    say(&hub, Role::Operator, resolve_op(id, 1, true)).unwrap();
    assert!(review(&hub, id).request.threads[0].resolved);
    let rows = unsent(&hub);
    assert_eq!(rows[0].0, "pr.thread.resolve");
    // A reply opens it again, which goes as well.
    say(&hub, Role::Operator, comment_op(id, Some(1), "Reopening")).unwrap();
    assert!(!review(&hub, id).request.threads[0].resolved);
    let kinds: Vec<_> = unsent(&hub).into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, ["pr.thread.resolve", "pr.thread.reply", "pr.thread.unresolve"]);
    say(&hub, bot(), Op::ForOperator(Box::new(resolve_op(id, 1, true)))).unwrap();
    assert_eq!(unsent(&hub).len(), 4);
}

#[test]
fn a_verdict_is_one_review_and_approving_leaves_the_pull_request_open() {
    let (hub, id) = world();
    let answer = |verdict: Verdict| Op::Answer {
        id,
        answer: ReviewAnswer {
            verdict,
            comment: Some("Thanks".into()),
            line_comments: Vec::new(),
            replies: Vec::new(),
        },
    };
    say(&hub, Role::Operator, answer(Verdict::Approved)).unwrap();
    let mine = review(&hub, id);
    assert!(mine.is_open(), "approved isn't merged");
    assert!(mine.request.answer.is_none());
    let rows = unsent(&hub);
    assert_eq!((rows[0].0.as_str(), rows[0].1["event"].as_str()), ("pr.review", Some("APPROVE")));
    assert_eq!(rows[0].1["body"], "Thanks");
    // Merging and closing are what the buttons do, never a verdict.
    for verdict in [Verdict::Merge, Verdict::Closed] {
        assert!(say(&hub, Role::Operator, answer(verdict)).is_err());
    }
    // A bot's verdict stays here; posted for the operator it goes as one review.
    say(&hub, bot(), answer(Verdict::ChangesRequested)).unwrap();
    assert_eq!(unsent(&hub).len(), 1);
    say(&hub, bot(), Op::ForOperator(Box::new(answer(Verdict::ChangesRequested)))).unwrap();
    assert_eq!(unsent(&hub)[1].1["event"], "REQUEST_CHANGES");
}

#[test]
fn an_approval_stands_at_once_and_a_pull_read_before_it_doesnt_undo_it() {
    let (hub, id) = world();
    let me = crate::Actor::Operator;
    let approve = || Op::Answer {
        id,
        answer: ReviewAnswer {
            verdict: Verdict::Approved,
            comment: None,
            line_comments: Vec::new(),
            replies: Vec::new(),
        },
    };
    assert!(review(&hub, id).awaits(&crate::Party::operator()), "asked for a review");
    say(&hub, Role::Operator, approve()).unwrap();
    let mine = review(&hub, id);
    assert!(mine.approved_by(&me), "before GitHub confirms it");
    let at = mine.request.timeline.last().unwrap().at;
    // GitHub still asks for the review: it's read before the approval arrives there.
    let asking = |updated| PulledPullRequest { updated, ..pulled() };
    store(&hub, asking(3), at - 5);
    assert!(review(&hub, id).approved_by(&me));
    store(&hub, asking(4), at + 5);
    assert!(review(&hub, id).approved_by(&me), "it hasn't gone out yet");
    // Given up, it's no approval any more.
    let effect = hub.read(|read| Ok(read.unsent(GITHUB)?[0].effect.id.clone())).unwrap();
    hub.apply(&DataActor::Operator, &GithubEditAction::Discard { id: effect }).unwrap();
    assert!(!review(&hub, id).approved_by(&me));
    assert!(review(&hub, id).awaits(&crate::Party::operator()));
    // Asked again after an approval went out, the operator can approve again.
    say(&hub, Role::Operator, approve()).unwrap();
    let row = hub.read(|read| Ok(read.unsent(GITHUB)?[0].effect.clone())).unwrap();
    let push = serde_json::from_value(row.payload).unwrap();
    let round = RemoteId { id: Some("PRR_1".into()), url: None };
    let sent = GithubEditAction::ReviewSent { push, round, threads: Vec::new(), replies: Vec::new() };
    hub.apply(&connector(), &sent).unwrap();
    assert!(review(&hub, id).approved_by(&me));
}

#[test]
fn merge_and_close_are_the_operators_and_queue_one_effect() {
    let (hub, id) = world();
    for action in [GithubEditAction::Merge { review: id }, GithubEditAction::Close { review: id }] {
        assert!(hub.apply(&DataActor::Agent { thread: "t".into() }, &action).is_err());
    }
    hub.apply(&DataActor::Operator, &GithubEditAction::Merge { review: id }).unwrap();
    let rows = unsent(&hub);
    assert_eq!(rows[0].0, "pr.merge");
    assert_eq!(rows[0].1["target"]["pr"], "PR_1");
    assert_eq!(rows[0].1["head"], "head");
    assert!(hub.apply(&DataActor::Operator, &GithubEditAction::Merge { review: id }).is_err(), "once");
    let waiting = hub.read(|read| github_edits::Outgoing::of(read, id)).unwrap();
    assert!(waiting.merging().is_some());
}

#[test]
fn nothing_is_queued_when_github_is_turned_off_for_the_repo() {
    let (hub, id) = world();
    hub.apply(&DataActor::Operator, &ConnectionAction::SetRepo { repo: PathBuf::from("/demo"), on: false }).unwrap();
    assert!(say(&hub, Role::Operator, comment_op(id, None, "Hello")).is_err());
    assert_eq!(unsent(&hub).len(), 0);
}

#[test]
fn a_reply_that_hasnt_gone_out_survives_a_pull_and_is_never_doubled_once_acknowledged() {
    let (hub, id) = world();
    say(&hub, Role::Operator, comment_op(id, Some(1), "Because of the docs")).unwrap();
    // A pull before the send: the reply is still there, after the pulled comment.
    let mut pull = pulled();
    pull.updated = 9;
    store(&hub, pull.clone(), 10);
    let texts = |hub: &Hub| -> Vec<(String, bool)> {
        review(hub, id).request.threads[0]
            .comments
            .iter()
            .map(|comment| (comment.text.clone(), comment.remote.is_some()))
            .collect()
    };
    assert_eq!(texts(&hub), [("Why this?".into(), true), ("Because of the docs".into(), false)]);
    // The send went out and was acknowledged.
    let (kind, payload) = unsent(&hub).remove(0);
    assert_eq!(kind, "pr.thread.reply");
    let push: github_edits::ReplyPush = serde_json::from_value(payload).unwrap();
    let remote = RemoteId { id: Some("PRRC_2".into()), url: None };
    hub.apply(&connector(), &GithubEditAction::ReplySent { push: push.clone(), remote }).unwrap();
    assert_eq!(texts(&hub)[1], ("Because of the docs".into(), true));
    // The pull that follows has it, with the hidden marker, and there's still one.
    let mut next = pull;
    next.updated = 11;
    next.threads[0].comments.push(comment(
        "PRRC_2",
        "ada",
        12,
        &github_edits::with_marker("Because of the docs", &push.nonce),
    ));
    store(&hub, next, 13);
    assert_eq!(texts(&hub), [("Why this?".into(), true), ("Because of the docs".into(), true)]);
}

#[test]
fn what_was_sent_before_its_answer_came_back_is_found_by_its_marker_and_not_added_twice() {
    let (hub, id) = world();
    say(&hub, Role::Operator, comment_op(id, None, "Looks good")).unwrap();
    say(&hub, Role::Operator, comment_op(id, Some(1), "Because of the docs")).unwrap();
    let rows = unsent(&hub);
    let nonce = |n: usize| rows[n].1["nonce"].as_str().unwrap().to_owned();
    // The pull lands after GitHub took both and before their acknowledgements were written.
    let mut pull = pulled();
    pull.updated = 20;
    pull.threads[0].comments.push(comment(
        "PRRC_2",
        "ada",
        12,
        &github_edits::with_marker("Because of the docs", &nonce(1)),
    ));
    pull.comments.push(comment("IC_1", "ada", 11, &github_edits::with_marker("Looks good", &nonce(0))));
    store(&hub, pull, 21);
    let mine = review(&hub, id);
    let conversation = mine
        .request
        .timeline
        .iter()
        .filter(|event| matches!(&event.what, PullRequestChange::Comment { text, .. } if text == "Looks good"))
        .count();
    assert_eq!(conversation, 1);
    assert_eq!(mine.request.threads[0].comments.len(), 2);
    assert!(mine.request.threads[0].comments.iter().all(|comment| !comment.text.contains("agent-hub")));
}

#[test]
fn a_round_sent_before_its_answer_came_back_keeps_the_numbers_of_its_threads() {
    let (hub, id) = world();
    let answer = Op::Answer {
        id,
        answer: ReviewAnswer {
            verdict: Verdict::ChangesRequested,
            comment: Some("Needs a test".into()),
            line_comments: vec![crate::model::LineComment {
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
            replies: Vec::new(),
        },
    };
    say(&hub, Role::Operator, answer).unwrap();
    let (kind, payload) = unsent(&hub).remove(0);
    assert_eq!(kind, "pr.review");
    let push: github_edits::ReviewPush = serde_json::from_value(payload).unwrap();
    assert_eq!(push.threads[0].n, 2);
    assert_eq!((push.threads[0].line, push.threads[0].side.as_str()), (Some(4), "RIGHT"));
    let mut pull = pulled();
    pull.updated = 30;
    pull.rounds.push(PulledRound {
        remote: RemoteId { id: Some("PRR_9".into()), url: None },
        by: Some("ada".into()),
        at: 25,
        verdict: Verdict::ChangesRequested,
        body: github_edits::with_marker("Needs a test", &push.nonce),
        edited: None,
    });
    let mut thread = PulledThread {
        id: "PRRT_9".into(),
        path: "src/lib.rs".into(),
        line: Some(4),
        end_line: None,
        old_side: false,
        start_old_side: None,
        resolved: false,
        outdated: false,
        comments: vec![comment("PRRC_9", "ada", 25, "Rename this")],
    };
    thread.comments[0].round = Some("PRR_9".into());
    pull.threads.push(thread);
    store(&hub, pull, 31);
    let mine = review(&hub, id);
    let submitted: Vec<_> = mine
        .request
        .timeline
        .iter()
        .filter_map(|event| match &event.what {
            PullRequestChange::Submitted { remote, comment, threads, .. } => {
                Some((remote.is_some(), comment.clone(), threads.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(submitted, [(true, Some("Needs a test".into()), vec![2])]);
    assert_eq!(mine.request.threads.len(), 2);
    assert_eq!(mine.request.threads[1].id, 2);
    assert!(mine.request.threads[1].remote.is_some());
    // The ticket-less review keeps following GitHub: the round asked for changes.
    assert!(mine.is_open());
}

#[test]
fn an_unsent_resolve_stands_through_a_pull() {
    let (hub, id) = world();
    say(&hub, Role::Operator, resolve_op(id, 1, true)).unwrap();
    let mut pull = pulled();
    pull.updated = 9;
    store(&hub, pull.clone(), 10);
    assert!(review(&hub, id).request.threads[0].resolved, "GitHub still has it open: the resolve is on its way");
    // The same as what it sends: still the edit's.
    pull.updated = 11;
    pull.threads[0].resolved = true;
    store(&hub, pull, 12);
    assert!(review(&hub, id).request.threads[0].resolved);
}

#[test]
fn a_merged_pull_request_finishes_its_ticket_and_changes_requested_moves_it_back() {
    let (hub, id) = world();
    let ticket = {
        let action = TaskAction::new(
            Role::Operator,
            Op::Create(crate::NewTask { title: "Sample ticket".into(), ..crate::NewTask::default() }),
        );
        hub.apply(&DataActor::Operator, &action).unwrap();
        action.take().unwrap().1.all().last().unwrap().id
    };
    hub.apply(&DataActor::Operator, &super::super::pull_requests::LinkPullRequest { review: id, ticket: ticket.key() })
        .unwrap();
    let status = |hub: &Hub| hub.read(|read| read.get::<crate::Task>(&ticket.key())).unwrap().unwrap().status;
    assert_eq!(status(&hub), Status::InReview);
    let answer = Op::Answer {
        id,
        answer: ReviewAnswer {
            verdict: Verdict::ChangesRequested,
            comment: Some("Redo".into()),
            line_comments: Vec::new(),
            replies: Vec::new(),
        },
    };
    say(&hub, Role::Operator, answer).unwrap();
    assert_eq!(status(&hub), Status::InDevelopment);
    let mut merged = pulled();
    merged.open = false;
    merged.updated = 40;
    merged.merged = Some(MergeCommit { commit: "abc".into(), subject: "Land it".into(), at: 40 });
    store(&hub, merged, 41);
    assert_eq!(status(&hub), Status::Done);
}

#[test]
fn rows_from_before_the_flag_still_read() {
    // `Op::ForOperator` wraps ops and nothing stored changed shape: no migration is needed.
    let change: PullRequestChange = serde_json::from_value(json!({"event": "comment", "text": "Old"})).unwrap();
    assert!(matches!(change, PullRequestChange::Comment { remote: None, .. }));
}

/// The review with the operator's own comments on GitHub: a conversation comment and a reply.
fn with_my_comments() -> (Hub, PullRequestId) {
    let (hub, id) = world();
    let mut pull = pulled();
    pull.updated = 20;
    pull.threads[0].comments.push(comment("PRRC_2", "ada", 12, "Because of the docs"));
    pull.comments.push(comment("IC_1", "ada", 11, "Looks good"));
    store(&hub, pull, 21);
    (hub, id)
}

pub(super) fn edit_comment(id: PullRequestId, comment: &str, text: Option<&str>) -> Op {
    Op::EditReviewComment { id, comment: comment.parse().unwrap(), text: text.map(str::to_owned) }
}

#[test]
fn the_operators_title_and_summary_go_to_github_and_a_pull_keeps_them_until_they_are_sent() {
    let (hub, id) = world();
    let op = Op::EditReview { id, title: Some("A better change".into()), summary: Some("What it does".into()) };
    // Only the operator rewrites a pull request: it's a teammate's, and the edit goes there as theirs.
    assert!(say(&hub, bot(), op.clone()).is_err());
    assert!(say(&hub, bot(), Op::ForOperator(Box::new(op.clone()))).is_err());
    assert_eq!(unsent(&hub).len(), 0);
    say(&hub, Role::Operator, op).unwrap();
    let rows = unsent(&hub);
    assert_eq!(rows.iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>(), ["pr.edit", "pr.edit"]);
    assert_eq!(
        (rows[0].1["field"].as_str(), rows[0].1["text"].as_str(), rows[0].1["was"].as_str()),
        (Some("title"), Some("A better change"), Some("A change"))
    );
    assert_eq!((rows[1].1["field"].as_str(), rows[1].1["text"].as_str()), (Some("summary"), Some("What it does")));
    assert_eq!(rows[0].1["target"]["pr"], "PR_1");

    // A pull that still has the old ones doesn't take them back.
    let mut pull = pulled();
    pull.updated = 30;
    store(&hub, pull.clone(), 31);
    let mine = review(&hub, id);
    assert_eq!((mine.title.as_str(), mine.request.summary.as_str()), ("A better change", "What it does"));
    // Nor does one that has them already, and what it asks leaves the effect to be sent.
    pull.title = "A better change".into();
    pull.body = "What it does".into();
    pull.updated = 32;
    store(&hub, pull.clone(), 33);
    assert_eq!(review(&hub, id).title, "A better change");
    // A change over there, to something else, wins.
    pull.title = "Renamed on GitHub".into();
    pull.updated = 34;
    store(&hub, pull, 35);
    let mine = review(&hub, id);
    assert_eq!((mine.title.as_str(), mine.request.summary.as_str()), ("Renamed on GitHub", "What it does"));
}

#[test]
fn rewriting_or_deleting_the_operators_own_comments_goes_to_github() {
    let (hub, id) = with_my_comments();
    // A teammate's comment isn't theirs to rewrite.
    assert!(say(&hub, Role::Operator, edit_comment(id, "t1.0", Some("Mine now"))).is_err());
    assert!(say(&hub, Role::Operator, edit_comment(id, "c999", None)).is_err());
    assert_eq!(unsent(&hub).len(), 0);

    say(&hub, Role::Operator, edit_comment(id, "t1.1", Some("Because of the readme"))).unwrap();
    say(&hub, Role::Operator, edit_comment(id, "c11", Some("Looks great"))).unwrap();
    let rows = unsent(&hub);
    assert_eq!(rows.iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>(), ["pr.comment.edit", "pr.comment.edit"]);
    assert_eq!(rows[0].1["kind"], "review");
    assert_eq!((rows[0].1["id"].as_str(), rows[0].1["body"].as_str()), (Some("PRRC_2"), Some("Because of the readme")));
    assert_eq!(rows[0].1["was"], "Because of the docs");
    assert_eq!((rows[1].1["kind"].as_str(), rows[1].1["id"].as_str()), (Some("issue"), Some("IC_1")));
    let mine = review(&hub, id);
    assert_eq!(mine.request.threads[0].comments[1].text, "Because of the readme");
    assert!(mine.request.threads[0].comments[1].edited.is_some());

    // A pull before they're sent keeps what was written here, and says it was edited.
    let mut pull = pulled();
    pull.updated = 40;
    pull.threads[0].comments.push(comment("PRRC_2", "ada", 12, "Because of the docs"));
    pull.comments.push(comment("IC_1", "ada", 11, "Looks good"));
    store(&hub, pull, 41);
    let mine = review(&hub, id);
    assert_eq!(mine.request.threads[0].comments[1].text, "Because of the readme");
    assert!(mine.request.threads[0].comments[1].edited.is_some());
    assert!(mine.request.timeline.iter().any(
        |event| matches!(&event.what, PullRequestChange::Comment { text, edited: Some(_), .. } if text == "Looks great")
    ));

    // Deleting goes as a delete, and a pull that still has the comment doesn't bring it back.
    say(&hub, Role::Operator, edit_comment(id, "c11", None)).unwrap();
    assert_eq!(unsent(&hub).last().unwrap().0, "pr.comment.delete");
    let mut pull = pulled();
    pull.updated = 50;
    pull.threads[0].comments.push(comment("PRRC_2", "ada", 12, "Because of the docs"));
    pull.comments.push(comment("IC_1", "ada", 11, "Looks good"));
    store(&hub, pull, 51);
    assert!(
        review(&hub, id)
            .request
            .timeline
            .iter()
            .any(|event| matches!(&event.what, PullRequestChange::Comment { deleted: true, .. }))
    );
}

#[test]
fn a_comment_edited_on_github_updates_here_and_one_still_being_sent_waits() {
    let (hub, id) = with_my_comments();
    let mut pull = pulled();
    pull.updated = 40;
    let mut said = comment("PRRC_2", "ada", 12, "Because of the docs, really");
    said.edited = Some(38);
    pull.threads[0].comments.push(said);
    pull.comments.push(comment("IC_1", "ada", 11, "Looks good"));
    store(&hub, pull, 41);
    let comment = &review(&hub, id).request.threads[0].comments[1];
    assert_eq!((comment.text.as_str(), comment.edited), ("Because of the docs, really", Some(38)));

    // Words that haven't reached GitHub can't be rewritten there yet.
    say(&hub, Role::Operator, comment_op(id, None, "On its way")).unwrap();
    let mine = review(&hub, id);
    let (index, _) = mine
        .request
        .timeline
        .iter()
        .enumerate()
        .find(|(_, event)| matches!(&event.what, PullRequestChange::Comment { text, .. } if text == "On its way"))
        .unwrap();
    let on_its_way = mine.request.event_ref(index).unwrap().to_string();
    assert!(say(&hub, Role::Operator, edit_comment(id, &on_its_way, Some("Changed my mind"))).is_err());
    assert_eq!(
        review(&hub, id)
            .request
            .timeline
            .iter()
            .filter(|event| matches!(&event.what, PullRequestChange::Comment { text, .. } if text == "On its way"))
            .count(),
        1
    );
    // A bot's own comment never went there, so it's rewritten here alone.
    say(&hub, bot(), comment_op(id, None, "Bot note")).unwrap();
    let before = unsent(&hub).len();
    let mine = review(&hub, id);
    let bots = mine
        .request
        .timeline
        .iter()
        .position(|event| matches!(&event.what, PullRequestChange::Comment { text, .. } if text == "Bot note"))
        .unwrap();
    let reference = mine.request.event_ref(bots).unwrap().to_string();
    say(&hub, bot(), edit_comment(id, &reference, Some("Bot note, again"))).unwrap();
    assert_eq!(unsent(&hub).len(), before);
}

fn check(name: &str, state: CheckState, required: bool) -> PulledCheck {
    PulledCheck {
        name: name.into(),
        state,
        required,
        url: Some(format!("https://github.com/o/demo/runs/{name}")),
        started: Some(1),
        ended: None,
        reason: None,
    }
}

fn github_runs(hub: &Hub, id: PullRequestId) -> Vec<CheckRun> {
    let mut runs = hub
        .read(|read| Ok(read.all::<CheckRun>()?.into_iter().filter(|run| run.review == id).collect::<Vec<_>>()))
        .unwrap();
    runs.sort_by(|a, b| a.name.cmp(&b.name));
    runs
}

#[test]
fn a_pull_stores_github_checks_replaces_them_with_the_head_and_leaves_local_runs() {
    let (hub, id) = world();
    let local = CheckRun {
        review: id,
        head: "head".into(),
        name: "fmt".into(),
        source: CheckSource::Local,
        state: CheckState::Passed,
        required: true,
        attempt: 0,
        command: "cargo fmt".into(),
        started: None,
        ended: None,
        exit_code: Some(0),
        reason: None,
        log: None,
        url: None,
    };
    let read = crate::pull_request_checks::RepoChecks {
        review: id,
        head: "head".into(),
        base: "main".into(),
        file: None,
        errors: Vec::new(),
        fetched_at: None,
        fetch_error: None,
        behind: 0,
        at: 0,
    };
    hub.apply(
        &DataActor::Connector { name: crate::pull_request_checks::CONNECTOR.into() },
        &crate::pull_request_checks::ChecksAction::Planned { checks: Box::new(read), runs: vec![local.clone()] },
    )
    .unwrap();
    let mut fresh = pulled();
    fresh.check_runs = vec![check("CI / tests", CheckState::Failed, true), check("lint", CheckState::Passed, false)];
    store(&hub, fresh.clone(), 4);
    let runs = github_runs(&hub, id);
    assert_eq!(runs.len(), 3);
    let tests = runs.iter().find(|run| run.name == "CI / tests").unwrap();
    assert_eq!((tests.source, tests.state, tests.required), (CheckSource::Github, CheckState::Failed, true));
    assert_eq!(tests.url.as_deref(), Some("https://github.com/o/demo/runs/CI / tests"));
    let hosted = review(&hub, id).request.hosted.unwrap();
    assert_eq!(hosted.checks_head.as_deref(), Some("head"));

    // Only the checks changed: the pull request's own update time stays put.
    fresh.check_runs = vec![check("CI / tests", CheckState::Passed, true)];
    store(&hub, fresh.clone(), 5);
    let runs = github_runs(&hub, id);
    assert_eq!(runs.iter().map(|run| run.name.as_str()).collect::<Vec<_>>(), ["CI / tests", "fmt"]);
    assert_eq!(runs[0].state, CheckState::Passed);

    // A new head: the old head's runs go.
    fresh.head = "head2".into();
    fresh.check_runs = vec![check("CI / tests", CheckState::Queued, true)];
    store(&hub, fresh, 6);
    let runs = github_runs(&hub, id);
    assert_eq!(
        runs.iter().filter(|run| run.source == CheckSource::Github).map(|run| run.head.as_str()).collect::<Vec<_>>(),
        ["head2"]
    );
    assert!(runs.iter().any(|run| run.name == "fmt"), "local runs stay");
}

#[test]
fn merge_is_refused_while_a_required_github_check_fails_or_waits_and_close_never_is() {
    let (hub, id) = world();
    let mut fresh = pulled();
    fresh.checks = PullRequestChecks::Failing;
    fresh.check_runs = vec![check("CI / tests", CheckState::Failed, true), check("lint", CheckState::Failed, false)];
    store(&hub, fresh.clone(), 4);
    let refused = hub.apply(&DataActor::Operator, &GithubEditAction::Merge { review: id }).unwrap_err().to_string();
    assert!(refused.contains("GitHub check CI / tests failed"), "{refused}");
    assert!(!refused.contains("lint"), "an optional check never stops it: {refused}");
    assert!(unsent(&hub).iter().all(|(kind, _)| kind != "pr.merge"));

    fresh.checks = PullRequestChecks::Running;
    fresh.check_runs = vec![check("CI / tests", CheckState::Running, true)];
    store(&hub, fresh.clone(), 5);
    let refused = hub.apply(&DataActor::Operator, &GithubEditAction::Merge { review: id }).unwrap_err().to_string();
    assert!(refused.contains("waiting for GitHub check CI / tests"), "{refused}");

    fresh.checks = PullRequestChecks::Passing;
    fresh.check_runs = vec![check("CI / tests", CheckState::Passed, true)];
    store(&hub, fresh, 6);
    hub.apply(&DataActor::Operator, &GithubEditAction::Merge { review: id }).unwrap();
    assert_eq!(unsent(&hub)[0].0, "pr.merge");
}

#[test]
fn close_is_not_gated_by_failing_checks() {
    let (hub, id) = world();
    let mut fresh = pulled();
    fresh.checks = PullRequestChecks::Failing;
    fresh.check_runs = vec![check("CI / tests", CheckState::Failed, true)];
    store(&hub, fresh, 4);
    hub.apply(&DataActor::Operator, &GithubEditAction::Close { review: id }).unwrap();
    assert_eq!(unsent(&hub)[0].0, "pr.close");
}

/// A comment with an image is queued like any other: its upload is the connector's.
#[test]
fn a_comment_with_an_image_is_queued() {
    let (hub, id) = world();
    say(&hub, Role::Operator, comment_op(id, None, "Look:\n![a.png](<files/1a/a.png>)")).unwrap();
    assert_eq!(unsent(&hub)[0].0, "pr.comment");
}
