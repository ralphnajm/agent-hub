//! A ticket's one review, as a pull request: it stays open through updates,
//! its comments are threads, and approving it merges its branch. Reviews
//! are their own records, on a ticket or, when the work has none, on the
//! thread that asked.

use std::path::PathBuf;

use ar_agents::AgentKind;

use crate::model::{
    Actor, AgentSpec, Assignee, LineComment, LineRange, Party, PullRequestChange, PullRequestFile, PullRequestSnapshot,
    PullRequestState, ReviewAnswer, ReviewRequest, Status, Task, TaskId, ThreadRef, Verdict,
};
use crate::permissions::Role;
use crate::pull_request::{
    NewPullRequest, PullRequest, PullRequestId, PullRequestOn, PullRequestRef, PullRequestStatus, Reviewer,
};
use crate::pull_request_threads::Texts;
use crate::tasks::{NewTask, Op, Refused, Tasks};
use ar_store::threads::{Participant, Participants, ThreadMeta};

fn repo() -> PathBuf {
    PathBuf::from("/work/app")
}

fn thread(id: &str) -> ThreadRef {
    ThreadRef { repo: repo(), id: id.into() }
}

fn worker() -> Role {
    Role::Agent { thread: thread("a") }
}

/// A ticket an agent works on in thread `a`.
fn ticket(tasks: &mut Tasks) -> TaskId {
    ticket_for(tasks, Assignee::Unassigned)
}

/// A ticket an agent works on, for `assignee` (or, unassigned, the operator who makes it).
fn ticket_for(tasks: &mut Tasks, assignee: Assignee) -> TaskId {
    let agent = Some(AgentSpec { kind: AgentKind::Claude, model: None, effort: None });
    let new =
        NewTask { title: "Fix login".into(), repo: Some(repo()), agent, assignee, ready: true, ..NewTask::default() };
    let id = tasks.apply(&Role::Operator, Op::Create(new), 1).unwrap().created.unwrap();
    tasks.apply(&Role::Operator, Op::Start { id, thread: thread("a") }, 2).unwrap();
    id
}

/// What the work on the branch `fix` shows at `head`: `files` as (path, blob).
fn snapshot(head: &str, files: &[(&str, &str)]) -> PullRequestSnapshot {
    PullRequestSnapshot {
        base: "base0".into(),
        head: head.into(),
        branch: Some("fix".into()),
        base_branch: Some("main".into()),
        files: files
            .iter()
            .map(|(path, blob)| PullRequestFile { path: (*path).into(), blob: (*blob).into() })
            .collect(),
        commits: Vec::new(),
        at: 0,
    }
}

fn request(summary: &str, snapshot: Option<PullRequestSnapshot>) -> NewPullRequest {
    NewPullRequest {
        title: "Login fix".into(),
        request: ReviewRequest { summary: summary.into(), snapshot, ..ReviewRequest::default() },
        ..NewPullRequest::default()
    }
}

fn ask_as(
    tasks: &mut Tasks,
    role: &Role,
    summary: &str,
    snapshot: Option<PullRequestSnapshot>,
    texts: &[(&str, &str)],
    at: i64,
) -> PullRequestId {
    let texts: Texts = texts.iter().map(|(path, text)| ((*path).to_owned(), (*text).to_owned())).collect();
    let op = Op::RequestReview { review: request(summary, snapshot), texts };
    tasks.apply(role, op, at).unwrap().review.expect("a review")
}

fn ask(
    tasks: &mut Tasks,
    summary: &str,
    snapshot: Option<PullRequestSnapshot>,
    texts: &[(&str, &str)],
    at: i64,
) -> PullRequestId {
    ask_as(tasks, &worker(), summary, snapshot, texts, at)
}

/// A review of `work`'s work, asked (or asked again) by `role`: a bot
/// (an agent working for a bot has no `pull_request_open`).
fn ask_work_as(
    tasks: &mut Tasks,
    role: &Role,
    work: TaskId,
    summary: &str,
    snapshot: Option<PullRequestSnapshot>,
    at: i64,
) -> PullRequestId {
    let new = NewPullRequest { ticket: Some(work), ..request(summary, snapshot) };
    tasks.apply(role, Op::RequestReview { review: new, texts: Texts::new() }, at).unwrap().review.expect("a review")
}

fn on_line(path: &str, line: u32, code: &str, text: &str) -> LineComment {
    LineComment {
        path: path.into(),
        line: Some(line),
        end_line: None,
        old_side: false,
        start_old_side: None,
        text: text.into(),
        code: Some(code.into()),
        from: None,
        private: false,
    }
}

fn answer(verdict: Verdict, comment: Option<&str>, line_comments: Vec<LineComment>) -> ReviewAnswer {
    ReviewAnswer { verdict, comment: comment.map(str::to_owned), line_comments, replies: Vec::new() }
}

fn the(tasks: &Tasks, id: PullRequestId) -> &PullRequest {
    tasks.review(id).unwrap()
}

fn review(tasks: &Tasks, id: PullRequestId) -> &ReviewRequest {
    &the(tasks, id).request
}

fn state(tasks: &Tasks, id: PullRequestId) -> PullRequestState {
    the(tasks, id).state()
}

fn say(id: PullRequestId, thread: Option<u64>, text: Option<&str>, resolve: Option<bool>) -> Op {
    Op::ReviewComment { id, thread, text: text.map(str::to_owned), resolve, path: None, lines: None, code: None }
}

fn events(tasks: &Tasks, id: PullRequestId) -> Vec<&PullRequestChange> {
    review(tasks, id).timeline.iter().map(|event| &event.what).collect()
}

#[test]
fn a_review_is_its_own_record_on_its_ticket_never_a_task() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    assert_eq!(tasks.get(work).unwrap().status, Status::InDevelopment);
    let id = ask(&mut tasks, "Fixed the redirect", None, &[], 3);
    assert_eq!(id, PullRequestId(1));
    assert_eq!(id.to_string(), "PR-1");
    let review = the(&tasks, id);
    assert_eq!(review.on, PullRequestOn::Ticket { ticket: work });
    assert_eq!(
        (review.requester.clone(), review.reviewers.clone()),
        (Some(thread("a")), vec![Reviewer::first(Party::operator())])
    );
    // Requesting it moves the ticket into review; no task is made.
    assert_eq!(tasks.get(work).unwrap().status, Status::InReview);
    assert_eq!(tasks.all().map(|task| task.id).collect::<Vec<_>>(), [work]);
    assert_eq!(tasks.children(work).count(), 0);
    // It waits on the operator through its ticket.
    assert_eq!(tasks.waiting_on_operator(|_| false).iter().map(|task| task.id).collect::<Vec<_>>(), [work]);
    // The next one is r2, and a new ticket still takes the next task id.
    let new = NewTask { title: "Other".into(), repo: Some(repo()), ..NewTask::default() };
    let other = tasks.apply(&Role::Operator, Op::Create(new), 4).unwrap().created.unwrap();
    assert_eq!(other, TaskId(work.0 + 1));
    assert_eq!(tasks.next_review_number(), 2);
}

#[test]
fn requesting_changes_keeps_the_review_open_and_the_next_request_updates_it() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed the redirect", None, &[], 3);
    assert_eq!(state(&tasks, id), PullRequestState::WaitingOnReviewer);
    assert!(the(&tasks, id).awaits_reviewer());

    let changes = answer(Verdict::ChangesRequested, Some("Nearly"), vec![on_line("a.rs", 2, "two", "Why?")]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: changes }, 4).unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::ChangesRequested);
    assert_eq!(the(&tasks, id).status, PullRequestStatus::Open);
    assert!(!the(&tasks, id).awaits_reviewer());
    // Changes requested: the ticket is back in development.
    assert_eq!(tasks.get(work).unwrap().status, Status::InDevelopment);
    assert_eq!(review(&tasks, id).threads.len(), 1);

    // The agent asks again: the same review, waiting on its reviewer.
    let again = ask(&mut tasks, "Explained it", None, &[], 5);
    assert_eq!(again, id);
    assert_eq!(tasks.reviews_of(work).len(), 1, "one open review a ticket");
    assert_eq!(state(&tasks, id), PullRequestState::WaitingOnReviewer);
    assert_eq!(tasks.get(work).unwrap().status, Status::InReview);
    assert_eq!(
        events(&tasks, id),
        [
            &PullRequestChange::Requested { version: None },
            &PullRequestChange::Submitted {
                remote: None,
                verdict: Verdict::ChangesRequested,
                comment: Some("Nearly".into()),
                threads: vec![1],
                round: Some(vec![crate::model::SubmittedComment { thread: 1, index: 0 }]),
                edited: None,
                private: false,
            },
            &PullRequestChange::Updated { version: None, changed: vec![] },
            &PullRequestChange::Comment {
                remote: None,
                text: "Explained it".into(),
                edited: None,
                deleted: false,
                private: false
            },
        ]
    );
    // What it first said stays its summary.
    assert_eq!(review(&tasks, id).summary, "Fixed the redirect");
    // A submitted comment answers their request without ending the pull request.
    let note = answer(Verdict::Commented, Some("One more thing"), vec![]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: note }, 6).unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::Open);
    assert!(!the(&tasks, id).awaits_operator());
    let nothing = answer(Verdict::Commented, None, vec![]);
    assert!(tasks.apply(&Role::Operator, Op::Answer { id, answer: nothing }, 6).is_err());
}

#[test]
fn a_thread_shows_the_review_it_asked_for_open_or_last() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    assert!(tasks.review_asked_by(&thread("a")).is_none());
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    assert_eq!(tasks.review_asked_by(&thread("a")).map(|review| review.id), Some(id));
    assert!(tasks.review_asked_by(&thread("b")).is_none(), "another thread asked for none");
    // Answered, it's still the one it had, with its own state.
    tasks.apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::Approved, None, vec![]) }, 4).unwrap();
    let shown = tasks.review_asked_by(&thread("a")).unwrap();
    assert_eq!((shown.id, shown.state()), (id, PullRequestState::Approved));
}

#[test]
fn approving_and_closing_end_the_review() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    tasks
        .apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::Approved, Some("Good"), vec![]) }, 4)
        .unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::Approved);
    assert_eq!(the(&tasks, id).status, PullRequestStatus::Closed);
    assert_eq!(tasks.get(work).unwrap().status, Status::Done, "no branch of its own: approved is done");
    // It takes no more threads on its files from agents; the operator still posts theirs.
    let on_file = Op::ReviewComment {
        id,
        thread: None,
        text: Some("Late".into()),
        resolve: None,
        path: Some("a.rs".into()),
        lines: Some(LineRange::one(false, 1)),
        code: None,
    };
    // A closing comment isn't a thread to answer in.
    assert_eq!(review(&tasks, id).threads, Vec::new());
    assert!(tasks.apply(&worker(), on_file.clone(), 5).is_err());
    tasks.apply(&Role::Operator, on_file, 5).unwrap();
    tasks.apply(&Role::Operator, say(id, Some(1), Some("And this"), None), 5).unwrap();
    assert_eq!(review(&tasks, id).threads[0].comments.len(), 2);
    assert_eq!(state(&tasks, id), PullRequestState::Approved, "posting doesn't open it again");

    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::Closed, None, vec![]) }, 4).unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::Closed);
    assert!(
        tasks.apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::Approved, None, vec![]) }, 5).is_err()
    );
    // The ticket can have another one after that, and the earlier one is history.
    let next = ask(&mut tasks, "Fixed, differently", None, &[], 6);
    assert_ne!(next, id);
    assert_eq!(tasks.review_of(work).map(|review| review.id), Some(next));
    assert_eq!(tasks.earlier_reviews_of(work).iter().map(|review| review.id).collect::<Vec<_>>(), [id]);
}

#[test]
fn cancelling_the_ticket_cancels_its_open_review_and_deleting_it_hides_it() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    tasks.apply(&Role::Operator, Op::SetStatus { id: work, status: Status::Cancelled, comment: None }, 4).unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::Closed);
    assert_eq!(events(&tasks, id).last(), Some(&&PullRequestChange::Cancelled));

    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    tasks.apply(&Role::Operator, Op::Delete { id: work, with_subtasks: false }, 4).unwrap();
    assert_eq!(tasks.review(id), None);
    assert_eq!(tasks.reviews().count(), 0);
    tasks.apply(&Role::Operator, Op::Restore { id: work, with_subtasks: false }, 5).unwrap();
    assert_eq!(tasks.review(id).map(|review| review.id), Some(id), "it comes back with its ticket");
}

#[test]
fn a_review_of_work_on_no_ticket_is_on_the_thread_that_asked() {
    let mut tasks = Tasks::default();
    let chat = Role::Agent { thread: thread("chat") };
    let id = ask_as(&mut tasks, &chat, "Tidied the docs", None, &[], 3);
    let review = the(&tasks, id);
    assert_eq!(review.on, PullRequestOn::Thread { thread: thread("chat") });
    assert_eq!((review.ticket(), review.repo.clone()), (None, Some(repo())));
    // No ticket is made for it; it waits on the operator by itself.
    assert_eq!(tasks.all().count(), 0);
    assert_eq!(tasks.waiting_on_operator(|_| false), Vec::<&Task>::new());
    assert_eq!(tasks.thread_reviews_waiting_on_operator().iter().map(|review| review.id).collect::<Vec<_>>(), [id]);
    assert_eq!(tasks.requester(id), Some(thread("chat")));

    // Changes requested, the thread asks again: the same review.
    let changes = answer(Verdict::ChangesRequested, Some("Shorter"), vec![]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: changes }, 4).unwrap();
    assert_eq!(tasks.thread_reviews_waiting_on_operator(), Vec::<&PullRequest>::new());
    assert_eq!(ask_as(&mut tasks, &chat, "Shortened", None, &[], 5), id);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::Approved, None, vec![]) }, 6).unwrap();
    assert_eq!((state(&tasks, id), the(&tasks, id).status), (PullRequestState::Approved, PullRequestStatus::Closed));
    // Over, another request from the thread opens another.
    assert_eq!(ask_as(&mut tasks, &chat, "More docs", None, &[], 7), PullRequestId(2));

    // Asked for by no thread on no ticket, it isn't anywhere: refused.
    let nowhere = Op::RequestReview { review: request("Look", None), texts: Texts::new() };
    assert!(matches!(tasks.apply(&Role::Operator, nowhere, 8), Err(Refused::Invalid(_))));
}

#[test]
fn the_task_ids_a_review_had_still_name_it() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    // As the migration that made reviews records left them: its task ids are aliases.
    tasks.review_records_mut().get_mut(&id).unwrap().request.aliases = vec![TaskId(71), TaskId(57)];
    for name in ["r1", "t71", "t57"] {
        let name: PullRequestRef = name.parse().unwrap();
        assert_eq!(tasks.review_named(name).map(|review| review.id), Some(id), "{name}");
    }
    assert_eq!(tasks.review_named("t2".parse().unwrap()), None);
    assert_eq!(tasks.review_named("r9".parse().unwrap()), None);
    assert!("x1".parse::<PullRequestRef>().is_err());
}

#[test]
fn threads_take_replies_and_are_resolved_by_either_side_and_reopened_by_a_reply() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    let changes = answer(Verdict::ChangesRequested, None, vec![on_line("a.rs", 2, "two", "Why?")]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: changes }, 4).unwrap();

    tasks.apply(&worker(), say(id, Some(1), Some("Because of the redirect"), Some(true)), 5).unwrap();
    let thread = review(&tasks, id).thread(1).unwrap();
    assert_eq!(
        thread.comments.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
        ["Why?", "Because of the redirect"]
    );
    assert_eq!(thread.comments[1].by, Actor::Agent { thread: self::thread("a") });
    assert!(thread.resolved);
    assert_eq!(review(&tasks, id).open_threads().count(), 0);
    // Opening it again takes a reply: on its own, `resolve: false` is refused.
    assert!(tasks.apply(&Role::Operator, say(id, Some(1), None, Some(false)), 6).is_err());
    assert!(review(&tasks, id).thread(1).unwrap().resolved);
    // The reviewer replies, which opens it again.
    tasks.apply(&Role::Operator, say(id, Some(1), Some("Not convinced"), None), 6).unwrap();
    assert!(!review(&tasks, id).thread(1).unwrap().resolved);
    // Either starts a thread of its own on a file's line; on the review, it's a comment.
    tasks.apply(&worker(), say(id, None, Some("Should I split this?"), None), 7).unwrap();
    let on_file = Op::ReviewComment {
        id,
        thread: None,
        text: Some("This moved".into()),
        resolve: None,
        path: Some("b.rs".into()),
        lines: Some(LineRange::one(false, 9)),
        code: None,
    };
    tasks.apply(&worker(), on_file, 7).unwrap();
    assert_eq!(review(&tasks, id).threads.len(), 2);
    assert_eq!(review(&tasks, id).thread(2).unwrap().place(), "b.rs:9");
    assert_eq!(
        events(&tasks, id)[2..],
        [
            &PullRequestChange::Resolved { thread: 1 },
            &PullRequestChange::Reopened { thread: 1 },
            &PullRequestChange::Comment {
                remote: None,
                text: "Should I split this?".into(),
                edited: None,
                deleted: false,
                private: false,
            },
            &PullRequestChange::Commented { thread: 2 },
        ]
    );
    // Nothing to say and nothing to do, or a thread that isn't there, is refused.
    assert!(tasks.apply(&worker(), say(id, Some(1), None, None), 8).is_err());
    assert!(tasks.apply(&worker(), say(id, Some(9), Some("?"), None), 8).is_err());
    assert!(tasks.apply(&worker(), say(id, None, None, Some(true)), 8).is_err());
    // A review that isn't there is refused.
    assert!(matches!(
        tasks.apply(&worker(), say(PullRequestId(9), None, Some("?"), None), 8),
        Err(Refused::NoReview(_))
    ));
}

#[test]
fn a_thread_whose_lines_changed_in_an_update_is_outdated() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let first = snapshot("h1", &[("a.rs", "a1"), ("b.rs", "b1"), ("c.rs", "c1")]);
    let id = ask(&mut tasks, "Fixed", Some(first), &[], 3);
    let comments = vec![
        on_line("a.rs", 2, "let total = count + 1;", "Off by one?"),
        on_line("a.rs", 4, "return total;", "Fine"),
        on_line("b.rs", 1, "fn unchanged() {}", "Rename it"),
        LineComment { code: None, ..on_line("c.rs", 3, "", "Written before code was kept") },
        LineComment { line: None, code: None, ..on_line("a.rs", 0, "", "The whole file reads well") },
    ];
    tasks
        .apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::ChangesRequested, None, comments) }, 4)
        .unwrap();

    // The update rewrites the first line commented on, and moves the second down.
    let second = snapshot("h2", &[("a.rs", "a2"), ("b.rs", "b1"), ("c.rs", "c2")]);
    let a = "use x;\nlet total = count;\n// why\n\nreturn total;\n";
    ask(&mut tasks, "Fixed the count", Some(second), &[("a.rs", a), ("b.rs", "fn unchanged() {}\n")], 5);
    let threads = &review(&tasks, id).threads;
    assert!(threads[0].outdated, "its line changed");
    assert_eq!(threads[0].code.as_deref(), Some("let total = count + 1;"), "shown with the code it was written on");
    assert_eq!((threads[1].outdated, threads[1].line), (false, Some(5)), "its line moved, and it with it");
    assert!(!threads[2].outdated, "its file didn't change");
    assert!(threads[3].outdated, "its file changed, and what it was on isn't known");
    assert!(!threads[4].outdated, "a thread on a whole file stays");
    let PullRequestChange::Updated { changed, .. } = events(&tasks, id)[2] else { panic!("an update") };
    assert_eq!(changed, &["a.rs".to_owned(), "c.rs".to_owned()]);
    assert_eq!(review(&tasks, id).snapshot.as_ref().unwrap().head, "h2", "it shows the new head");
    // Outdated, it still takes replies and is resolved.
    tasks.apply(&worker(), say(id, Some(1), Some("Fixed"), Some(true)), 6).unwrap();
    assert!(review(&tasks, id).thread(1).unwrap().is_settled());
}

#[test]
fn a_range_across_both_sides_moves_with_its_new_lines_or_is_outdated() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let first = snapshot("h1", &[("a.rs", "a1"), ("b.rs", "b1")]);
    let id = ask(&mut tasks, "Fixed", Some(first), &[], 3);
    let across = |path: &str, code: &str| {
        let lines = LineRange::new(true, 2, false, 2);
        LineComment::on(path.into(), Some(lines), "Why both?".into(), Some(code.into()))
    };
    let comments = vec![
        across("a.rs", "-let total = count;\n+let total = count + 1;"),
        across("b.rs", "-fn old() {}\n+fn new() {}"),
    ];
    tasks
        .apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::ChangesRequested, None, comments) }, 4)
        .unwrap();
    assert_eq!(review(&tasks, id).threads[0].place(), "a.rs:L2–R2");

    // The update moves the first range's added line down, and rewrites the second's.
    let second = snapshot("h2", &[("a.rs", "a2"), ("b.rs", "b2")]);
    let a = "use x;\n// why\nlet total = count + 1;\n";
    ask(&mut tasks, "Fixed again", Some(second), &[("a.rs", a), ("b.rs", "use y;\nfn newer() {}\n")], 5);
    let threads = &review(&tasks, id).threads;
    assert!(!threads[0].outdated, "its added line is as it was");
    assert_eq!(threads[0].lines(), Some(LineRange::new(true, 2, false, 3)), "its new side moved with it");
    assert!(threads[1].outdated, "its added line changed");
    assert_eq!(threads[1].diff_excerpt(), Some("-fn old() {}\n+fn new() {}"), "shown with the lines it was on");
}

#[test]
fn approving_work_on_a_branch_waits_for_its_merge_which_finishes_the_ticket() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), &[], 3);
    assert_eq!(review(&tasks, id).merges(), Some(("fix", "main")));
    tasks.apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::Approved, None, vec![]) }, 4).unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::Approved);
    assert!(review(&tasks, id).awaits_merge());
    assert_eq!(tasks.get(work).unwrap().status, Status::InReview, "done once the merge lands");

    // The squash didn't apply: the agent rebased and asks again, and the approval is void.
    let rebased = ask(&mut tasks, "Rebased on main", Some(snapshot("h2", &[("a.rs", "a2")])), &[], 5);
    assert_eq!(rebased, id);
    assert_eq!(state(&tasks, id), PullRequestState::WaitingOnReviewer);
    assert_eq!(review(&tasks, id).answer, None);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::Approved, None, vec![]) }, 6).unwrap();

    let merged = Op::ReviewMerged { id, commit: "0123456789abcdef".into(), subject: "Fix the login redirect".into() };
    tasks.apply(&worker(), merged.clone(), 7).unwrap();
    assert_eq!(tasks.get(work).unwrap().status, Status::Done);
    assert_eq!(state(&tasks, id), PullRequestState::Merged);
    let merge = review(&tasks, id).merged.as_ref().unwrap();
    assert_eq!((merge.short_id(), merge.subject.as_str()), ("0123456", "Fix the login redirect"));
    let last = review(&tasks, id).timeline.last().unwrap();
    assert_eq!(last.by, Actor::Agent { thread: thread("a") });
    assert!(matches!(&last.what, PullRequestChange::Merged { commit, .. } if commit == "0123456789abcdef"));
    // Once.
    assert!(matches!(tasks.apply(&worker(), merged, 8), Err(Refused::Invalid(_))));
    // What it showed stays pinned.
    assert_eq!(review(&tasks, id).snapshot.as_ref().unwrap().head, "h2");
}

#[test]
fn an_open_approval_takes_comments_and_is_withdrawn_by_a_request_for_changes() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), &[], 3);
    for (at, first) in [(4, true), (5, false)] {
        let op = Op::Answer { id, answer: answer(Verdict::Approved, None, vec![]) };
        let applied = tasks.apply(&Role::Operator, op, at).unwrap();
        assert!(matches!(applied.reviews[0].2, crate::pull_request::PullRequestNews::Answered {
            verdict: Verdict::Approved, ask_to_merge,
        } if ask_to_merge == first));
    }
    let approved = the(&tasks, id);
    assert!(approved.is_open() && approved.awaits_agent_merge() && !approved.awaits_operator());
    tasks.apply(&Role::Operator, say(id, None, Some("One more thing"), None), 6).unwrap();
    let changes = answer(Verdict::ChangesRequested, Some("Don't merge yet"), vec![]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: changes }, 7).unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::ChangesRequested);
    assert!(!the(&tasks, id).awaits_agent_merge());
    assert_eq!(tasks.get(work).unwrap().status, Status::InDevelopment);
}

#[test]
fn a_pull_request_only_waits_on_reviewers_who_havent_answered() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), &[], 3);
    let party = Party::Bot { id: "helper".into() };
    tasks.apply(&Role::Operator, add_reviewer(id, party.clone(), None), 4).unwrap();
    let approval = answer(Verdict::Approved, None, vec![]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: approval }, 5).unwrap();
    let approved = the(&tasks, id);
    assert_eq!(approved.reviewer(&Party::operator()).unwrap().answer, Some(Verdict::Approved));
    assert!(!approved.awaits_operator());
    assert!(approved.awaits(&party));
    let round = answer(Verdict::Commented, Some("A follow-up"), vec![]);
    tasks.apply(&Role::Bot { id: "helper".into() }, Op::Answer { id, answer: round }, 6).unwrap();
    assert_eq!(the(&tasks, id).reviewer(&party).unwrap().answer, Some(Verdict::Commented));
    assert!(!the(&tasks, id).awaits_reviewer());
    ask(&mut tasks, "Fixed again", Some(snapshot("h2", &[("a.rs", "a2")])), &[], 7);
    assert!(the(&tasks, id).awaits(&party));
    assert!(the(&tasks, id).awaits_operator());
}

#[test]
fn work_merged_without_an_answer_closes_its_review_as_merged() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), &[], 3);
    // The operator asks for the merge without reviewing.
    let unreviewed = answer(Verdict::Merge, None, vec![]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: unreviewed.clone() }, 4).unwrap();
    assert!(review(&tasks, id).awaits_merge());
    assert_eq!(tasks.get(work).unwrap().status, Status::InReview);
    assert_eq!(
        the(&tasks, id).reviewer(&Party::operator()).unwrap().answer,
        Some(Verdict::Approved),
        "Merge is their go-ahead"
    );
    let merged = |id| Op::ReviewMerged { id, commit: "abcdef0123".into(), subject: "Fix".into() };
    tasks.apply(&worker(), merged(id), 5).unwrap();
    assert_eq!((state(&tasks, id), tasks.get(work).unwrap().status), (PullRequestState::Merged, Status::Done));

    // The app finds an open review's work on the base branch: the review follows the branch.
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), &[], 3);
    tasks.apply(&Role::App, merged(id), 4).unwrap();
    assert_eq!((state(&tasks, id), tasks.get(work).unwrap().status), (PullRequestState::Merged, Status::Done));
    assert_eq!(the(&tasks, id).status, PullRequestStatus::Closed);
    // Nobody asked for the merge in the app: the timeline only says it was merged.
    assert_eq!(
        events(&tasks, id)[1..],
        [&PullRequestChange::Merged { commit: "abcdef0123".into(), subject: "Fix".into() }]
    );
    assert!(review(&tasks, id).snapshot.is_some(), "its diff is still there to show");

    // A review of work with no branch of its own has nothing to merge.
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    assert!(tasks.apply(&Role::Operator, Op::Answer { id, answer: unreviewed }, 4).is_err());
}

#[test]
fn an_agent_records_the_answer_the_user_gave_in_its_conversation() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    // Not without the user's words, and not a review of its own.
    let bare = answer(Verdict::Approved, None, vec![]);
    assert!(matches!(tasks.apply(&worker(), Op::Answer { id, answer: bare }, 4), Err(Refused::NotAllowed(_))));
    let comments = answer(Verdict::Commented, Some("Looks odd"), vec![]);
    assert!(tasks.apply(&worker(), Op::Answer { id, answer: comments }, 4).is_err());

    let said = answer(Verdict::Approved, Some("\"Ok you can commit to main\""), vec![]);
    tasks.apply(&worker(), Op::Answer { id, answer: said }, 5).unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::Approved);
    assert_eq!(tasks.get(work).unwrap().status, Status::Done);
    let last = review(&tasks, id).timeline.last().unwrap();
    // The timeline says who recorded it, and what the user said.
    assert_eq!(last.by, Actor::Agent { thread: thread("a") });
    assert_eq!(
        last.what,
        PullRequestChange::Submitted {
            remote: None,
            verdict: Verdict::Approved,
            comment: Some("\"Ok you can commit to main\"".into()),
            threads: vec![],
            round: Some(vec![]),
            edited: None,
            private: false,
        }
    );

    // Closing without merging says why, and leaves the ticket where it is.
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), &[], 3);
    let closed = answer(Verdict::Closed, Some("\"Drop it, t9 replaces this\""), vec![]);
    tasks.apply(&worker(), Op::Answer { id, answer: closed }, 4).unwrap();
    assert_eq!(state(&tasks, id), PullRequestState::Closed);
    assert!(!review(&tasks, id).awaits_merge());
    assert_eq!(tasks.get(work).unwrap().status, Status::InReview);
}

#[test]
fn a_bot_can_answer_a_review_requested_from_another_bot() {
    let mut tasks = Tasks::default();
    let reviewer = vec![Reviewer::first(Party::Bot { id: "owner".into() })];
    let other = Role::Bot { id: "reviewer".into() };
    let asker = Role::Bot { id: "planner".into() };
    let work = ticket_for(&mut tasks, Assignee::Bot { id: "owner".into() });
    let id = ask_work_as(&mut tasks, &asker, work, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), 3);
    // The review waits on the bot whose ticket it is, not on the operator.
    assert_eq!(the(&tasks, id).reviewers, reviewer);
    assert_eq!(tasks.waiting_on_operator(|_| false), Vec::<&Task>::new());

    let changes = answer(Verdict::ChangesRequested, None, vec![on_line("a.rs", 1, "x", "Name it")]);
    tasks.apply(&other, Op::Answer { id, answer: changes }, 4).unwrap();
    tasks.apply(&worker(), say(id, Some(1), Some("Named"), None), 5).unwrap();
    tasks.apply(&other, say(id, Some(1), None, Some(true)), 6).unwrap();
    assert!(review(&tasks, id).thread(1).unwrap().resolved);
    ask_work_as(&mut tasks, &asker, work, "Named it", Some(snapshot("h2", &[("a.rs", "a2")])), 7);
    assert_eq!(the(&tasks, id).reviewers, reviewer);
    tasks.apply(&other, Op::Answer { id, answer: answer(Verdict::Approved, None, vec![]) }, 8).unwrap();
    assert!(review(&tasks, id).awaits_merge());
    assert_eq!(tasks.get(work).unwrap().status, Status::InReview);
}

#[test]
fn a_reviewer_who_isnt_its_owner_still_moves_the_ticket_through_the_review() {
    let mut tasks = Tasks::default();
    let work = ticket_for(&mut tasks, Assignee::Bot { id: "owner".into() });
    let reviewer = Role::Bot { id: "reviewer".into() };
    let asker = Role::Bot { id: "planner".into() };
    let id = ask_work_as(&mut tasks, &asker, work, "Fixed", None, 3);
    assert_eq!(tasks.get(work).unwrap().status, Status::InReview);
    // The review integration moves it: changes requested take it back into development…
    let changes = answer(Verdict::ChangesRequested, Some("Nearly"), vec![]);
    tasks.apply(&reviewer, Op::Answer { id, answer: changes }, 4).unwrap();
    assert_eq!(tasks.get(work).unwrap().status, Status::InDevelopment);
    // …and approving it finishes it.
    ask_work_as(&mut tasks, &asker, work, "Done now", None, 5);
    tasks.apply(&reviewer, Op::Answer { id, answer: answer(Verdict::Approved, None, vec![]) }, 6).unwrap();
    assert_eq!(tasks.get(work).unwrap().status, Status::Done);
}

#[test]
fn only_the_app_pins_what_an_old_review_showed_or_hands_it_to_another_thread() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    let pin = |head: &str| Op::PinReview { id, snapshot: snapshot(head, &[("a.rs", "a1")]) };
    assert!(tasks.apply(&worker(), pin("h1"), 4).is_err());
    tasks.apply(&Role::App, pin("h1"), 4).unwrap();
    // What was pinned stays.
    tasks.apply(&Role::App, pin("h2"), 5).unwrap();
    assert_eq!(review(&tasks, id).snapshot.as_ref().unwrap().head, "h1");

    let hand = Op::ReviewRequester { id, thread: thread("merger") };
    assert!(tasks.apply(&worker(), hand.clone(), 6).is_err());
    tasks.apply(&Role::App, hand, 6).unwrap();
    assert_eq!(tasks.requester(id), Some(thread("merger")));
}

/// A thread's record, started by `starter`.
fn thread_started_by(id: &str, starter: Participant) -> ThreadMeta {
    let mut meta: ThreadMeta = serde_json::from_value(serde_json::json!({
        "id": id, "agent": "claude", "title": id, "created": 1, "updated": 1
    }))
    .unwrap();
    meta.participants = Participants::started_by(starter);
    meta
}

fn add_reviewer(id: PullRequestId, party: Party, note: Option<&str>) -> Op {
    Op::AddReviewer { id, party, note: note.map(str::to_owned) }
}

#[test]
fn a_review_of_a_bots_ticket_asked_by_another_bot_waits_on_the_bot_until_it_adds_the_operator() {
    let mut tasks = Tasks::default();
    let hubie = Party::Bot { id: "hubie".into() };
    let work = ticket_for(&mut tasks, Assignee::Bot { id: "hubie".into() });
    let asker = Role::Bot { id: "planner".into() };
    let id = ask_work_as(&mut tasks, &asker, work, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), 3);
    // It waits on the bot, whose ticket it is, and not on the operator.
    assert_eq!(the(&tasks, id).reviewers, [Reviewer::first(hubie.clone())]);
    assert!(the(&tasks, id).awaits(&hubie));
    assert!(!the(&tasks, id).awaits_operator());
    assert_eq!(tasks.waiting_on_operator(|_| false), Vec::<&Task>::new());

    // The bot asks the operator too: it waits on both, and is on the operator's needs-you list.
    let bot = Role::Bot { id: "hubie".into() };
    tasks.apply(&bot, add_reviewer(id, Party::operator(), Some(" Your call on the API ")), 4).unwrap();
    let review = the(&tasks, id);
    assert!(review.awaits(&hubie) && review.awaits_operator());
    let added = review.reviewer(&Party::operator()).unwrap();
    assert_eq!(added.added_by, Some(Actor::Bot { id: "hubie".into() }));
    assert_eq!(added.note.as_deref(), Some("Your call on the API"));
    let note = Some("Your call on the API".to_owned());
    assert_eq!(events(&tasks, id).last(), Some(&&PullRequestChange::ReviewerAdded { party: Party::operator(), note }));
    assert_eq!(tasks.waiting_on_operator(|_| false).iter().map(|task| task.id).collect::<Vec<_>>(), [work]);
    // Once is enough.
    assert!(matches!(tasks.apply(&bot, add_reviewer(id, Party::operator(), None), 5), Err(Refused::Invalid(_))));
}

#[test]
fn the_author_cant_add_reviewers_to_its_own_review() {
    let mut tasks = Tasks::default();
    let work = ticket_for(&mut tasks, Assignee::Bot { id: "hubie".into() });
    let id = ask_work_as(&mut tasks, &Role::Bot { id: "planner".into() }, work, "Fixed", None, 3);
    let refused = tasks.apply(&worker(), add_reviewer(id, Party::operator(), Some("Look now")), 4);
    assert!(matches!(refused, Err(Refused::NotAllowed(_))), "{refused:?}");
    assert!(!the(&tasks, id).awaits_operator());
    // Nor can a bot that asked for a review itself.
    let mut own_tasks = Tasks::default();
    let bot = Role::Bot { id: "planner".into() };
    let work = ticket_for(&mut own_tasks, Assignee::Bot { id: "planner".into() });
    let own = NewPullRequest { ticket: Some(work), ..request("Mine", None) };
    let asked = Op::RequestReview { review: own, texts: Texts::new() };
    let own = own_tasks.apply(&bot, asked, 5).unwrap().review.unwrap();
    assert!(own_tasks.apply(&bot, add_reviewer(own, Party::Bot { id: "x".into() }, None), 6).is_err());
    // Anyone else can, the operator included.
    tasks.apply(&Role::Bot { id: "other".into() }, add_reviewer(id, Party::Bot { id: "x".into() }, None), 7).unwrap();
    tasks.apply(&Role::Operator, add_reviewer(id, Party::operator(), None), 8).unwrap();
    assert!(the(&tasks, id).awaits_operator());
}

#[test]
fn a_review_waits_on_whom_the_work_is_for_never_on_whom_its_author_picks() {
    // An operator-started ticket's worker: the operator.
    let mut tasks = Tasks::default();
    ticket_for(&mut tasks, Assignee::operator());
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    assert_eq!(the(&tasks, id).reviewers, [Reviewer::first(Party::operator())]);
    assert!(the(&tasks, id).awaits_operator());

    // A bot asking about its own ticket's work: whom the bot works for, the operator.
    let mut tasks = Tasks::default();
    let work = ticket_for(&mut tasks, Assignee::Bot { id: "hubie".into() });
    let own = NewPullRequest { ticket: Some(work), ..request("Mine", None) };
    let bot = Role::Bot { id: "hubie".into() };
    let id = tasks.apply(&bot, Op::RequestReview { review: own, texts: Texts::new() }, 3).unwrap().review.unwrap();
    assert_eq!(the(&tasks, id).reviewers, [Reviewer::first(Party::operator())]);

    // A thread without a ticket: whoever started it.
    for (starter, party) in [
        (Participant::Bot("hubie".into()), Party::Bot { id: "hubie".into() }),
        (Participant::Operator, Party::operator()),
    ] {
        let mut tasks = Tasks::default();
        let chat = Role::Agent { thread: thread("chat") };
        let op = Op::RequestReview { review: request("Look", None), texts: Texts::new() };
        let meta = |_: &ThreadRef| Ok(Some(thread_started_by("chat", starter.clone())));
        let id = tasks.apply_with_threads(&chat, op, 3, None, meta).unwrap().review.unwrap();
        assert_eq!(the(&tasks, id).on, PullRequestOn::Thread { thread: thread("chat") });
        assert_eq!(the(&tasks, id).reviewers, [Reviewer::first(party)]);
    }
}

#[test]
fn a_reply_to_a_resolved_thread_unresolves_it_whoever_sends_it() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    let changes = answer(Verdict::ChangesRequested, None, vec![on_line("a.rs", 2, "two", "Why?")]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: changes }, 4).unwrap();
    let bot = Role::Bot { id: "reviewer".into() };
    for (at, who) in [(5, &Role::Operator), (7, &worker()), (9, &bot)] {
        tasks.apply(&Role::Operator, say(id, Some(1), None, Some(true)), at).unwrap();
        assert!(review(&tasks, id).thread(1).unwrap().resolved);
        tasks.apply(who, say(id, Some(1), Some("One more thing"), None), at + 1).unwrap();
        assert!(!review(&tasks, id).thread(1).unwrap().resolved, "{who:?}");
        let last = review(&tasks, id).timeline.last().unwrap().clone();
        assert_eq!((last.what, last.at), (PullRequestChange::Reopened { thread: 1 }, at + 1));
    }
    // A reply that resolves it as well leaves it resolved, and a reply to an open thread is just a reply.
    tasks.apply(&worker(), say(id, Some(1), Some("Done"), Some(true)), 11).unwrap();
    assert!(review(&tasks, id).thread(1).unwrap().resolved);
    tasks.apply(&Role::Operator, say(id, Some(1), Some("Reopening"), None), 12).unwrap();
    let before = events(&tasks, id).len();
    tasks.apply(&worker(), say(id, Some(1), Some("Sure"), None), 13).unwrap();
    assert_eq!(events(&tasks, id).len(), before);
}

#[test]
fn a_comment_on_the_conversation_is_posted_at_once_and_is_no_thread_to_resolve() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    // A line comment written in Files waits for an answer; a comment on the conversation doesn't.
    let applied = tasks.apply(&Role::Operator, say(id, None, Some("  Looks close, one question  "), None), 4).unwrap();
    assert_eq!(applied.reviews.len(), 1, "posted by itself, with no answer");
    let request = review(&tasks, id);
    assert_eq!(request.threads, Vec::new(), "not a thread");
    let posted = request.timeline.last().unwrap();
    assert_eq!((posted.at, &posted.by), (4, &Actor::Operator));
    assert_eq!(
        posted.what,
        PullRequestChange::Comment {
            remote: None,
            text: "Looks close, one question".into(),
            edited: None,
            deleted: false,
            private: false,
        }
    );
    assert_eq!(request.last_activity(), Some(4));
    // It changes nothing about where the review stands.
    assert_eq!(state(&tasks, id), PullRequestState::WaitingOnReviewer);
    assert_eq!(request.answer, None);
    // It has no number: there's nothing to resolve or reply in.
    assert!(tasks.apply(&Role::Operator, say(id, Some(1), None, Some(true)), 5).is_err());
    // An answer is said with another comment, from either side.
    tasks.apply(&worker(), say(id, None, Some("Ask away"), None), 5).unwrap();
    assert_eq!(
        events(&tasks, id).last(),
        Some(&&PullRequestChange::Comment {
            remote: None,
            text: "Ask away".into(),
            edited: None,
            deleted: false,
            private: false
        })
    );
    assert_eq!(review(&tasks, id).threads, Vec::new());
    // Nothing to say is refused.
    assert!(tasks.apply(&worker(), say(id, None, Some("  "), None), 6).is_err());
    // It's still said once the review is over, as on a merged pull request.
    tasks.apply(&Role::Operator, Op::Answer { id, answer: answer(Verdict::Approved, None, Vec::new()) }, 6).unwrap();
    tasks.apply(&worker(), say(id, None, Some("Thanks"), None), 7).unwrap();
    assert_eq!(
        events(&tasks, id).last(),
        Some(&&PullRequestChange::Comment {
            remote: None,
            text: "Thanks".into(),
            edited: None,
            deleted: false,
            private: false
        })
    );
}

#[test]
fn the_review_inbox_sorts_reviews_by_who_they_wait_on() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let waiting = ask(&mut tasks, "Fixed", None, &[], 3);
    // After changes were requested, it waits on its author.
    let changes = answer(Verdict::ChangesRequested, Some("Nearly"), vec![]);
    tasks.apply(&Role::Operator, Op::Answer { id: waiting, answer: changes }, 4).unwrap();
    let inbox = tasks.review_inbox();
    assert_eq!(inbox.waiting_on_you.len(), 0);
    assert_eq!(inbox.waiting_on_others.iter().map(|review| review.id).collect::<Vec<_>>(), [waiting]);

    // Asked again, it waits on the operator.
    ask(&mut tasks, "Fixed it", None, &[], 6);
    let inbox = tasks.review_inbox();
    assert_eq!(inbox.waiting_on_you.iter().map(|review| review.id).collect::<Vec<_>>(), [waiting]);

    let approve = answer(Verdict::Approved, None, vec![]);
    tasks.apply(&Role::Operator, Op::Answer { id: waiting, answer: approve }, 7).unwrap();
    let inbox = tasks.review_inbox();
    assert_eq!(inbox.done.iter().map(|review| review.id).collect::<Vec<_>>(), [waiting]);
    assert_eq!(inbox.all().count(), 1);
}

/// A new thread on `a.rs` that says `text`.
fn say_on_file(id: PullRequestId, text: &str) -> Op {
    Op::ReviewComment {
        id,
        thread: None,
        text: Some(text.into()),
        resolve: None,
        path: Some("a.rs".into()),
        lines: None,
        code: None,
    }
}

fn edit_text(id: PullRequestId, comment: &str, text: Option<&str>) -> Op {
    Op::EditReviewComment { id, comment: comment.parse().unwrap(), text: text.map(str::to_owned) }
}

#[test]
fn an_author_rewrites_a_reviews_title_and_summary_and_the_timeline_says_so() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Old design", None, &[], 3);
    let op = Op::EditReview { id, title: Some("  New title ".into()), summary: Some("New design".into()) };
    tasks.apply(&worker(), op, 4).unwrap();
    assert_eq!((the(&tasks, id).title.as_str(), review(&tasks, id).summary.as_str()), ("New title", "New design"));
    assert_eq!(events(&tasks, id).last(), Some(&&PullRequestChange::Edited { title: true, summary: true }));
    // The same words again change nothing and say nothing.
    let count = events(&tasks, id).len();
    let again = Op::EditReview { id, title: Some("New title".into()), summary: Some("New design".into()) };
    tasks.apply(&Role::Operator, again, 5).unwrap();
    assert_eq!(events(&tasks, id).len(), count);
    // Asking again leaves the summary alone: its note is a comment.
    ask(&mut tasks, "Fixed it", None, &[], 6);
    assert_eq!(review(&tasks, id).summary, "New design");

    let empty = Op::EditReview { id, title: Some("  ".into()), summary: None };
    assert!(matches!(tasks.apply(&Role::Operator, empty, 7), Err(Refused::Invalid(_))));
    let stranger = Role::Agent { thread: thread("someone-else") };
    let op = Op::EditReview { id, title: Some("Mine".into()), summary: None };
    assert!(matches!(tasks.apply(&stranger, op, 7), Err(Refused::NotAllowed(_))));
    let bot = Role::Bot { id: "hubie".into() };
    let op = Op::EditReview { id, title: Some("Mine".into()), summary: None };
    assert!(matches!(tasks.apply(&bot, op, 7), Err(Refused::NotAllowed(_))));
    assert_eq!(the(&tasks, id).title, "New title");
}

#[test]
fn a_bot_rewrites_the_review_it_opened() {
    let mut tasks = Tasks::default();
    let bot = Role::Bot { id: "hubie".into() };
    let work = ticket(&mut tasks);
    let id = ask_work_as(&mut tasks, &bot, work, "Draft", None, 3);
    let op = Op::EditReview { id, title: None, summary: Some("Final".into()) };
    tasks.apply(&bot, op, 4).unwrap();
    assert_eq!(review(&tasks, id).summary, "Final");
    assert_eq!(events(&tasks, id).last(), Some(&&PullRequestChange::Edited { title: false, summary: true }));
}

#[test]
fn only_its_writer_edits_or_deletes_a_comment() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    tasks.apply(&Role::Operator, say_on_file(id, "Why?"), 100).unwrap();
    tasks.apply(&worker(), say(id, Some(1), Some("Because"), None), 101).unwrap();
    tasks.apply(&Role::Operator, say(id, None, Some("Overall fine"), None), 102).unwrap();

    // The operator rewrites their own comments, and an agent can't rewrite theirs.
    tasks.apply(&Role::Operator, edit_text(id, "t1.0", Some("Why this?")), 110).unwrap();
    tasks.apply(&Role::Operator, edit_text(id, "c102", Some("Fine overall")), 111).unwrap();
    let thread = review(&tasks, id).thread(1).unwrap();
    assert_eq!((thread.comments[0].text.as_str(), thread.comments[0].edited), ("Why this?", Some(110)));
    assert_eq!(thread.comments[1].edited, None);
    assert!(matches!(
        events(&tasks, id).last().unwrap(),
        PullRequestChange::Comment { text, edited: Some(111), .. } if text == "Fine overall"
    ));
    assert!(matches!(
        tasks.apply(&Role::Operator, edit_text(id, "t1.1", Some("Hm")), 112),
        Err(Refused::NotAllowed(_))
    ));
    assert!(matches!(tasks.apply(&worker(), edit_text(id, "c102", None), 112), Err(Refused::NotAllowed(_))));
    assert!(matches!(tasks.apply(&worker(), edit_text(id, "t1.0", None), 112), Err(Refused::NotAllowed(_))));
    assert!(matches!(tasks.apply(&Role::Operator, edit_text(id, "t1.0", Some(" ")), 112), Err(Refused::Invalid(_))));
    assert!(matches!(tasks.apply(&Role::Operator, edit_text(id, "t9.0", None), 112), Err(Refused::Invalid(_))));
    // An agent edits its own reply.
    tasks.apply(&worker(), edit_text(id, "t1.1", Some("Because of X")), 113).unwrap();
    assert_eq!(review(&tasks, id).thread(1).unwrap().comments[1].text, "Because of X");
}

#[test]
fn deleting_leaves_a_tombstone_unless_it_was_a_threads_only_comment() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    let on_file = |text| say_on_file(id, text);
    tasks.apply(&Role::Operator, on_file("Alone"), 100).unwrap();
    tasks.apply(&Role::Operator, on_file("Answered"), 101).unwrap();
    tasks.apply(&worker(), say(id, Some(2), Some("Reply"), None), 102).unwrap();
    tasks.apply(&Role::Operator, say(id, None, Some("Overview"), None), 103).unwrap();

    // A thread's lone comment takes the thread with it, and what refers to it.
    tasks.apply(&Role::Operator, edit_text(id, "t1.0", None), 110).unwrap();
    assert!(review(&tasks, id).thread(1).is_none());
    assert!(!events(&tasks, id).contains(&&PullRequestChange::Commented { thread: 1 }));
    // With a reply, the first comment shows "deleted" in place.
    tasks.apply(&Role::Operator, edit_text(id, "t2.0", None), 111).unwrap();
    let thread = review(&tasks, id).thread(2).unwrap();
    assert!(thread.comments[0].deleted && thread.comments[0].text.is_empty());
    assert_eq!(thread.comments[1].text, "Reply");
    assert!(matches!(tasks.apply(&Role::Operator, edit_text(id, "t2.0", None), 112), Err(Refused::Invalid(_))));
    // The reply keeps its address.
    tasks.apply(&worker(), edit_text(id, "t2.1", Some("Reply, again")), 113).unwrap();
    // An overview comment is kept as a tombstone, so the ones after it keep theirs.
    tasks.apply(&Role::Operator, say(id, None, Some("Second"), None), 103).unwrap();
    tasks.apply(&Role::Operator, edit_text(id, "c103", None), 114).unwrap();
    assert!(matches!(
        events(&tasks, id).iter().find(|what| matches!(what, PullRequestChange::Comment { .. })).unwrap(),
        PullRequestChange::Comment { deleted: true, text, .. } if text.is_empty()
    ));
    tasks.apply(&Role::Operator, edit_text(id, "c103.1", Some("Second, edited")), 115).unwrap();
}

#[test]
fn an_answers_note_can_be_rewritten_and_cleared() {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    let changes = answer(Verdict::ChangesRequested, Some("Not yet"), vec![]);
    tasks.apply(&Role::Operator, Op::Answer { id, answer: changes }, 100).unwrap();
    tasks.apply(&Role::Operator, edit_text(id, "a100", Some("Almost")), 101).unwrap();
    assert!(matches!(
        events(&tasks, id).last().unwrap(),
        PullRequestChange::Submitted { comment: Some(note), edited: Some(101), .. } if note == "Almost"
    ));
    tasks.apply(&Role::Operator, edit_text(id, "a100", None), 102).unwrap();
    assert!(matches!(events(&tasks, id).last().unwrap(), PullRequestChange::Submitted { comment: None, .. }));
}

#[test]
fn a_cancelled_review_is_not_rewritten() {
    let mut tasks = Tasks::default();
    let work = ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", None, &[], 3);
    tasks.apply(&Role::Operator, say(id, None, Some("Hello"), None), 100).unwrap();
    tasks.apply(&Role::Operator, Op::SetStatus { id: work, status: Status::Cancelled, comment: None }, 101).unwrap();
    assert!(matches!(tasks.apply(&Role::Operator, edit_text(id, "c100", Some("Bye")), 102), Err(Refused::Invalid(_))));
    let op = Op::EditReview { id, title: Some("Late".into()), summary: None };
    assert!(matches!(tasks.apply(&Role::Operator, op, 102), Err(Refused::Invalid(_))));
}

/// A review of the branch at `h1`, answered `verdict` (none: still waiting), then asked again at `h2`.
fn asked_again(verdict: Option<Verdict>, rebase_only: bool) -> (Tasks, PullRequestId, Op) {
    let mut tasks = Tasks::default();
    ticket(&mut tasks);
    let id = ask(&mut tasks, "Fixed", Some(snapshot("h1", &[("a.rs", "a1")])), &[], 3);
    if let Some(verdict) = verdict {
        tasks.apply(&Role::Operator, Op::Answer { id, answer: answer(verdict, None, vec![]) }, 4).unwrap();
    }
    let new = NewPullRequest { rebase_only, ..request("Rebased onto main", Some(snapshot("h2", &[("a.rs", "a1")]))) };
    (tasks, id, Op::RequestReview { review: new, texts: Texts::new() })
}

#[test]
fn a_clean_rebase_moves_the_review_without_asking_anybody_again() {
    // Approved by an agent's ticket on a branch: the approval stays.
    for verdict in [Some(Verdict::Approved), Some(Verdict::ChangesRequested), None] {
        let (mut tasks, id, op) = asked_again(verdict.clone(), true);
        let before = the(&tasks, id).clone();
        let ticket = before.ticket().map(|ticket| tasks.get(ticket).unwrap().status);
        let applied = tasks.apply(&worker(), op, 5).unwrap();
        let after = the(&tasks, id);
        assert_eq!(applied.review, Some(id));
        assert!(applied.reviews.is_empty(), "nobody hears of it");
        assert_eq!(after.status, before.status);
        assert_eq!(after.request.answer, before.request.answer);
        assert_eq!(after.request.waiting_on, before.request.waiting_on);
        assert_eq!(after.ticket().map(|ticket| tasks.get(ticket).unwrap().status), ticket);
        let kinds: Vec<_> = events(&tasks, id)[before.request.timeline.len()..].to_vec();
        assert!(matches!(kinds[0], PullRequestChange::Comment { text, .. } if text == "Rebased onto main"));
        assert_eq!(kinds.len(), 1, "no event but the author's note");
        assert!(!events(&tasks, id).iter().any(|event| matches!(event, PullRequestChange::Updated { .. })));
        assert_eq!(after.request.snapshot.as_ref().unwrap().head, "h2", "it shows the new head");
        assert_eq!(after.request.pin, before.request.pin, "no connector to pin it here");
    }
}

#[test]
fn a_rebase_that_changed_something_asks_again_as_before() {
    let (mut tasks, id, op) = asked_again(Some(Verdict::Approved), false);
    let applied = tasks.apply(&worker(), op, 5).unwrap();
    assert_eq!(applied.reviews.len(), 1);
    assert!(matches!(applied.reviews[0].2, crate::pull_request::PullRequestNews::Updated));
    assert_eq!(the(&tasks, id).request.answer, None, "the approval is void");
    assert_eq!(the(&tasks, id).status, PullRequestStatus::Open);
    assert!(events(&tasks, id).iter().any(|event| matches!(event, PullRequestChange::Updated { .. })));
}
