//! Pull requests were called reviews, and `hub.db` still says so: these rows are as the store has
//! them, and they load and are written back the same.

use ar_data::data_migrations::EntityRow;
use ar_data::{Action, Actor, Entity, Hub, Refused, Tx};
use serde_json::{Value, json};

use crate::bot_posts::BotPost;
use crate::data::{HistoryEntry, PullRequestCounter};
use crate::hosted::github_edits::{ReviewPush, ReviewerPush};
use crate::hosted::pull_requests::{LinkPullRequest, RefreshPullRequest};
use crate::inbox::InboxEntry;
use crate::keys::HostedPullRequestCounter;
use crate::pull_request::{PullRequest, PullRequestId};
use crate::pull_request_checks::{CheckRun, RepoChecks};
use crate::pull_request_git::{MergeClaim, PullRequestGit, PullRequestGitAction, PullRequestGitRequest};
use crate::review_delivery::Incoming;
use crate::reviews::{ReviewDraft, ReviewedMark};

/// Puts a row as it is.
struct PutRow(&'static str, String, Value);

impl Action for PutRow {
    fn name(&self) -> &'static str {
        "test.put_row"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        EntityRow { id: self.1.clone(), body: self.2.clone() }.put(tx, self.0);
        Ok(())
    }
}

/// Writes the entity `id` again, as its type has it.
struct Rewrite<T>(String, std::marker::PhantomData<T>);

impl<T: Entity> Action for Rewrite<T> {
    fn name(&self) -> &'static str {
        "test.rewrite"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let entity = tx.read().get::<T>(&self.0).unwrap().expect("the stored row is found");
        assert_eq!(entity.id(), self.0);
        tx.delete::<T>(&self.0);
        tx.put(&entity);
        Ok(())
    }
}

/// The row `body`, stored as `kind` and `id`, is read as a `T` and written back the same.
fn kept<T: Entity>(kind: &'static str, id: &str, body: Value) {
    let hub = Hub::in_memory().unwrap();
    let stored = PutRow(kind, id.to_owned(), body);
    hub.apply(&Actor::App, &stored).unwrap();
    hub.apply(&Actor::App, &Rewrite::<T>(id.to_owned(), std::marker::PhantomData)).unwrap();
    let rows = hub.read(|read| EntityRow::matching(read, kind, "1 = 1", &[])).unwrap();
    assert_eq!(rows.len(), 1, "{kind}");
    assert_eq!((rows[0].id.as_str(), &rows[0].body), (id, &stored.2), "{kind}");
}

fn local() -> Value {
    let agent = json!({"type": "agent", "thread": {"repo": "/work/app", "id": "a"}});
    let operator = json!({"type": "operator"});
    let version = json!({"target_tip": "aaa", "merge_base": "bbb", "head": "ccc"});
    json!({
        "id": "r3", "title": "Fix login", "repo": "/work/app", "on": {"type": "ticket", "ticket": "t1"},
        "linked_from": {"repo": "/work/app", "id": "b"},
        "reviewers": [
            {"party": {"type": "person", "id": "operator"}, "answer": {"type": "approved"}},
            {"party": {"type": "bot", "id": "scout"}, "added_by": operator, "note": "Check the parser"},
        ],
        "requester": {"repo": "/work/app", "id": "a"}, "merger": true, "created_by": agent, "status": "closed",
        "request": {
            "summary": "Signs in again",
            "items": [
                {"type": "file", "path": "a.rs", "line": 3, "diff": true, "version": "blob"},
                {"type": "link", "url": "https://example.com"},
                {"type": "text", "text": "Look here"},
                {"type": "output", "command": "make", "output": "ok"},
            ],
            "choices": ["Yes", "No"], "waiting_on": "author",
            "threads": [{
                "id": 1, "path": "a.rs", "line": 3, "end_line": 5, "old_side": true, "start_old_side": false,
                "code": "x", "comments": [{"by": operator, "at": 5, "text": "Why?", "edited": 6}],
                "resolved": true, "outdated": true,
            }],
            "timeline": [
                {"at": 1, "by": agent, "event": "requested", "version": version},
                {"at": 2, "by": agent, "event": "updated", "version": version, "changed": ["a.rs"]},
                {"at": 3, "by": operator, "event": "submitted", "verdict": {"type": "changes_requested"},
                 "comment": "Not yet", "threads": [1], "round": [{"thread": 1, "index": 0}], "edited": 4},
                {"at": 4, "by": operator, "event": "commented", "thread": 1},
                {"at": 5, "by": operator, "event": "comment", "text": "Hm", "edited": 6},
                {"at": 6, "by": agent, "event": "edited", "title": true, "summary": true},
                {"at": 7, "by": agent, "event": "resolved", "thread": 1},
                {"at": 8, "by": operator, "event": "reopened", "thread": 1},
                {"at": 9, "by": operator, "event": "reviewer_added", "party": {"type": "bot", "id": "scout"},
                 "note": "Check the parser"},
                {"at": 10, "by": agent, "event": "merged", "commit": "ddd", "subject": "Fix login"},
                {"at": 11, "by": operator, "event": "gate_overridden", "reasons": ["Lint failed"], "note": "Fine"},
                {"at": 12, "by": {"type": "app"}, "event": "merged_without_gate", "reasons": ["Lint failed"]},
                {"at": 13, "by": {"type": "app"}, "event": "cancelled"},
            ],
            "snapshot": {
                "base": "bbb", "head": "ccc", "branch": "fix", "base_branch": "main",
                "files": [{"path": "a.rs", "blob": "blob"}],
                "commits": [{"id": "ccc", "subject": "Fix", "time": 1, "author": "Alex", "email": "a@example.com"}],
                "at": 1,
            },
            "merged": {"commit": "ddd", "subject": "Fix login", "at": 10},
            "pin": {"ask": 2, "target": "main", "branch": "fix", "pinned": true, "error": "Gone"},
            "aliases": ["t71", "t72"],
            "answer": {
                "verdict": {"type": "chose", "choice": "Yes"}, "comment": "Go",
                "line_comments": [{"path": "a.rs", "line": 3, "old_side": false, "text": "Why?"}],
                "replies": [{"thread": 1, "text": "Done", "resolve": true}],
            },
            "gate_override": "ccc",
        },
        "created": 1, "updated": 13,
    })
}

#[test]
fn a_stored_local_pull_request_is_kept_as_it_is() {
    kept::<PullRequest>("review", "r3", local());
    let mut on_thread = local();
    on_thread["on"] = json!({"type": "thread", "thread": {"repo": "/work/app", "id": "a"}});
    on_thread["status"] = json!("open");
    kept::<PullRequest>("review", "r3", on_thread);
}

#[test]
fn a_stored_github_pull_request_is_kept_as_it_is() {
    let remote = json!({"id": "PRR_1", "url": "https://github.com/acme/demo/pull/19#r1"});
    kept::<PullRequest>(
        "review",
        "q1",
        json!({
            "id": "q1", "title": "Fix login", "repo": null, "on": {"type": "unlinked"}, "reviewers": [],
            "created_by": {"type": "person", "id": "github:alex"}, "status": "open",
            "request": {
                "hosted": {"number": 19, "draft": true, "checks": "running", "checks_head": "ccc",
                           "checks_unreported": true, "checks_truncated": true, "in_scope": true},
                "summary": "",
                "timeline": [{"at": 3, "by": {"type": "operator"}, "event": "submitted",
                              "verdict": {"type": "commented"}, "remote": remote}],
                "answer": null,
            },
            "created": 1, "updated": 2,
            "remote": {"host": "github", "connection": "gh", "id": "PR_1", "key": "demo#19", "scope": "acme/demo",
                       "remote_updated": 2, "synced": 3},
        }),
    );
}

#[test]
fn what_is_stored_beside_a_pull_request_is_kept_as_it_is() {
    kept::<PullRequestCounter>("review_counter", "next", json!({"next": 4}));
    kept::<HostedPullRequestCounter>("hosted_review_counter", "next", json!({"next": 2}));
    kept::<RefreshPullRequest>("host_review_refresh", "q1", json!({"review": "q1", "at": 5}));
    kept::<ReviewDraft>("review_draft", "r3", json!({"review": "r3", "draft": {"overall": "Hm"}}));
    kept::<ReviewedMark>(
        "reviewed_mark",
        "abc.00000001",
        json!({"repo_key": "abc", "n": 1, "path": "a.rs", "blob": "blob", "reviewed": true, "at": 1, "review": "r3"}),
    );
    kept::<PullRequestGitRequest>(
        "review_git_request",
        "r3",
        json!({"review": "r3", "at": 1, "pin": {"folder": "/work/app", "target": "main", "threads": 1, "ask": 2}}),
    );
    kept::<PullRequestGit>(
        "review_git",
        "r3",
        json!({
            "review": "r3", "root": "/work/app", "head": {"branch": "fix", "commit": "ccc"},
            "base": {"branch": "main", "commit": "aaa"},
            "behind_target": {"reference": "refs/heads/main", "tip": "aaa", "commits": 1}, "behind_notified": "aaa",
            "conflicts": ["a.rs"], "range": {"base": "bbb", "head": "ccc"},
            "files": [{"path": "a.rs", "kind": "Modified", "additions": 1, "deletions": 2, "blob": "blob"}],
            "commits": [{"id": "ccc", "subject": "Fix", "time": 1}], "threads": [{"id": 1, "line": 3}],
            "landed": {"commit": "ddd", "subject": "Fix login"}, "error": "Gone", "at": 1,
        }),
    );
    let thread = json!({"repo": "/work/app", "id": "a"});
    kept::<MergeClaim>(
        "merge_claim",
        "c1",
        json!({
            "id": "c1", "of": {"type": "review", "review": "r3"}, "commit": "ddd", "by": {"type": "operator"},
            "thread": thread, "folder": "/work/app", "at": 1,
        }),
    );
    kept::<Incoming>(
        "review_delivery",
        "7.0",
        json!({"id": "7.0", "feedback": {"review": "r3", "thread": thread, "text": "Not yet", "kind": "round"}}),
    );
    kept::<CheckRun>(
        "check_run",
        "r3:ccc:Lint",
        json!({
            "review": "r3", "head": "ccc", "name": "Lint", "source": "local", "state": "passed", "required": true,
            "attempt": 1,
        }),
    );
    kept::<RepoChecks>(
        "repo_checks",
        "r3",
        json!({"review": "r3", "head": "ccc", "base": "main", "behind": 0, "at": 1}),
    );
    kept::<BotPost>(
        "bot_post",
        "bp3",
        json!({
            "id": "bp3", "bot": "maily", "bot_name": "Maily", "kind": "update", "title": "Mail", "text": "None", "at": 1,
            "replies": [
                {"n": 1, "by": {"type": "operator"}, "text": "When?", "at": 2, "state": "taken"},
                {"n": 2, "by": {"type": "bot", "id": "maily"}, "text": "Friday", "at": 3},
            ],
            "waiting": true,
        }),
    );
    // A request of a chat's agent: a message to an older version, by a bot that's gone.
    kept::<BotPost>(
        "bot_post",
        "bp4",
        json!({
            "id": "bp4", "bot": "", "bot_name": "Codex", "kind": "message", "title": "Which color?", "text": "Red?",
            "at": 1, "thread": {"repo": "/work", "id": "t1"}, "over": "in_chat",
        }),
    );
    // An entry from before bots' posts, and one of theirs.
    let entry = json!({"subject": "ticket:t1", "what": {"type": "assigned"}, "at": 1, "unread": true, "n": 1});
    kept::<InboxEntry>("inbox_entry", "ticket:t1", entry);
    kept::<InboxEntry>(
        "inbox_entry",
        "post:bp3",
        json!({
            "subject": "post:bp3", "title": "Mail", "what": {"type": "posted", "kind": "message"},
            "place": {"type": "reply", "at": 2}, "at": 1, "unread": true, "n": 1,
        }),
    );
    for cause in ["reviewed", "review_requested"] {
        kept::<HistoryEntry>(
            "task_entry",
            "t1.00000001",
            json!({
                "task": "t1", "n": 1, "at": 1, "actor": {"type": "app"},
                "change": {"type": "status", "from": "in_development", "to": "in_review",
                           "cause": {"type": cause, "review": "r3"}},
            }),
        );
    }
}

#[test]
fn what_waits_for_github_and_the_change_log_keep_their_names() {
    let target = json!({"review": "q1", "pr": "PR_1", "scope": "acme/demo", "number": 19});
    let push = json!({
        "target": target, "nonce": "n", "event": "APPROVE", "body": "Good", "at": 1, "head": "ccc", "threads": [],
        "replies": [{"thread": 1, "body": "Done"}],
    });
    let read: ReviewPush = serde_json::from_value(push.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), push);
    let push = json!({"target": target, "party": {"type": "person", "id": "github:alex"}, "login": "alex"});
    let read: ReviewerPush = serde_json::from_value(push.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), push);
    let link = LinkPullRequest { review: PullRequestId::hosted(1), ticket: "AH-1".into() };
    assert_eq!(link.name(), "review.link_ticket");
    assert_eq!(PullRequestGitAction::Ask { review: PullRequestId(3) }.name(), "review_git.ask");
}
