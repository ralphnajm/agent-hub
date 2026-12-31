//! The first inbox: what asks the operator something as it's made, from before anything was noted for it.

use ar_data::usage::Imported;
use std::collections::BTreeSet;

use ar_agents::transcript::{Item, is_no_reply};
use ar_data::{Action, Actor as DataActor, Error, Reader, Refused, Tx};
use ar_store::thread_data::{self, StoredThread};

use super::{InboxEntry, News, Place, Subject, What, is_there, pull_requests, tell};
use crate::data::{HistoryEntry, history_rows, invalid};
use crate::history::Change;
use crate::model::{PullRequestChange, PullRequestState, Verdict};
use crate::query::WaitsFor;
use crate::sync::owner;
use crate::{Actor, Party, PullRequest, Status, Task, Tasks, ThreadRef, mentions, review_activity};

/// What marks the first inbox made: what's deleted from it doesn't come back at the next start.
const DOMAIN: &str = "inbox";

/// Whether the first inbox was made.
pub fn seeded(read: &Reader<'_>) -> Result<bool, Error> {
    Ok(read.get::<Imported>(DOMAIN)?.is_some())
}

/// What waits on the operator now: tickets that ask them something, plans to approve, their work in review, and
/// pull requests to review. Not the tickets that are only theirs, as nobody asks.
fn waiting(read: &Reader<'_>) -> Result<Vec<News>, Error> {
    let tasks = crate::data::load(read)?;
    let mut news = Vec::new();
    for task in tasks.all().filter(|task| task.is_open()) {
        news.extend(ticket(read, &tasks, task)?);
    }
    news.extend(tasks.review_inbox().waiting_on_you.into_iter().map(pull_request));
    Ok(news)
}

fn ticket(read: &Reader<'_>, tasks: &Tasks, task: &Task) -> Result<Option<News>, Error> {
    let waits = task.waits_on_operator(tasks.open_review_of(task.id).is_some());
    let plan = tasks.plan(task.id).and_then(|plan| plan.proposed()).filter(|_| owner(task) == Actor::Operator);
    let asked = waits.iter().any(|what| matches!(what, WaitsFor::Plan | WaitsFor::Answer | WaitsFor::Mention));
    if plan.is_none() && !asked && !waits.contains(&WaitsFor::Review) {
        return Ok(None);
    }
    let entry = |what, by, excerpt: &str, place| News {
        subject: Subject::Ticket(task.id),
        what,
        by,
        excerpt: excerpt.to_owned(),
        place,
        at: task.updated,
        private: false,
    };
    if let Some(version) = plan {
        return Ok(Some(entry(What::PlanReady, Some(version.author.clone()), "", Some(Place::Plan(version.n)))));
    }
    let rows = history_rows(read, task.id)?;
    let last = |is: &dyn Fn(&Change) -> bool| rows.iter().rev().find(|row| is(&row.entry.change));
    if asked {
        let what = if task.status == Status::Blocked { What::Question } else { What::Mentioned };
        let asking = last(
            &|change| matches!(change, Change::Comment { text, .. } if mentions::parties(text).contains(&Party::operator())),
        );
        return Ok(Some(match asking {
            Some(HistoryEntry { n, entry: said, .. }) => {
                let text = if let Change::Comment { text, .. } = &said.change { text } else { "" };
                entry(what, Some(said.actor.clone()), text, Some(Place::Comment(*n)))
            }
            None => entry(what, None, "", None),
        }));
    }
    let by = last(&|change| matches!(change, Change::Status { to: Status::InReview, .. }));
    let outcome = task.outcome.as_deref().unwrap_or_default();
    Ok(Some(entry(What::ToReview, by.map(|row| row.entry.actor.clone()), outcome, None)))
}

fn pull_request(review: &PullRequest) -> News {
    let at = review_activity(review);
    if review.state() == PullRequestState::ChangesRequested {
        // Their own: the answer is what waits on them.
        let answer = review.request.timeline.iter().enumerate().rev().find_map(|(n, event)| match &event.what {
            PullRequestChange::Submitted { verdict: Verdict::ChangesRequested, comment, .. } => {
                Some((n, &event.by, comment.as_deref().unwrap_or_default()))
            }
            _ => None,
        });
        return News {
            what: What::Reviewed { verdict: Verdict::ChangesRequested },
            place: answer.and_then(|(n, ..)| review.request.event_ref(n)).map(Place::Said),
            ..pull_requests::waiting(review, answer.map(|(_, by, _)| by), answer.map_or("", |(.., said)| said), at)
        };
    }
    let reviewer = review.reviewer(&Party::operator());
    let by = reviewer.and_then(|reviewer| reviewer.added_by.as_ref()).unwrap_or(&review.created_by);
    let note = reviewer.and_then(|reviewer| reviewer.note.as_deref()).unwrap_or_default();
    pull_requests::waiting(review, Some(by), note, at)
}

/// Makes the first inbox, all unread, once.
#[derive(Debug)]
pub struct Seed;

impl Action for Seed {
    fn name(&self) -> &'static str {
        "inbox.seed"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if *tx.actor() != DataActor::App {
            return Err(Refused::NotAllowed("Only the app makes the first inbox".into()));
        }
        if seeded(&tx.read()).map_err(invalid)? {
            return Ok(());
        }
        for news in waiting(&tx.read()).map_err(invalid)? {
            tx.put(&InboxEntry::of(news, None));
        }
        tx.put(&Imported { domain: DOMAIN.into(), at: tx.now() });
        Ok(())
    }
}

/// How far back the last reply of a chat is looked for, in items.
const LAST_ITEMS: usize = 200;

/// Makes the entries of the chats among `unread`, from when the interface marked threads unread itself. What
/// works on a ticket, or did, is no chat: its ticket has its news. One with an entry already keeps that where it's
/// unread, still waits or came after the chat's last words.
pub fn tell_unread_chats(tx: &mut Tx<'_>, unread: &[ThreadRef]) -> Result<(), Refused> {
    for news in unread_chats(&tx.read(), unread).map_err(invalid)? {
        let last = tx.read().get::<InboxEntry>(&news.subject.to_string()).map_err(invalid)?;
        if last.is_none_or(|last| !last.unread && last.waits.is_empty() && last.at < news.at) {
            tell(tx, news)?;
        }
    }
    Ok(())
}

fn unread_chats(read: &Reader<'_>, unread: &[ThreadRef]) -> Result<Vec<News>, Error> {
    if unread.is_empty() {
        return Ok(Vec::new());
    }
    let tasks = crate::data::load(read)?;
    let working: BTreeSet<&str> =
        tasks.executing_threads().chain(tasks.planner_threads()).map(|thread| thread.id.as_str()).collect();
    let bots = ar_store::bots::all(read)?;
    let mut news = Vec::new();
    for thread in unread {
        let subject = Subject::Thread(thread.id.clone());
        let bot = bots.iter().find(|bot| bot.thread == thread.id);
        let Some(stored) = read.get::<StoredThread>(&thread.id)? else { continue };
        if (bot.is_none() && working.contains(thread.id.as_str())) || !is_there(read, &subject)? {
            continue;
        }
        let (_, items) = thread_data::transcript_tail(read, &thread.id, LAST_ITEMS)?;
        let reply = items.iter().rev().find_map(|item| match item {
            Item::Agent { text, at, .. } if !text.trim().is_empty() && !is_no_reply(text) => Some((text, *at)),
            _ => None,
        });
        let (what, excerpt, at) = match (items.last(), reply) {
            (Some(Item::Error { text, .. }), _) => (What::Failed, text.clone(), None),
            (_, Some((text, at))) => (What::Replied, text.clone(), at),
            _ => (What::Replied, String::new(), None),
        };
        let by = bot.map_or_else(|| Actor::Agent { thread: thread.clone() }, |bot| Actor::Bot { id: bot.id.clone() });
        news.push(News {
            subject,
            what,
            by: Some(by),
            excerpt,
            private: false,
            place: None,
            at: at.unwrap_or(stored.meta.updated),
        });
    }
    Ok(news)
}
