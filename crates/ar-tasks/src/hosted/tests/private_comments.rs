//! A private comment never goes to its item's host: not when it's written, not when it's rewritten, deleted or
//! resolved, and not after a pull, an acknowledgement, a retry, a discard, a new head or a restart. The word each
//! private text here has is looked for in every row the outbox ever had, whatever its state.

// The method path isn't general over the reader's lifetime.
#![allow(clippy::redundant_closure_for_method_calls)]

use std::path::PathBuf;

use ar_data::{Actor as DataActor, Hub};

use super::super::github_edits::{self, CommentPush, GITHUB, GithubEditAction, ReplyPush, ReviewPush};
use super::super::linear_edits::{CommentCreate, LinearEditAction};
use super::super::pull_requests::PulledPullRequest;
use super::github_push::{
    bot, comment, comment_op, connected, connector, edit_comment, pulled, resolve_op, review, say, store, unsent,
};
use crate::connection::ConnectionAction;
use crate::history::Change;
use crate::model::{LineComment, PullRequestChange, ReviewAnswer, ReviewReply, TaskFile, Verdict};
use crate::pull_request::{PullRequest, PullRequestId};
use crate::{Op, Party, RemoteId, Role, Status, TaskAction, TaskId};

const WORD: &str = "plumage";

/// A hub on disk, which can be closed and opened again.
struct Disk {
    path: PathBuf,
    hub: Option<Hub>,
    _dir: tempfile::TempDir,
}

impl Disk {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        Self { hub: Some(Hub::open(&path).unwrap()), path, _dir: dir }
    }

    fn hub(&self) -> &Hub {
        self.hub.as_ref().unwrap()
    }

    fn restart(&mut self) {
        self.hub = None;
        self.hub = Some(Hub::open(&self.path).unwrap());
    }

    /// Every row the outbox has or had, sent and given up ones too.
    fn outbox(&self) -> Vec<String> {
        let db = rusqlite::Connection::open(&self.path).unwrap();
        let mut rows = db
            .prepare(
                "SELECT kind || ' ' || payload || ' ' || ifnull(error, '') FROM outbox WHERE connector IN ('github', \
                 'linear') UNION ALL SELECT value FROM outbox_fields",
            )
            .unwrap();
        rows.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    #[track_caller]
    fn kept_here(&self) {
        for row in self.outbox() {
            assert!(!row.to_lowercase().contains(WORD), "{row}");
        }
    }
}

fn private(op: Op) -> Op {
    Op::Private(Box::new(op))
}

fn line_op(id: PullRequestId, text: &str) -> Op {
    let Op::ReviewComment { id, text, .. } = comment_op(id, None, text) else { unreachable!() };
    Op::ReviewComment {
        id,
        thread: None,
        text,
        resolve: None,
        path: Some("src/lib.rs".into()),
        lines: Some(crate::model::LineRange::one(false, 4)),
        code: None,
    }
}

fn line(text: &str, private: bool) -> LineComment {
    let lines = Some(crate::model::LineRange::one(false, 7));
    LineComment { private, ..LineComment::on("src/lib.rs".into(), lines, text.into(), None) }
}

fn reply(thread: u64, text: &str, private: bool) -> ReviewReply {
    ReviewReply { thread, text: text.into(), resolve: false, private }
}

fn round(id: PullRequestId, verdict: Verdict, line_comments: Vec<LineComment>, replies: Vec<ReviewReply>) -> Op {
    Op::Answer { id, answer: ReviewAnswer { verdict, comment: None, line_comments, replies } }
}

fn kinds(hub: &Hub) -> Vec<String> {
    unsent(hub).into_iter().map(|(kind, _)| kind).collect()
}

/// The texts of thread `n`, each with whether it's private.
fn said(review: &PullRequest, n: u64) -> Vec<(String, bool)> {
    review.request.thread(n).unwrap().comments.iter().map(|said| (said.text.clone(), said.private)).collect()
}

/// The names of `review`'s private comments.
fn private_refs(review: &PullRequest) -> Vec<String> {
    let request = &review.request;
    let on_it = (0..request.timeline.len())
        .filter(|&at| matches!(request.timeline[at].what, PullRequestChange::Comment { private: true, .. }))
        .map(|at| request.event_ref(at).unwrap().to_string());
    let in_threads = request.threads.iter().flat_map(|thread| {
        let private = thread.comments.iter().enumerate().filter(|(_, said)| said.private && !said.deleted);
        private.map(|(index, _)| format!("t{}.{index}", thread.id))
    });
    on_it.chain(in_threads).collect()
}

/// Answers for GitHub what waits to be sent, as its connector does.
fn acknowledge(hub: &Hub) {
    let remote = |id: String| RemoteId { id: Some(id), url: None };
    for (kind, payload) in unsent(hub) {
        let nonce = payload["nonce"].as_str().unwrap_or_default().to_owned();
        let sent = match kind.as_str() {
            github_edits::COMMENT => {
                let push: CommentPush = serde_json::from_value(payload).unwrap();
                GithubEditAction::CommentSent { push, remote: remote(format!("IC_{nonce}")) }
            }
            github_edits::REPLY => {
                let push: ReplyPush = serde_json::from_value(payload).unwrap();
                GithubEditAction::ReplySent { push, remote: remote(format!("PRRC_{nonce}")) }
            }
            github_edits::REVIEW => {
                let push: ReviewPush = serde_json::from_value(payload).unwrap();
                let threads = push.threads.iter().map(|thread| {
                    let id = format!("{nonce}_{}", thread.n);
                    (thread.n, remote(format!("PRRT_{id}")), remote(format!("PRRC_{id}")))
                });
                let replies = (0..push.replies.len()).map(|n| remote(format!("PRRC_{nonce}_r{n}")));
                GithubEditAction::ReviewSent {
                    threads: threads.collect(),
                    replies: replies.collect(),
                    round: remote(format!("PRR_{nonce}")),
                    push,
                }
            }
            _ => continue,
        };
        hub.apply(&connector(), &sent).unwrap();
    }
}

/// Every kind of private comment on a pull request, on `id`; returns how many there are.
fn say_everything(hub: &Hub, id: PullRequestId) -> usize {
    let me = || Role::Operator;
    say(hub, me(), private(comment_op(id, None, "Plumage on the whole"))).unwrap();
    say(hub, me(), private(comment_op(id, None, "Plumage: ![shot.png](<files/1a/shot.png>)"))).unwrap();
    say(hub, me(), private(line_op(id, "Plumage on a line"))).unwrap();
    say(hub, me(), private(comment_op(id, Some(1), "Plumage in their thread"))).unwrap();
    // In a private thread there's no choice.
    say(hub, me(), comment_op(id, Some(2), "Plumage in ours")).unwrap();
    let lines = vec![line("Rename this", false), line("Plumage in a round", true)];
    let replies = vec![reply(1, "Plumage reply in a round", true), reply(2, "Plumage reply in ours", false)];
    say(hub, me(), round(id, Verdict::ChangesRequested, lines, replies)).unwrap();
    let lines = vec![line("Plumage alone", true)];
    say(hub, me(), round(id, Verdict::Commented, lines, vec![reply(1, "Plumage alone too", true)])).unwrap();
    10
}

#[test]
fn nothing_private_on_a_pull_request_ever_reaches_the_outbox() {
    let mut disk = Disk::new();
    let id = connected(disk.hub());
    let count = say_everything(disk.hub(), id);
    assert_eq!(private_refs(&review(disk.hub(), id)).len(), count);
    // The round with both kinds went with its verdict and its public comment, and nothing else did.
    let rows = unsent(disk.hub());
    assert_eq!(rows.iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>(), ["pr.review"]);
    assert_eq!(rows[0].1["event"], "REQUEST_CHANGES");
    assert_eq!(rows[0].1["threads"].as_array().unwrap().len(), 1);
    assert_eq!(rows[0].1["threads"][0]["body"], "Rename this");
    assert_eq!(rows[0].1["replies"].as_array().unwrap().len(), 0);
    disk.kept_here();

    // A pull before it's sent, a restart, a refusal tried again, and the acknowledgement.
    let mut pull = PulledPullRequest { updated: 20, ..pulled() };
    store(disk.hub(), pull.clone(), 21);
    disk.restart();
    disk.kept_here();
    acknowledge(disk.hub());
    let mine = review(disk.hub(), id);
    assert_eq!(private_refs(&mine).len(), count);
    for thread in &mine.request.threads {
        assert_eq!(thread.is_private(), thread.remote.is_none(), "{thread:?}");
        assert!(thread.comments.iter().all(|said| !(said.private && said.remote.is_some())), "{thread:?}");
    }

    // A new head, and what GitHub made of the round.
    pull.updated = 30;
    pull.head = "head2".into();
    store(disk.hub(), pull.clone(), 31);
    assert_eq!(private_refs(&review(disk.hub(), id)).len(), count, "a pull that hasn't the sent ones yet");

    // Each is rewritten, then resolved and deleted, which stays here too.
    let me = || Role::Operator;
    let mut seen = 0;
    for name in private_refs(&review(disk.hub(), id)) {
        say(disk.hub(), me(), private(edit_comment(id, &name, Some(&format!("Plumage again, {name}"))))).unwrap();
        seen += 1;
    }
    assert_eq!(seen, count);
    let private_threads: Vec<u64> =
        review(disk.hub(), id).request.threads.iter().filter(|thread| thread.is_private()).map(|t| t.id).collect();
    assert_eq!(private_threads.len(), 3);
    for thread in private_threads {
        say(disk.hub(), me(), resolve_op(id, thread, true)).unwrap();
    }
    disk.kept_here();
    assert!(kinds(disk.hub()).iter().all(|kind| kind == "pr.review"), "{:?}", kinds(disk.hub()));
    disk.restart();
    pull.updated = 40;
    store(disk.hub(), pull, 41);
    // The last first, so that no name moves.
    for name in private_refs(&review(disk.hub(), id)).iter().rev() {
        say(disk.hub(), me(), private(edit_comment(id, name, None))).unwrap();
    }
    assert_eq!(private_refs(&review(disk.hub(), id)).iter().filter(|name| name.starts_with('t')).count(), 0);
    disk.kept_here();
    assert!(kinds(disk.hub()).iter().all(|kind| kind == "pr.review"));
}

#[test]
fn a_private_only_round_says_nothing_to_github_and_an_approval_goes_without_its_private_comments() {
    let disk = Disk::new();
    let id = connected(disk.hub());
    let hub = disk.hub();
    let asked = |hub: &Hub| review(hub, id).awaits(&Party::operator());
    assert!(asked(hub));
    let lines = vec![line("Plumage alone", true)];
    say(hub, Role::Operator, round(id, Verdict::Commented, lines, vec![reply(1, "Plumage reply", true)])).unwrap();
    assert_eq!(kinds(hub), Vec::<String>::new());
    let last = |hub: &Hub| review(hub, id).request.timeline.last().cloned().unwrap();
    assert!(last(hub).is_private());
    assert!(asked(hub), "GitHub still waits for the review");
    // Approving with only private comments pending approves on GitHub, with nothing said.
    say(hub, Role::Operator, round(id, Verdict::Approved, vec![line("Plumage, approved", true)], Vec::new())).unwrap();
    let rows = unsent(hub);
    assert_eq!((rows.len(), rows[0].1["event"].as_str()), (1, Some("APPROVE")));
    assert_eq!(rows[0].1["threads"].as_array().unwrap().len(), 0);
    let mine = review(hub, id);
    assert!(mine.approved_by(&crate::Actor::Operator));
    let answer = mine.request.timeline.iter().find(|event| {
        matches!(&event.what, PullRequestChange::Submitted { verdict: Verdict::Approved, private: false, .. })
    });
    assert!(answer.is_some());
    // The comment has a place of its own, so GitHub's own round can take the answer's.
    let own = |event: &crate::model::PullRequestEvent| matches!(event.what, PullRequestChange::Commented { thread: 3 });
    assert!(mine.request.timeline.iter().any(own));
    // Merging is an effect of its own, which carries no words.
    hub.apply(&DataActor::Operator, &GithubEditAction::Merge { review: id }).unwrap();
    assert_eq!(kinds(hub), ["pr.review", "pr.merge"]);
    disk.kept_here();
    // Given up, the approval is taken back and the comment stays.
    let effect = hub.read(|read| Ok(read.unsent(GITHUB)?[0].effect.id.clone())).unwrap();
    hub.apply(&DataActor::Operator, &GithubEditAction::Discard { id: effect }).unwrap();
    assert_eq!(said(&review(hub, id), 3), [("Plumage, approved".into(), true)]);
    disk.kept_here();
}

#[test]
fn private_comments_work_with_github_turned_off() {
    let disk = Disk::new();
    let id = connected(disk.hub());
    let off = ConnectionAction::SetRepo { repo: PathBuf::from("/demo"), on: false };
    disk.hub().apply(&DataActor::Operator, &off).unwrap();
    assert!(say(disk.hub(), Role::Operator, comment_op(id, None, "Public")).is_err());
    say(disk.hub(), Role::Operator, private(comment_op(id, None, "Plumage"))).unwrap();
    say(disk.hub(), Role::Operator, round(id, Verdict::Commented, vec![line("Plumage", true)], Vec::new())).unwrap();
    assert_eq!(private_refs(&review(disk.hub(), id)).len(), 2);
    disk.kept_here();
}

#[test]
fn a_private_comment_with_a_public_ones_words_keeps_apart_from_it() {
    let disk = Disk::new();
    let hub = disk.hub();
    let id = connected(hub);
    let me = || Role::Operator;
    // The private one first each time: it's the one a match by text alone would find.
    say(hub, me(), private(comment_op(id, None, "Done"))).unwrap();
    say(hub, me(), comment_op(id, None, "Done")).unwrap();
    say(hub, me(), private(comment_op(id, Some(1), "Done"))).unwrap();
    say(hub, me(), comment_op(id, Some(1), "Done")).unwrap();
    say(hub, me(), private(line_op(id, "Done"))).unwrap();
    say(hub, me(), round(id, Verdict::Commented, vec![line("Done", true)], Vec::new())).unwrap();
    say(hub, me(), round(id, Verdict::Commented, vec![line("Done", false)], Vec::new())).unwrap();
    let rows = unsent(hub);
    assert_eq!(
        rows.iter().map(|(kind, _)| kind.as_str()).collect::<Vec<_>>(),
        ["pr.comment", "pr.thread.reply", "pr.review"]
    );
    let check = |hub: &Hub, at: &str, on_github: bool| {
        let mine = review(hub, id);
        let conversation: Vec<_> = mine
            .request
            .timeline
            .iter()
            .filter_map(|event| match &event.what {
                PullRequestChange::Comment { private, remote, .. } => Some((*private, remote.is_some())),
                _ => None,
            })
            .collect();
        assert_eq!(conversation.len(), 2, "{at}: {conversation:?}");
        assert!(conversation.contains(&(true, false)) && conversation.contains(&(false, on_github)), "{at}");
        let thread: Vec<_> =
            mine.request.threads[0].comments.iter().skip(1).map(|c| (c.private, c.remote.is_some())).collect();
        assert_eq!(thread.len(), 2, "{at}: {thread:?}");
        assert!(thread.contains(&(true, false)) && thread.contains(&(false, on_github)), "{at}: {thread:?}");
        let started: Vec<_> =
            mine.request.threads.iter().skip(1).map(|t| (t.id, t.is_private(), t.remote.is_some())).collect();
        assert_eq!(started, [(2, true, false), (3, true, false), (4, false, on_github)], "{at}");
    };
    check(hub, "written", false);

    // A pull that has the public ones before their answers came back finds those, by their markers.
    let marked = |n: usize, body: &str| github_edits::with_marker(body, rows[n].1["nonce"].as_str().unwrap());
    let at = |n: usize| rows[n].1["at"].as_i64().unwrap();
    let mut pull = PulledPullRequest { updated: 20, ..pulled() };
    pull.comments.push(comment("IC_1", "ada", at(0), &marked(0, "Done")));
    pull.threads[0].comments.push(comment("PRRC_2", "ada", at(1), &marked(1, "Done")));
    pull.rounds.push(super::super::pull_requests::PulledRound {
        remote: RemoteId { id: Some("PRR_1".into()), url: None },
        by: Some("ada".into()),
        at: at(2),
        verdict: Verdict::Commented,
        body: marked(2, ""),
        edited: None,
    });
    let mut started = pull.threads[0].clone();
    started.id = "PRRT_2".into();
    started.path = "src/lib.rs".into();
    started.comments = vec![comment("PRRC_3", "ada", at(2), "Done")];
    started.comments[0].round = Some("PRR_1".into());
    pull.threads.push(started);
    store(hub, pull, 21);
    check(hub, "pulled", true);
    let private_rounds = review(hub, id)
        .request
        .timeline
        .iter()
        .filter(|event| matches!(event.what, PullRequestChange::Submitted { private: true, remote: None, .. }))
        .count();
    assert_eq!(private_rounds, 1);

    // And on its own, an acknowledgement does.
    let disk = Disk::new();
    let hub = disk.hub();
    let id = connected(hub);
    say(hub, me(), private(comment_op(id, None, "Done"))).unwrap();
    say(hub, me(), comment_op(id, None, "Done")).unwrap();
    say(hub, me(), private(comment_op(id, Some(1), "Done"))).unwrap();
    say(hub, me(), comment_op(id, Some(1), "Done")).unwrap();
    say(hub, me(), private(line_op(id, "Done"))).unwrap();
    say(hub, me(), round(id, Verdict::Commented, vec![line("Done", true)], Vec::new())).unwrap();
    say(hub, me(), round(id, Verdict::Commented, vec![line("Done", false)], Vec::new())).unwrap();
    acknowledge(hub);
    check(hub, "acknowledged", true);
}

#[test]
fn an_edit_of_a_private_comment_that_moved_is_refused_and_never_lands_on_a_public_one() {
    let disk = Disk::new();
    let hub = disk.hub();
    let id = connected(hub);
    say(hub, Role::Operator, private(comment_op(id, Some(1), "Plumage"))).unwrap();
    assert_eq!(said(&review(hub, id), 1)[1], ("Plumage".into(), true));
    // The operator's own reply from GitHub, written before it, takes its place.
    let mut pull = PulledPullRequest { updated: 20, ..pulled() };
    pull.threads[0].comments.push(comment("PRRC_2", "ada", 6, "Because of the docs"));
    store(hub, pull, 21);
    let texts = [("Why this?", false), ("Because of the docs", false), ("Plumage", true)];
    assert_eq!(said(&review(hub, id), 1), texts.map(|(text, private)| (text.to_owned(), private)));
    for text in [Some("Plumage, rewritten"), None] {
        let refused = say(hub, Role::Operator, private(edit_comment(id, "t1.1", text))).unwrap_err().to_string();
        assert!(refused.contains("This comment moved: open it again"), "{refused}");
    }
    assert_eq!(kinds(hub), Vec::<String>::new());
    say(hub, Role::Operator, private(edit_comment(id, "t1.2", Some("Plumage, rewritten")))).unwrap();
    assert_eq!(said(&review(hub, id), 1)[2], ("Plumage, rewritten".into(), true));
    assert_eq!(kinds(hub), Vec::<String>::new());
    disk.kept_here();
}

#[test]
fn a_thread_gone_from_github_keeps_what_was_said_in_it_here() {
    let disk = Disk::new();
    let hub = disk.hub();
    let id = connected(hub);
    say(hub, Role::Operator, private(comment_op(id, Some(1), "Plumage"))).unwrap();
    let gone = |updated| PulledPullRequest { updated, threads: Vec::new(), ..pulled() };
    for updated in [20, 30] {
        store(hub, gone(updated), updated + 1);
        let mine = review(hub, id);
        assert_eq!(said(&mine, 1), [("Why this?".to_owned(), false), ("Plumage".to_owned(), true)]);
        let shown = mine.request.timeline.iter();
        let shown = shown.filter(|event| matches!(event.what, PullRequestChange::Commented { thread: 1 })).count();
        assert_eq!(shown, 1, "it has its place once");
    }
    // Back in a pull, it's the same thread.
    store(hub, PulledPullRequest { updated: 40, ..pulled() }, 41);
    let mine = review(hub, id);
    assert_eq!((mine.request.threads.len(), said(&mine, 1).len()), (1, 2));

    // With all of GitHub's comments in it deleted here, it stays for the private one.
    let mut own = pulled();
    own.updated = 50;
    own.threads[0].comments[0].by = Some("ada".into());
    store(hub, own.clone(), 51);
    say(hub, Role::Operator, edit_comment(id, "t1.0", None)).unwrap();
    own.updated = 60;
    store(hub, own, 61);
    assert_eq!(said(&review(hub, id), 1), [(String::new(), false), ("Plumage".to_owned(), true)]);
    disk.kept_here();
}

#[test]
fn a_private_reply_leaves_a_public_threads_state_alone_and_resolving_with_one_sends_only_the_resolve() {
    let disk = Disk::new();
    let hub = disk.hub();
    let id = connected(hub);
    let resolved = PulledPullRequest { updated: 20, ..pulled() };
    let mut resolved = resolved;
    resolved.threads[0].resolved = true;
    store(hub, resolved, 21);
    say(hub, Role::Operator, private(comment_op(id, Some(1), "Plumage"))).unwrap();
    say(hub, bot(), comment_op(id, Some(1), "Plumage from a bot")).unwrap();
    assert!(review(hub, id).request.threads[0].resolved);
    assert_eq!(kinds(hub), Vec::<String>::new());
    // Resolved with a private reply: the state goes, the words don't.
    store(hub, PulledPullRequest { updated: 30, ..pulled() }, 31);
    let Op::ReviewComment { id, thread, .. } = resolve_op(id, 1, true) else { unreachable!() };
    let both = Op::ReviewComment {
        id,
        thread,
        text: Some("Plumage, done".into()),
        resolve: Some(true),
        path: None,
        lines: None,
        code: None,
    };
    say(hub, Role::Operator, private(both)).unwrap();
    assert_eq!(kinds(hub), ["pr.thread.resolve"]);
    disk.kept_here();
}

#[test]
fn a_bots_comments_are_private_and_it_resolves_a_private_thread_but_not_a_public_one() {
    let disk = Disk::new();
    let hub = disk.hub();
    let id = connected(hub);
    say(hub, bot(), comment_op(id, None, "Plumage on the whole")).unwrap();
    say(hub, bot(), line_op(id, "Plumage on a line")).unwrap();
    say(hub, bot(), comment_op(id, Some(1), "Plumage in theirs")).unwrap();
    say(hub, bot(), round(id, Verdict::ChangesRequested, vec![line("Plumage", false)], Vec::new())).unwrap();
    let mine = review(hub, id);
    assert_eq!(private_refs(&mine).len(), 4);
    assert!(mine.request.timeline.last().unwrap().is_private(), "its round stays whole");
    say(hub, bot(), resolve_op(id, 2, true)).unwrap();
    assert!(review(hub, id).request.thread(2).unwrap().resolved);
    assert!(say(hub, bot(), resolve_op(id, 1, true)).is_err());
    // It can't post in a private thread for the operator, nor rewrite the operator's private comment there.
    let posted = |op| say(hub, bot(), Op::ForOperator(Box::new(op)));
    let refused = posted(comment_op(id, Some(2), "Plumage")).unwrap_err().to_string();
    assert!(refused.contains("private"), "{refused}");
    say(hub, Role::Operator, private(comment_op(id, Some(1), "Plumage of mine"))).unwrap();
    assert!(posted(edit_comment(id, "t1.2", Some("Plumage"))).is_err());
    for op in [Op::ForOperator(Box::new(private(comment_op(id, None, "Plumage")))), {
        private(Op::ForOperator(Box::new(comment_op(id, None, "Plumage"))))
    }] {
        assert!(say(hub, Role::Operator, op).is_err(), "one or the other");
    }
    // The operator replies in it, and that's private with no choice.
    say(hub, Role::Operator, comment_op(id, Some(2), "Plumage of ours")).unwrap();
    assert!(!review(hub, id).request.thread(2).unwrap().resolved);
    assert_eq!(kinds(hub), Vec::<String>::new());
    disk.kept_here();
}

/// A ticket on Linear, in a hub on disk.
fn linear() -> (Disk, TaskId) {
    let disk = Disk::new();
    let hub = disk.hub();
    hub.apply(&DataActor::App, &ConnectionAction::TokenSaved { host: super::LINEAR }).unwrap();
    super::enable_team(hub);
    super::store(hub, super::page(vec![super::ticket("i-1", "WW-1", "s-todo")]));
    let id = super::task_of(hub, "i-1").id;
    (disk, id)
}

#[test]
fn nothing_private_on_a_linear_ticket_ever_reaches_the_outbox() {
    let (mut disk, id) = linear();
    let me = |hub: &Hub, op: Op| hub.apply(&DataActor::Operator, &TaskAction::new(Role::Operator, op));
    let file = TaskFile {
        id: "1a".into(),
        name: "shot.png".into(),
        media_type: "image/png".into(),
        size: 3,
        added: 1,
        added_by: crate::Actor::Operator,
    };
    me(disk.hub(), private(Op::Comment { id, text: "Plumage".into() })).unwrap();
    let text = "Plumage: ![shot.png](<files/1a/shot.png>)".to_owned();
    me(disk.hub(), private(Op::AddFiles { id, files: vec![file], comment: Some(text) })).unwrap();
    let blocked = Op::SetStatus {
        id,
        status: Status::Blocked,
        comment: Some("[@Hubie](ar-mention:bot/hubie) which plumage?".into()),
    };
    me(disk.hub(), private(blocked)).unwrap();
    // The status itself goes; its words don't.
    let sent = disk.hub().pending_effects("linear").unwrap();
    assert!(sent.iter().all(|effect| effect.kind == "issue.update"), "{sent:?}");
    // The same words in public are another comment, and the one Linear answers for.
    me(disk.hub(), private(Op::Comment { id, text: "Done".into() })).unwrap();
    me(disk.hub(), Op::Comment { id, text: "Done".into() }).unwrap();
    disk.kept_here();

    disk.restart();
    let task = super::task_of(disk.hub(), "i-1");
    let create = disk.hub().pending_effects("linear").unwrap();
    let create = create.iter().find(|effect| effect.kind == "comment.create").unwrap();
    let push: CommentCreate = serde_json::from_value(create.payload.clone()).unwrap();
    let remote_id = push.remote_id(create).to_string();
    let mut pull = super::page(Vec::new());
    pull.comments.push(super::comment(&remote_id, "i-1", Some("u-ada"), "Done"));
    super::store(disk.hub(), pull);
    let ack = LinearEditAction::CommentCreated { create: push, remote: RemoteId { id: Some(remote_id), url: None } };
    disk.hub().apply(&super::connector(), &ack).unwrap();
    let comments: Vec<_> = super::history(disk.hub(), &task)
        .into_iter()
        .filter_map(|entry| match entry.change {
            Change::Comment { private, remote, .. } => Some((private, remote.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(comments, [(true, false), (true, false), (true, false), (true, false), (false, true)]);

    // A private one can't be rewritten as a comment on Linear.
    let rows = disk.hub().read(|read| read.all::<crate::data::HistoryEntry>()).unwrap();
    let row = rows.iter().find(|row| matches!(row.entry.change, Change::Comment { private: true, .. })).unwrap();
    let edit = LinearEditAction::EditComment { task: id, n: row.n, body: "Plumage again".into() };
    assert!(disk.hub().apply(&DataActor::Operator, &edit).is_err());
    disk.kept_here();
}

#[test]
fn a_private_comment_needs_no_connection_and_a_local_ticket_has_none() {
    let (disk, id) = linear();
    let me = |op: Op| {
        let action = TaskAction::new(Role::Operator, op);
        disk.hub().apply(&DataActor::Operator, &action).map(|_| action.take().unwrap())
    };
    super::disable_team(disk.hub());
    assert!(me(Op::Comment { id, text: "Public".into() }).is_err());
    me(private(Op::Comment { id, text: "Plumage".into() })).unwrap();
    let new = crate::NewTask { title: "Local".into(), ..crate::NewTask::default() };
    let local = me(Op::Create(new)).unwrap().0.created.unwrap();
    let (applied, _) = me(private(Op::Comment { id: local, text: "Hi".into() })).unwrap();
    assert!(matches!(applied.entries[0].1.change, Change::Comment { private: false, .. }));
    assert!(me(private(Op::Delete { id: local, with_subtasks: false })).is_err(), "only words are private");
    disk.kept_here();
}

/// What each of those who hear of `op` by `role` is told.
fn told(hub: &Hub, role: Role, op: Op) -> Vec<String> {
    use crate::sync::Effect;
    let actor = crate::data::actor(&role);
    let action = TaskAction::new(role, op);
    hub.apply(&actor, &action).unwrap();
    let (applied, tasks) = action.take().unwrap();
    let text = |effect: Effect| match effect {
        Effect::Deliver { text, .. }
        | Effect::AnswerComment { text, .. }
        | Effect::BotComment { text, .. }
        | Effect::Notify { text, .. }
        | Effect::ReviewRound { text, .. }
        | Effect::ReviewDeliver { text, .. }
        | Effect::ReviewDeliverQuiet { text, .. }
        | Effect::ReviewBatch { text, .. }
        | Effect::ReviewNotify { text, .. } => Some(text),
        _ => None,
    };
    crate::sync::effects(&tasks, &applied).into_iter().filter_map(text).collect()
}

const ON_LINEAR: &str =
    "This is private: it stays in Agent Hub. Don't quote it or mention it in anything posted on Linear.";
const ON_GITHUB: &str =
    "This is private: it stays in Agent Hub. Don't quote it or mention it in anything posted on GitHub.";

#[test]
fn those_who_hear_of_a_private_ticket_comment_are_the_same_and_are_told() {
    let (disk, id) = linear();
    let hub = disk.hub();
    crate::participants::store_bot(hub, "hubie", "Hubie");
    crate::participants::store_bot(hub, "watcher", "Watcher");
    let thread = crate::ThreadRef { repo: "/demo".into(), id: "worker".into() };
    let ops =
        [Op::SetWatcher { id, party: Party::Bot { id: "watcher".into() }, watch: true }, Op::Start { id, thread }];
    for op in ops {
        told(hub, Role::App, op);
    }
    let text = "[@Hubie](ar-mention:bot/hubie) which way?";
    let public = told(hub, Role::Operator, Op::Comment { id, text: text.into() });
    let private_ones = told(hub, Role::Operator, private(Op::Comment { id, text: text.into() }));
    assert_eq!(public.len(), 3, "the worker, the mentioned bot and the watcher: {public:?}");
    assert_eq!(private_ones.len(), 3);
    assert!(public.iter().all(|text| !text.contains("private")), "{public:?}");
    assert!(private_ones.iter().all(|text| text.contains(ON_LINEAR)), "{private_ones:?}");
    // Blocked waiting on a bot, its private answer goes on the same way.
    let block = |text: &str| Op::SetStatus { id, status: Status::Blocked, comment: Some(text.into()) };
    let asked = told(hub, Role::Operator, private(block(text)));
    assert!(asked.iter().any(|text| text.contains("is blocked waiting on you") && text.contains(ON_LINEAR)));
    let answered = told(hub, bot(), Op::Comment { id, text: "This way".into() });
    assert!(answered.iter().any(|text| text.contains("answered on") && text.contains(ON_LINEAR)), "{answered:?}");

    // A worker that starts now reads which were.
    let tasks = hub.read(crate::data::load).unwrap();
    let history = crate::data::rows_of(id, &super::history(hub, &super::task_of(hub, "i-1")));
    let files = crate::FileStore::new(disk.path.with_file_name("files"));
    let first = crate::sync::task_message(&tasks, id, &files, &history, None).unwrap();
    assert_eq!(first.matches(" (private):\n").count(), 3, "{first}");
    assert!(first.contains("What's marked private stays in Agent Hub."), "{first}");
}

#[test]
fn those_who_hear_of_a_private_comment_on_a_pull_request_are_told() {
    let disk = Disk::new();
    let hub = disk.hub();
    let id = connected(hub);
    crate::participants::store_bot(hub, "hubie", "Hubie");
    told(hub, Role::Operator, Op::AddReviewer { id, party: Party::Bot { id: "hubie".into() }, note: None });
    let on_it = |text: &str| comment_op(id, None, text);
    assert_eq!(told(hub, Role::Operator, on_it("Hi")).iter().filter(|text| text.contains(ON_GITHUB)).count(), 0);
    let heard = told(hub, Role::Operator, private(on_it("Hi")));
    assert_eq!(heard.len(), 1);
    assert!(heard[0].contains(ON_GITHUB), "{heard:?}");

    // A round says it of each, or once of them all.
    let lines = || vec![line("Rename this", false), line("Plumage", true)];
    say(hub, Role::Operator, round(id, Verdict::ChangesRequested, lines(), Vec::new())).unwrap();
    let text = crate::sync::answer_message(&review(hub, id), 0, false);
    assert!(text.contains("(thread 3, private): Plumage") && text.contains("(thread 2): Rename this"), "{text}");
    assert!(text.contains("What's marked private stays in Agent Hub."), "{text}");
    say(hub, Role::Operator, round(id, Verdict::Commented, vec![line("Plumage", true)], Vec::new())).unwrap();
    let text = crate::sync::answer_message(&review(hub, id), 0, false);
    assert!(text.contains("(thread 4): Plumage") && text.contains(ON_GITHUB), "{text}");
}
