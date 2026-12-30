//! Mark the comments of bots, agents and the app that stayed in Agent Hub on an item from GitHub or
//! Linear as private, which is what they were: before this, that was worked out from who wrote them.
//! The operator's own that never went out stay as they are ("Not sent"), and so does anything with a
//! row in the outbox.

use std::collections::BTreeSet;

use ar_data::data_migrations::{EffectPayload, Run, Script};
use ar_data::{Action, Entity as _, Error, Reader, Refused, Tx};
use ar_tasks::data::HistoryEntry;
use ar_tasks::history::Change;
use ar_tasks::hosted::github_edits::{COMMENT, REPLY, REVIEW};
use ar_tasks::model::PullRequestChange;
use ar_tasks::{Actor, PullRequest};
use serde_json::Value;

pub const SCRIPT: Script = Script { name: "2026_12_30_private_comments", run };

const TICKET_COMMENTS: &str = "json_extract(body, '$.change.type') = 'comment'
    AND json_extract(body, '$.actor.type') IN ('bot', 'agent', 'app')
    AND json_extract(body, '$.change.remote') IS NULL
    AND json_extract(body, '$.change.for_operator') IS NULL
    AND json_extract(body, '$.change.private') IS NULL
    AND json_extract(body, '$.task') IN (
        SELECT id FROM entities WHERE kind = 'task' AND json_extract(body, '$.remote.host') = 'linear'
    )";

const PULL_REQUESTS: &str = "body ->> 'remote' IS NOT NULL AND (
    EXISTS (
        SELECT 1 FROM json_each(body, '$.request.timeline') WHERE value ->> 'event' IN ('comment', 'submitted')
        AND value ->> '$.by.type' IN ('bot', 'agent', 'app') AND value ->> 'remote' IS NULL
        AND value ->> 'private' IS NULL
    ) OR EXISTS (
        SELECT 1 FROM json_each(body, '$.request.threads') thread, json_each(thread.value, '$.comments') said
        WHERE said.value ->> '$.by.type' IN ('bot', 'agent', 'app') AND said.value ->> 'remote' IS NULL
        AND said.value ->> 'private' IS NULL
    )
)";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let (mut comments, mut reviews) = run.read(|read| {
        Ok((read.filter::<HistoryEntry>(TICKET_COMMENTS, &[])?, read.filter::<PullRequest>(PULL_REQUESTS, &[])?))
    })?;
    if comments.is_empty() && reviews.is_empty() {
        return Ok(0);
    }
    let sent = run.read(Sent::read)?;
    comments.retain_mut(|entry| {
        let stays = !sent.entries.contains(&entry.id());
        if let Change::Comment { private, .. } = &mut entry.entry.change {
            *private = stays;
        }
        stays
    });
    let mut marked = Marked::default();
    reviews.retain_mut(|review| {
        let before = marked;
        mark(review, &sent, &mut marked);
        marked != before
    });
    if comments.is_empty() && reviews.is_empty() {
        return Ok(0);
    }
    tracing::info!(
        ticket_comments = comments.len(),
        conversation = marked.conversation,
        in_threads = marked.in_threads,
        rounds = marked.rounds,
        "Marked the comments that stayed here as private"
    );
    run.apply(&Mark { comments: &comments, reviews: &reviews })?;
    Ok(comments.len() + reviews.len())
}

/// How many comments of pull requests were marked, by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Marked {
    conversation: usize,
    in_threads: usize,
    rounds: usize,
}

/// What the outbox has or had to send, whatever came of it.
struct Sent {
    /// The history entries of tickets' comments.
    entries: BTreeSet<String>,
    /// Each pull request's conversation comments, replies and reviews.
    comments: Vec<Value>,
    replies: Vec<Value>,
    rounds: Vec<Value>,
}

impl Sent {
    fn read(read: &Reader<'_>) -> Result<Self, Error> {
        let of = |kind: &str| -> Result<Vec<Value>, Error> {
            Ok(EffectPayload::matching(read, kind, "true")?.into_iter().map(|effect| effect.body).collect())
        };
        let entries =
            of("comment.create")?.iter().filter_map(|sent| Some(sent["entry"].as_str()?.to_owned())).collect();
        Ok(Self { entries, comments: of(COMMENT)?, replies: of(REPLY)?, rounds: of(REVIEW)? })
    }
}

fn stayed(by: &Actor, remote: bool, private: bool) -> bool {
    matches!(by, Actor::Bot { .. } | Actor::Agent { .. } | Actor::App) && !remote && !private
}

fn mark(review: &mut PullRequest, sent: &Sent, marked: &mut Marked) {
    let key = review.id.key();
    let on = |sent: &Value| sent["target"]["review"] == key.as_str();
    for event in &mut review.request.timeline {
        let at = event.at;
        match &mut event.what {
            PullRequestChange::Comment { text, remote, private, .. }
                if stayed(&event.by, remote.is_some(), *private)
                    && !sent.comments.iter().any(|s| on(s) && s["at"] == at && s["body"] == text.as_str()) =>
            {
                *private = true;
                marked.conversation += 1;
            }
            PullRequestChange::Submitted { remote, private, .. }
                if stayed(&event.by, remote.is_some(), *private)
                    && !sent.rounds.iter().any(|s| on(s) && s["at"] == at) =>
            {
                *private = true;
                marked.rounds += 1;
            }
            _ => {}
        }
    }
    let has = |list: &Value, is: &dyn Fn(&Value) -> bool| list.as_array().is_some_and(|items| items.iter().any(is));
    for thread in &mut review.request.threads {
        let id = thread.id;
        for (index, said) in thread.comments.iter_mut().enumerate() {
            let queued = sent.replies.iter().any(|s| on(s) && s["thread"] == id && s["at"] == said.at)
                || sent.rounds.iter().any(|s| {
                    on(s)
                        && (index == 0 && has(&s["threads"], &|started| started["n"] == id)
                            || has(&s["replies"], &|reply| {
                                reply["thread"] == id && reply["body"] == said.text.as_str()
                            }))
                });
            if stayed(&said.by, said.remote.is_some(), said.private) && !queued {
                said.private = true;
                marked.in_threads += 1;
            }
        }
    }
}

struct Mark<'a> {
    comments: &'a [HistoryEntry],
    reviews: &'a [PullRequest],
}

impl Action for Mark<'_> {
    fn name(&self) -> &'static str {
        "comments.migrate_private"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        self.comments.iter().for_each(|entry| tx.put_unobserved(entry));
        self.reviews.iter().for_each(|review| tx.put_unobserved(review));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    // The method path isn't general over the reader's lifetime.
    #![allow(clippy::redundant_closure_for_method_calls)]

    use ar_data::Hub;
    use ar_tasks::Task;
    use serde_json::json;

    use super::*;

    struct Old(Vec<Task>, Vec<HistoryEntry>, PullRequest);

    impl Action for Old {
        fn name(&self) -> &'static str {
            "test.old"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            self.0.iter().for_each(|task| tx.put(task));
            self.1.iter().for_each(|entry| tx.put(entry));
            tx.put(&self.2);
            let target = json!({"review": self.2.id});
            tx.effect("github", COMMENT, json!({"target": target, "at": 12, "body": "Posted for you"}));
            tx.effect("github", REVIEW, json!({"target": target, "at": 14, "threads": [{"n": 3}], "replies": []}));
            Ok(())
        }
    }

    fn old() -> Old {
        let task = |id: &str, remote: Value| -> Task {
            let body = json!({"id": id, "title": "Work", "created_by": {"type": "operator"}, "created": 1,
                "updated": 1, "remote": remote});
            serde_json::from_value(body).unwrap()
        };
        let linear = json!({"host": "linear", "connection": "c1", "id": "i-1"});
        let said = |task: &str, n: u64, by: Value, change: Value| -> HistoryEntry {
            let mut change = change;
            change["type"] = json!("comment");
            serde_json::from_value(json!({"task": task, "n": n, "at": 1, "actor": by, "change": change})).unwrap()
        };
        let (bot, me) = (json!({"type": "bot", "id": "hubie"}), json!({"type": "operator"}));
        let entries = vec![
            said("h1", 1, bot.clone(), json!({"text": "Stayed"})),
            said("h1", 2, bot.clone(), json!({"text": "Posted", "for_operator": true})),
            said("h1", 3, me.clone(), json!({"text": "Mine, not sent"})),
            said("h1", 4, bot.clone(), json!({"text": "There", "remote": {"id": "x"}})),
            said("t2", 1, bot.clone(), json!({"text": "On a local ticket"})),
        ];
        let comment = |by: &Value, at: i64, text: &str| json!({"by": by, "at": at, "text": text});
        let on_it = |by: &Value, at: i64, text: &str| json!({"by": by, "at": at, "event": "comment", "text": text});
        let review = json!({
            "id": "q1", "title": "Work", "created": 1, "updated": 5, "on": {"type": "unlinked"},
            "created_by": {"type": "person", "id": "grace"},
            "remote": {"host": "github", "connection": "c2", "id": "PR_1"},
            "request": {
                "timeline": [
                    on_it(&bot, 10, "Stayed"), on_it(&me, 11, "Mine, not sent"), on_it(&bot, 12, "Posted for you"),
                    {"by": bot, "at": 13, "event": "submitted", "verdict": {"type": "commented"}, "threads": [2]},
                    {"by": bot, "at": 14, "event": "submitted", "verdict": {"type": "commented"}, "threads": [3]},
                ],
                "threads": [
                    {"id": 1, "remote": {"id": "T1"}, "comments": [comment(&me, 2, "Mine"), comment(&bot, 3, "Stayed")]},
                    {"id": 2, "comments": [comment(&bot, 13, "Stayed")]},
                    {"id": 3, "comments": [comment(&bot, 14, "On its way")]},
                ],
            },
        });
        Old(vec![task("h1", linear), task("t2", Value::Null)], entries, serde_json::from_value(review).unwrap())
    }

    #[test]
    fn what_bots_said_that_stayed_here_is_private_and_nothing_else_is() {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&ar_data::Actor::App, &old()).unwrap();
        assert_eq!(super::super::run_one(&hub, SCRIPT), 2);
        let entries: Vec<bool> = hub
            .read(|read| read.all::<HistoryEntry>())
            .unwrap()
            .iter()
            .map(|entry| matches!(entry.entry.change, Change::Comment { private: true, .. }))
            .collect();
        assert_eq!(entries, [true, false, false, false, false]);
        let review = hub.read(|read| read.get::<PullRequest>("q1")).unwrap().unwrap().request;
        let events: Vec<bool> = review.timeline.iter().map(ar_tasks::model::PullRequestEvent::is_private).collect();
        assert_eq!(events, [true, false, false, true, false]);
        let said: Vec<bool> = review.threads.iter().flat_map(|t| &t.comments).map(|said| said.private).collect();
        assert_eq!(said, [false, true, true, false]);
        // What has a row in the outbox is found again, and left again.
        assert_eq!(super::super::run_one(&hub, SCRIPT), 0);
    }
}
