//! Every row of the work panel's state table, for the operator's own and someone else's, and what each is worked out from.

use std::path::PathBuf;

use ar_data::{Action, Hub, Refused, Tx};
use ar_store::threads::ThreadMeta;

use super::*;
use crate::TaskId;
use crate::hosted::github_edits::Waiting;
use crate::model::{
    MergeCommit, PinState, PullRequestEvent, PullRequestSnapshot, ReviewAnswer, ReviewRequest, Verdict,
};
use crate::pull_request::{HostedPullRequest, PullRequestStatus, Reviewer};
use crate::pull_request_checks::{CheckState, RepoChecks};
use crate::pull_request_git::{BehindTarget, Range};
use crate::remote::{Host, Remote};

fn ada() -> Party {
    Party::Person { id: "ada".into() }
}

fn hubie() -> Party {
    Party::Bot { id: "hubie".into() }
}

/// A local pull request ready for the operator, whose agent is there and idle.
fn yours() -> Seen {
    Seen {
        yours: true,
        your_turn: true,
        merges: true,
        agent: Some(false),
        base: Some("main".into()),
        ..Seen::default()
    }
}

/// Ada's on GitHub, which asks the operator.
fn theirs() -> Seen {
    Seen { hosted: true, yours: false, agent: None, ..yours() }
}

/// The act of the button, with a "!" before it when it's off.
fn button(seen: &Seen) -> String {
    work(seen).next.map_or_else(String::new, |next| said(&next))
}

fn said(offer: &Offer) -> String {
    format!("{}{}", if offer.off.is_some() { "!" } else { "" }, offer.act.label())
}

fn menu(seen: &Seen) -> Vec<String> {
    work(seen).more.iter().map(said).collect()
}

#[test]
fn every_row_of_the_table_has_its_state_and_button_for_yours_and_for_someone_elses() {
    type Change = fn(&mut Seen);
    let failed = || vec!["check unit failed".to_owned()];
    let running = || vec!["waiting for check unit".to_owned()];
    let rows: Vec<(Change, State, &str, &str)> = vec![
        (|s| s.ended = Some(true), State::Merged, "", ""),
        (|s| s.ended = Some(false), State::Closed, "", ""),
        (|s| s.merging = Merging::Asked, State::Merging, "!Merge", "!Merge"),
        (|s| s.merging = Merging::Failed("no".into()), State::MergeFailed("no".into()), "Retry", "Retry"),
        (|s| s.unsent = 3, State::Unsent(3), "Send back", "Send back"),
        (|s| s.draft = true, State::Draft, "", ""),
        (|s| s.conflicts = Some(vec!["a.rs".into()]), State::Conflict(vec!["a.rs".into()]), "Fix", ""),
        (|s| s.checks = Checks::Failed(vec!["check unit failed".into()]), State::ChecksFailed(failed()), "Fix", ""),
        (|s| (s.changes_requested, s.your_turn) = (true, false), State::ChangesRequested, "", ""),
        (
            |s| s.checks = Checks::Running(vec!["waiting for check unit".into()]),
            State::ChecksRunning(running()),
            "",
            "Approve",
        ),
        (|s| s.behind = 2, State::Behind(2), "Update", ""),
        (
            |s| (s.your_turn, s.waits_on) = (false, vec![Party::Bot { id: "hubie".into() }]),
            State::Waiting(vec![hubie()]),
            "",
            "",
        ),
        (|_| (), State::Ready, "Merge", "Approve"),
    ];
    for (change, state, mine, other) in &rows {
        for (seen, expected) in [(yours(), mine), (theirs(), other)] {
            let mut seen = seen;
            change(&mut seen);
            assert_eq!(work(&seen).state, *state);
            assert_eq!(button(&seen), **expected, "{state:?}, yours: {}", seen.yours);
        }
    }
    // The first that fits wins: with each one's facts added to those after it, the state is still its own.
    for (first, (_, state, ..)) in rows.iter().enumerate() {
        for mut seen in [yours(), theirs()] {
            for (change, ..) in rows[first..].iter().rev() {
                change(&mut seen);
            }
            assert_eq!(work(&seen).state, *state);
        }
    }
    let alone = branch("refund-emails", Some(false));
    assert_eq!(alone.state, State::NoPullRequest("refund-emails".into()));
    assert_eq!(alone.next.as_ref().map(said).as_deref(), Some("Create PR"));
    assert_eq!(branch("refund-emails", None).next, None);
}

#[test]
fn changes_requested_on_github_are_the_agents_to_fix_unless_it_works() {
    let seen = Seen { hosted: true, changes_requested: true, ..yours() };
    assert_eq!(button(&seen), "Fix");
    assert_eq!(button(&Seen { agent: Some(true), ..seen.clone() }), "");
    assert_eq!(button(&Seen { yours: false, ..seen }), "");
}

#[test]
fn what_the_agent_is_asked_for_needs_one_and_waits_while_it_works() {
    for seen in [
        Seen { conflicts: Some(Vec::new()), ..yours() },
        Seen { checks: Checks::Failed(Vec::new()), ..yours() },
        Seen { behind: 1, ..yours() },
    ] {
        assert_eq!(button(&Seen { agent: None, ..seen.clone() }), "");
        assert!(button(&Seen { agent: Some(true), ..seen }).starts_with('!'));
    }
}

#[test]
fn nothing_to_merge_is_approved_and_a_held_one_says_why() {
    assert_eq!(button(&Seen { merges: false, ..yours() }), "Approve");
    let held = work(&Seen { held: Some("Pinning the diff…".into()), ..yours() });
    assert_eq!(held.next, Some(Offer { act: Act::Merge, off: Some("Pinning the diff…".into()) }));
    let gated = Seen { hosted: true, stopped: Some("Can't merge yet: x".into()), ..yours() };
    assert_eq!(work(&gated).next.unwrap().off.as_deref(), Some("Can't merge yet: x"));
}

#[test]
fn the_menu_has_the_other_ways_on_and_says_why_one_is_off() {
    // Ready, the button is Merge.
    assert_eq!(menu(&yours()), ["Close"]);
    assert_eq!(menu(&Seen { reruns: Some(false), ..yours() }), ["Run checks", "Close"]);
    // Only what the gate stops can go through anyway.
    let failed = Seen { checks: Checks::Failed(Vec::new()), reruns: Some(false), behind: 2, ..yours() };
    assert_eq!(menu(&failed), ["Merge anyway", "Run checks", "Update", "Close"]);
    let running = Seen { checks: Checks::Running(Vec::new()), reruns: Some(true), ..yours() };
    assert_eq!(menu(&running), ["Merge anyway", "!Run checks", "Close"]);
    // Behind, it can merge: its agent rebases first.
    assert_eq!(menu(&Seen { behind: 2, ..yours() }), ["Merge", "Close"]);
    // Nobody merges over a conflict.
    let conflict =
        work(&Seen { conflicts: Some(Vec::new()), checks: Checks::Failed(Vec::new()), behind: 2, ..yours() });
    assert_eq!(conflict.more.iter().map(said).collect::<Vec<_>>(), ["!Merge", "Close"]);
    assert_eq!(conflict.more[0], Offer { act: Act::Merge, off: Some("It conflicts with main".into()) });
    // Waiting on a bot, Merge is here.
    let waiting = Seen { your_turn: false, waits_on: vec![hubie()], ..yours() };
    assert_eq!(menu(&waiting), ["Merge", "Close"]);
    // Someone else's: Merge beside Approve, and Approve while its checks fail or it isn't asked of the operator.
    assert_eq!(menu(&theirs()), ["Merge", "Close"]);
    let failing = Seen { checks: Checks::Failed(Vec::new()), stopped: Some("x".into()), ..theirs() };
    assert_eq!(menu(&failing), ["Approve", "!Merge", "Close"]);
    let approved = Seen { your_turn: false, approved: true, waits_on: vec![ada()], ..theirs() };
    assert_eq!((button(&approved), menu(&approved)), (String::new(), vec!["Merge".into(), "Close".into()]));
    // What's written goes first.
    assert_eq!(menu(&Seen { unsent: 1, ..theirs() }), ["Close"]);
    assert_eq!(menu(&Seen { unsent: 1, merging: Merging::Asked, ..yours() }), ["Send back", "Close"]);
    // One on its way to GitHub can't be closed too, and one that's over has nothing left to do.
    assert_eq!(menu(&Seen { merging: Merging::Asked, ..theirs() }), Vec::<String>::new());
    assert_eq!(menu(&Seen { ended: Some(true), ..yours() }), Vec::<String>::new());
}

#[test]
fn off_its_page_review_is_in_place_of_what_answers_it() {
    let chat = |seen: &Seen| {
        let work = work(seen).off_page();
        (work.next.as_ref().map_or_else(String::new, said), work.more.iter().map(said).collect::<Vec<_>>())
    };
    let shown = |next: &str, more: &[&str]| (next.to_owned(), more.iter().map(|act| (*act).to_owned()).collect());
    assert_eq!(chat(&yours()), shown("Review", &["Close"]));
    assert_eq!(chat(&theirs()), shown("Review", &["Close"]));
    let checked = Seen { checks: Checks::Running(Vec::new()), reruns: Some(true), ..theirs() };
    assert_eq!(chat(&checked), shown("Review", &["!Run checks", "Close"]));
    assert_eq!(chat(&Seen { merging: Merging::Asked, ..yours() }), shown("Review", &["Close"]));
    // Held back from an answer, it still opens, and isn't lit.
    let held = Seen { held: Some("Pinning the diff…".into()), ..yours() };
    assert_eq!(chat(&held), shown("Review", &["Close"]));
    assert_eq!(work(&held).off_page().held.as_deref(), Some("Pinning the diff…"));
    // What the agent is asked for, and what's written, stay.
    let failed = Seen { checks: Checks::Failed(Vec::new()), reruns: Some(false), behind: 2, ..yours() };
    assert_eq!(chat(&failed), shown("Fix", &["Run checks", "Update", "Close"]));
    assert_eq!(chat(&Seen { behind: 2, ..yours() }), shown("Update", &["Close"]));
    assert_eq!(chat(&Seen { unsent: 1, ..yours() }).0, "Send back");
    assert_eq!(chat(&Seen { merging: Merging::Failed("no".into()), ..yours() }).0, "Retry");
    // It waits on someone else: no button here either.
    assert_eq!(chat(&Seen { your_turn: false, waits_on: vec![hubie()], ..yours() }), shown("", &["Close"]));
}

/// A folder on `branch` with one commit, `head`, made at `time`, and an uncommitted file if it's `dirty`.
fn folder(branch: Option<&str>, head: Option<(&str, i64)>, dirty: bool) -> (WorkspaceInfo, Changes) {
    let info = WorkspaceInfo {
        folder: "/p".into(),
        root: Some("/p".into()),
        worktree_of: None,
        branch: branch.map(str::to_owned),
        base_branch: Some("main".into()),
    };
    let mut changes = Changes::default();
    changes.commits.extend(head.map(|(id, time)| ar_repo::git::Commit {
        id: id.into(),
        author: String::new(),
        email: String::new(),
        time,
        subject: "Fix login".into(),
        body: String::new(),
    }));
    if dirty {
        changes.files.push(ar_repo::files::FileChange {
            path: "a.rs".into(),
            kind: ar_repo::changes::ChangeKind::Modified,
            additions: 1,
            deletions: 0,
        });
    }
    (info, changes)
}

#[test]
fn a_chats_pull_request_is_its_threads_or_its_branchs_until_something_new_is_there() {
    let found = |reviews: &[PullRequest], of: &str, (info, changes): &(WorkspaceInfo, Changes)| {
        let thread = thread(of);
        pull_request_of(reviews.iter(), ChatWork { thread: &thread, info, changes }, |_| None).map(|id| id.0)
    };
    let open = local(vec![Party::operator()]);
    let here = folder(Some("fix"), Some(("h1", 5)), true);
    let on_main = folder(Some("main"), None, true);
    // Its own, wherever it has the work, and another chat's on the same branch.
    assert_eq!(found(std::slice::from_ref(&open), "a", &here), Some(1));
    assert_eq!(found(std::slice::from_ref(&open), "a", &on_main), Some(1));
    assert_eq!(found(std::slice::from_ref(&open), "b", &here), Some(1));
    assert_eq!(found(std::slice::from_ref(&open), "b", &on_main), None);
    // At work on another branch since, that has none; one not pinned yet has no branch to tell by.
    let other = folder(Some("next"), Some(("n1", 9)), false);
    assert_eq!(found(std::slice::from_ref(&open), "a", &other), None);
    let mut unpinned = open.clone();
    unpinned.request.snapshot = None;
    assert_eq!(found(&[unpinned], "a", &other), Some(1));
    // Merged, it stays until something new is there.
    let mut merged = open.clone();
    merged.status = PullRequestStatus::Closed;
    merged.request.merged = Some(MergeCommit { commit: "c".into(), subject: "s".into(), at: 10 });
    let clean = folder(Some("fix"), Some(("h1", 5)), false);
    assert_eq!(found(std::slice::from_ref(&merged), "a", &clean), Some(1));
    assert_eq!(found(std::slice::from_ref(&merged), "a", &here), None);
    assert_eq!(found(std::slice::from_ref(&merged), "a", &folder(Some("fix"), Some(("h2", 11)), false)), None);
    assert_eq!(
        found(std::slice::from_ref(&merged), "a", &folder(Some("fix"), Some(("h2", 9)), false)),
        Some(1),
        "rebased first"
    );
    // An open one goes first.
    let next = PullRequest { id: PullRequestId(2), ..open.clone() };
    let newer = PullRequest { id: PullRequestId(3), ..merged };
    assert_eq!(found(&[next, newer], "a", &clean), Some(2));
    // Someone else's may only share the branch's name.
    let mut ada = hosted(Actor::Person { id: "ada".into() }, Vec::new());
    (ada.on, ada.requester) = (PullRequestOn::Unlinked, None);
    assert_eq!(found(std::slice::from_ref(&ada), "a", &here), Some(1));
    assert_eq!(found(std::slice::from_ref(&ada), "a", &folder(Some("fix"), Some(("x", 5)), true)), None);
    ada.created_by = Actor::Operator;
    assert_eq!(found(&[ada], "a", &folder(Some("fix"), Some(("x", 5)), true)), Some(1));
}

#[test]
fn a_tickets_work_is_its_pull_request_or_its_agents_branch() {
    let ticket = |id: u64, status: &str| -> Task {
        let by = serde_json::json!({"type": "app"});
        let of = serde_json::json!({"id": format!("t{id}"), "title": "Fix login", "status": status, "created_by": by,
            "created": 1, "updated": 1});
        serde_json::from_value(of).unwrap()
    };
    let thread = thread("a");
    let of =
        |ticket: &Task, own: Option<&PullRequest>, here: Option<&(WorkspaceInfo, Changes)>, all: &[PullRequest]| {
            let here = here.map(|(info, changes)| ChatWork { thread: &thread, info, changes });
            of_ticket(ticket, own, here, all.iter())
        };
    let (open, done) = (ticket(1, "in_development"), ticket(1, "done"));
    let fix = folder(Some("fix"), Some(("h1", 5)), false);
    // Nothing yet: no folder, nothing in it, or what anyone may have left in the repo's own checkout.
    assert_eq!(of(&open, None, None, &[]), None);
    assert_eq!(of(&open, None, Some(&folder(Some("fix"), None, false)), &[]), None);
    let mut on_main = folder(Some("main"), None, true);
    assert_eq!(of(&open, None, Some(&on_main), &[]), None);
    on_main.0.worktree_of = Some("/other".into());
    assert_eq!(of(&open, None, Some(&on_main), &[]), Some(TicketWork::Branch), "a worktree is its agent's own");
    // A branch, while the ticket is open.
    assert_eq!(of(&open, None, Some(&fix), &[]), Some(TicketWork::Branch));
    assert_eq!(of(&done, None, Some(&fix), &[]), None);
    // Its pull request, wherever its agent is now.
    let mut own = local(vec![Party::operator()]);
    own.on = PullRequestOn::Ticket { ticket: TaskId(1) };
    let its = Some(TicketWork::PullRequest(own.id));
    let all = std::slice::from_ref(&own);
    assert_eq!(of(&open, Some(&own), None, all), its);
    assert_eq!(of(&open, Some(&own), Some(&folder(Some("next"), Some(("n1", 9)), false)), all), its);
    // The branch of another ticket's isn't this one's work, and one linked to none is.
    assert_eq!(of(&ticket(2, "in_development"), None, Some(&fix), all), None);
    let unlinked = PullRequest { on: PullRequestOn::Unlinked, ..own.clone() };
    assert_eq!(of(&open, None, Some(&fix), std::slice::from_ref(&unlinked)), its);
    // Merged, it stays until something new is there, and for good once the ticket is done.
    let mut merged = own.clone();
    merged.status = PullRequestStatus::Closed;
    merged.request.merged = Some(MergeCommit { commit: "c".into(), subject: "s".into(), at: 10 });
    let newer = folder(Some("fix"), Some(("h2", 11)), false);
    let all = std::slice::from_ref(&merged);
    assert_eq!(of(&open, Some(&merged), Some(&fix), all), its);
    assert_eq!(of(&open, Some(&merged), Some(&newer), all), Some(TicketWork::Branch));
    assert_eq!(of(&done, Some(&merged), Some(&newer), all), its);
    assert_eq!(of(&ticket(2, "in_development"), None, Some(&fix), all), None, "left on a merged branch");
}

#[test]
fn a_chat_is_asked_for_a_pull_request_from_a_branch_of_its_own() {
    let on = |branch| create_message(&folder(branch, None, true).0);
    assert!(on(Some("fix")).starts_with("Open a pull request for the work on fix. Commit what isn't committed yet,"));
    for branch in [Some("main"), None] {
        assert!(on(branch).contains("Commit it on a branch of its own, then call pull_request_open with main"));
    }
}

#[test]
fn the_state_reads_in_words() {
    let name = |party: &Party| if *party == hubie() { "Hubie".to_owned() } else { "Ada".to_owned() };
    let words = |state: State| state.words(Some("main"), name);
    assert_eq!(words(State::Unsent(1)), "1 comment not sent");
    assert_eq!(words(State::Conflict(vec!["a.rs".into(), "b.rs".into()])), "Conflicts with main: a.rs, b.rs");
    assert_eq!(words(State::ChecksFailed(vec!["check unit failed".into()])), "Checks failed: check unit failed");
    assert_eq!(words(State::Behind(1)), "1 commit behind main");
    assert_eq!(words(State::Waiting(vec![hubie(), ada()])), "Waiting on Hubie, Ada");
}

// What a pull request's state is worked out from.

fn thread(id: &str) -> ThreadRef {
    ThreadRef { repo: PathBuf::from("/p"), id: id.into() }
}

fn local(reviewers: Vec<Party>) -> PullRequest {
    PullRequest {
        id: PullRequestId(1),
        title: "Fix login".into(),
        repo: Some("/p".into()),
        on: PullRequestOn::Thread { thread: thread("a") },
        linked_from: None,
        reviewers: reviewers.into_iter().map(Reviewer::first).collect(),
        requester: Some(thread("a")),
        merger: false,
        created_by: Actor::Agent { thread: thread("a") },
        status: PullRequestStatus::Open,
        request: ReviewRequest {
            snapshot: Some(PullRequestSnapshot {
                head: "h1".into(),
                branch: Some("fix".into()),
                base_branch: Some("main".into()),
                ..PullRequestSnapshot::default()
            }),
            ..ReviewRequest::default()
        },
        created: 1,
        updated: 1,
        remote: None,
    }
}

fn hosted(author: Actor, reviewers: Vec<Party>) -> PullRequest {
    let mut review = local(reviewers);
    review.created_by = author;
    review.remote = Some(Remote {
        host: Host::Github,
        connection: "github".into(),
        id: Some("PR_1".into()),
        key: Some("shop#7".into()),
        url: None,
        scope: None,
        remote_updated: None,
        synced: None,
    });
    review.request.hosted = Some(HostedPullRequest {
        number: 7,
        draft: false,
        checks: PullRequestChecks::None,
        checks_head: Some("h1".into()),
        checks_unreported: false,
        checks_truncated: false,
        head_repo: None,
        in_scope: true,
    });
    review
}

fn run(name: &str, source: CheckSource, required: bool, state: CheckState) -> CheckRun {
    CheckRun {
        review: PullRequestId(1),
        head: "h1".into(),
        name: name.into(),
        source,
        state,
        required,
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

/// The repo's checks file asks for `unit`, which went as `state` says.
fn book(state: CheckState) -> Book {
    let file = ar_repo::checks::parse(r#"{"version":1,"checks":[{"name":"unit","command":"true"}]}"#).unwrap();
    let checks = RepoChecks {
        review: PullRequestId(1),
        head: "h1".into(),
        base: "main".into(),
        file: Some(file),
        errors: Vec::new(),
        fetched_at: None,
        fetch_error: Some("offline".into()),
        behind: 0,
        at: 1,
    };
    Book { checks: vec![checks], runs: vec![run("unit", CheckSource::Local, true, state)] }
}

fn seen(review: &PullRequest) -> Seen {
    let (checks, outgoing) = (Book::default(), Outgoing::default());
    Seen::of(Facts { review, git: None, checks: &checks, outgoing: &outgoing, unsent: 0, agent: None })
}

fn state_of(review: &PullRequest) -> State {
    work(&seen(review)).state
}

#[test]
fn whose_it_is_and_whom_it_waits_on_come_from_the_author_and_the_reviewers() {
    let you = Party::operator;
    assert_eq!(button(&seen(&local(vec![you()]))), "Merge");
    // The operator's turn, whoever else is asked.
    assert_eq!(state_of(&local(vec![hubie(), you()])), State::Ready);
    assert_eq!(state_of(&local(vec![hubie()])), State::Waiting(vec![hubie()]));
    // Their own on GitHub waits on who's asked, until GitHub counts it approved.
    let mut own = hosted(Actor::Operator, vec![ada()]);
    assert_eq!(state_of(&own), State::Waiting(vec![ada()]));
    own.request.answer = Some(ReviewAnswer {
        verdict: Verdict::Approved,
        comment: None,
        line_comments: Vec::new(),
        replies: Vec::new(),
    });
    assert_eq!(button(&seen(&own)), "Merge");
    assert_eq!(button(&seen(&hosted(Actor::Operator, Vec::new()))), "Merge");
    // Ada's: Approve when it's asked, else it's hers.
    let author = || Actor::Person { id: "ada".into() };
    assert_eq!(button(&seen(&hosted(author(), vec![you()]))), "Approve");
    assert_eq!(state_of(&hosted(author(), Vec::new())), State::Waiting(vec![ada()]));
}

#[test]
fn how_it_ended_and_what_holds_it_come_from_the_request() {
    let mut review = local(vec![Party::operator()]);
    review.request.pin = Some(PinState { ask: 1, ..PinState::default() });
    assert_eq!(seen(&review).held.as_deref(), Some("Pinning the diff…"));
    review.request.pin.as_mut().unwrap().error = Some("no branch x".into());
    assert_eq!(seen(&review).held.as_deref(), Some("Couldn't pin the diff: no branch x"));
    review.status = PullRequestStatus::Closed;
    assert_eq!(state_of(&review), State::Closed);
    review.request.merged = Some(MergeCommit { commit: "c".into(), subject: "s".into(), at: 1 });
    assert_eq!(state_of(&review), State::Merged);
    let mut draft = hosted(Actor::Operator, Vec::new());
    draft.request.hosted.as_mut().unwrap().draft = true;
    assert_eq!(state_of(&draft), State::Draft);
}

#[test]
fn checks_count_once_they_stop_a_merge() {
    let review = local(vec![Party::operator()]);
    let checks = |state| {
        let book = book(state);
        let outgoing = Outgoing::default();
        Seen::of(Facts { review: &review, git: None, checks: &book, outgoing: &outgoing, unsent: 0, agent: None })
    };
    // A base that couldn't be fetched stops nothing here: the approval leaves that to the merge.
    assert_eq!(checks(CheckState::Passed).checks, Checks::Passed);
    assert_eq!(checks(CheckState::Running).checks, Checks::Running(vec!["waiting for check unit".into()]));
    assert_eq!(checks(CheckState::Failed).checks, Checks::Failed(vec!["check unit failed".into()]));
    assert_eq!((checks(CheckState::Running).reruns, checks(CheckState::Failed).reruns), (Some(true), Some(false)));

    let mut review = hosted(Actor::Operator, Vec::new());
    review.request.hosted.as_mut().unwrap().checks = PullRequestChecks::Failing;
    let github = |review: &PullRequest, required, state| {
        let runs = vec![
            run("lint", CheckSource::Github, false, CheckState::Failed),
            run("tests", CheckSource::Github, required, state),
        ];
        let (book, outgoing) = (Book { checks: Vec::new(), runs }, Outgoing::default());
        Seen::of(Facts { review, git: None, checks: &book, outgoing: &outgoing, unsent: 0, agent: None })
    };
    // Where some are required, the others don't count; where none is, all do, and don't stop the merge.
    assert_eq!(github(&review, true, CheckState::Passed).checks, Checks::Passed);
    let failed = github(&review, true, CheckState::Failed);
    assert_eq!(failed.checks, Checks::Failed(vec!["GitHub check tests failed".into()]));
    assert_eq!(failed.stopped.as_deref(), Some("Can't merge yet: GitHub check tests failed"));
    let optional = github(&review, false, CheckState::Passed);
    assert_eq!((optional.checks, optional.stopped), (Checks::Failed(vec!["lint".into()]), None));
    review.request.hosted.as_mut().unwrap().checks_head = None;
    assert!(matches!(github(&review, true, CheckState::Passed).checks, Checks::Running(_)));
}

#[test]
fn what_git_read_says_of_conflicts_the_target_and_if_theres_anything_to_merge() {
    let review = local(vec![Party::operator()]);
    let mut git = PullRequestGit::new(review.id, 1);
    let (checks, outgoing) = (Book::default(), Outgoing::default());
    let of = |git: &PullRequestGit| {
        Seen::of(Facts {
            review: &review,
            git: Some(git),
            checks: &checks,
            outgoing: &outgoing,
            unsent: 2,
            agent: None,
        })
    };
    assert!(of(&git).merges, "not read yet");
    git.range = Some(Range { base: "b".into(), head: "h1".into() });
    git.conflicts = Some(vec!["a.rs".into()]);
    git.behind_target = Some(BehindTarget { reference: "refs/heads/main".into(), tip: "t".into(), commits: 3 });
    let read = of(&git);
    assert_eq!((read.behind, read.merges, read.unsent), (3, false, 2));
    assert_eq!(read.conflicts, Some(vec!["a.rs".into()]));
}

#[test]
fn a_merge_on_its_way_to_github_is_told_from_one_it_refused() {
    let review = hosted(Actor::Operator, Vec::new());
    let of = |failed: bool| {
        let row = Waiting {
            id: "e1".into(),
            kind: MERGE.into(),
            failed,
            running: !failed,
            error: failed.then(|| "Branch protection".into()),
            payload: serde_json::Value::Null,
        };
        let (checks, outgoing) = (Book::default(), Outgoing { rows: vec![row] });
        work(&Seen::of(Facts {
            review: &review,
            git: None,
            checks: &checks,
            outgoing: &outgoing,
            unsent: 0,
            agent: None,
        }))
        .state
    };
    assert_eq!(of(false), State::Merging);
    assert_eq!(of(true), State::MergeFailed("Branch protection".into()));
}

struct Stored(PullRequest, StoredThread);

impl Action for Stored {
    fn name(&self) -> &'static str {
        "test.stored"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        tx.put(&self.0);
        tx.put(&self.1);
        Ok(())
    }
}

/// `review`, approved at 10, with the thread of its agent last at something at `moved`, as `state` says.
fn agent_after(review: &PullRequest, state: ThreadState, moved: i64) -> Agent {
    let hub = Hub::in_memory().unwrap();
    let mut meta: ThreadMeta = serde_json::from_value(serde_json::json!({
        "id": "a", "agent": "claude", "title": "t", "created": 1, "updated": moved, "moved": moved
    }))
    .unwrap();
    meta.state = state;
    let stored = Stored(review.clone(), StoredThread { repo_key: "k".into(), meta });
    hub.apply(&ar_data::Actor::App, &stored).unwrap();
    hub.read(agents).unwrap().remove(&review.id).unwrap()
}

#[test]
fn an_agent_asked_to_merge_gave_up_once_its_turn_since_is_over() {
    let mut review = local(vec![Party::operator()]);
    review.request.answer = Some(ReviewAnswer {
        verdict: Verdict::Approved,
        comment: None,
        line_comments: Vec::new(),
        replies: Vec::new(),
    });
    review.request.timeline.push(PullRequestEvent {
        at: 10,
        by: Actor::Operator,
        what: PullRequestChange::Submitted {
            remote: None,
            verdict: Verdict::Approved,
            comment: None,
            threads: Vec::new(),
            round: None,
            edited: None,
            private: false,
        },
    });
    let idle = agent_after(&review, ThreadState::Idle, 9);
    assert_eq!((idle.working, idle.gave_up), (false, None), "it hasn't started");
    let working = agent_after(&review, ThreadState::Running, 12);
    assert_eq!((working.working, working.gave_up), (true, None));
    assert_eq!(
        agent_after(&review, ThreadState::Idle, 12).gave_up.as_deref(),
        Some("the agent stopped without merging it")
    );
    assert!(agent_after(&review, ThreadState::Idle, 10).gave_up.is_some(), "a turn within the second");
    assert_eq!(agent_after(&review, ThreadState::Failed, 12).gave_up.as_deref(), Some("the agent failed"));
    // A bot hands the work on, so its turn's end says nothing.
    review.created_by = Actor::Bot { id: "hubie".into() };
    assert_eq!(agent_after(&review, ThreadState::Idle, 12).gave_up, None);
}

#[test]
fn the_agent_is_told_what_to_do_and_how_to_ask_again() {
    let review = local(vec![Party::operator()]);
    let conflict = Seen { conflicts: Some(vec!["a.rs".into()]), ..yours() };
    assert_eq!(
        message(Act::Fix, &review, &conflict, false).unwrap(),
        "Pull request PR-1: fix conflicts with main in a.rs. Rebase it onto main and resolve them. Commit it, then call \
         pull_request_open again."
    );
    let failed = Seen { checks: Checks::Failed(vec!["check unit failed".into()]), ..yours() };
    assert!(message(Act::Fix, &review, &failed, true).unwrap().ends_with("call task_complete again."));
    let behind = Seen { behind: 1, ..yours() };
    assert!(message(Act::Update, &review, &behind, false).unwrap().contains("fix is 1 commit behind main"));
    assert!(message(Act::Retry, &review, &yours(), false).unwrap().contains("git merge --squash fix"));
    assert_eq!(message(Act::Close, &review, &yours(), false), None);
}
