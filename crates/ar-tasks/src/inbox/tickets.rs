//! What's news about a ticket: that it newly waits on the operator, which is found by comparing it before and
//! after the change, and what others did to one they watch, from the entries its history got.

use std::collections::BTreeMap;

use ar_data::{Actor as DataActor, Entity as _, Refused, Touched, Tx};

use super::{InboxEntry, NEWS_FOR, News, Place, Subject, What, gone, seen, tell};
use crate::data::{HistoryEntry, invalid};
use crate::history::{Cause, Change, Entry, PlanEvent};
use crate::hosted::github_edits::{GITHUB, MERGE};
use crate::people::Person;
use crate::query::WaitsFor;
use crate::sync::{owner, party_watchers, status_notice};
use crate::{Actor, Host, OPERATOR, Party, PullRequest, PullRequestId, Status, Task, TaskId, mentions};

/// What an action did to one ticket.
#[derive(Default)]
struct Touch {
    /// Whether the ticket itself was written, not only its history.
    written: bool,
    /// What it was before it was written; none for a new one.
    before: Option<Task>,
    /// The entries its history got, in its order.
    entries: Vec<HistoryEntry>,
}

/// Makes the entries of the tickets among `touched`.
pub(super) fn observe(tx: &mut Tx<'_>, touched: &[Touched]) -> Result<(), Refused> {
    let mut tickets: BTreeMap<TaskId, Touch> = BTreeMap::new();
    for touched in touched {
        if touched.kind == Task::KIND {
            let id = touched.id.parse().map_err(Refused::Invalid)?;
            let touch = tickets.entry(id).or_default();
            touch.written = true;
            touch.before = touched.before().map_err(invalid)?;
        } else if touched.kind == HistoryEntry::KIND
            // One written again was edited or sent: no news.
            && touched.before::<HistoryEntry>().map_err(invalid)?.is_none()
            && let Some(row) = tx.read().get::<HistoryEntry>(&touched.id).map_err(invalid)?
        {
            tickets.entry(row.task).or_default().entries.push(row);
        }
    }
    let mut any_gone = false;
    for (id, touch) in tickets {
        let Some(after) = tx.read().get::<Task>(&id.key()).map_err(invalid)?.filter(|task| !task.deleted) else {
            any_gone = true;
            continue;
        };
        let subject = Subject::Ticket(id);
        // What's over by the time the operator did something with it themselves.
        let own = touch.entries.iter().filter(|row| is_own(&row.entry)).map(|row| row.entry.at).max();
        if let Some(at) = own {
            seen(tx, &subject, at)?;
        }
        if *tx.actor() == DataActor::Operator || touch.entries.is_empty() {
            continue;
        }
        let changed = Changed::read(tx, touch, after, own.unwrap_or(i64::MIN))?;
        let news = if *tx.actor() == (DataActor::Connector { name: Host::Linear.key().into() }) {
            changed.pulled()
        } else {
            changed.made_here(tx)?
        };
        if let Some(news) = news {
            tell(tx, news)?;
        }
    }
    // With a ticket go the entries of its pull requests.
    if any_gone {
        for id in gone(&tx.read()).map_err(invalid)? {
            tx.delete::<InboxEntry>(&id);
        }
    }
    Ok(())
}

/// Whether the operator did it: also when they marked the thread working on it done, which the app then
/// writes as its own, the one move it makes without a cause.
fn is_own(entry: &Entry) -> bool {
    entry.actor == Actor::Operator
        || entry.actor == Actor::App && matches!(entry.change, Change::Status { to: Status::Done, cause: None, .. })
}

/// A ticket someone changed, with what's needed to tell what that means to the operator.
struct Changed {
    before: Option<Task>,
    after: Task,
    /// What others did, in order: what was before the operator's own last word is no news.
    entries: Vec<HistoryEntry>,
    now: i64,
    /// The operator's accounts on Linear, for what was pulled from there.
    logins: Vec<String>,
}

impl Changed {
    fn read(tx: &Tx<'_>, touch: Touch, after: Task, own: i64) -> Result<Self, Refused> {
        let mut entries = touch.entries;
        entries.retain(|row| !is_own(&row.entry) && row.entry.at >= own);
        let operator = match after.remote {
            Some(_) => tx.read().get::<Person>(OPERATOR).map_err(invalid)?,
            None => None,
        };
        let accounts = operator.and_then(|mut person| person.accounts.remove(&Host::Linear)).unwrap_or_default();
        let logins = accounts.into_iter().filter_map(|account| account.login).collect();
        // Only commented on by a pull, the ticket itself is as it was.
        let before = if touch.written { touch.before } else { Some(after.clone()) };
        Ok(Self { before, after, entries, now: tx.now(), logins })
    }

    fn news(&self, what: What, by: Option<&Actor>, at: i64) -> News {
        News {
            subject: Subject::Ticket(self.after.id),
            what,
            by: by.cloned(),
            excerpt: String::new(),
            private: false,
            place: None,
            at,
        }
    }

    /// The news of comment `row`, with what it says.
    fn said(&self, what: What, row: &HistoryEntry) -> News {
        News {
            excerpt: comment(row).unwrap_or_default().to_owned(),
            private: self.after.remote.is_some() && matches!(row.entry.change, Change::Comment { private: true, .. }),
            place: Some(Place::Comment(row.n)),
            ..self.news(what, Some(&row.entry.actor), row.entry.at)
        }
    }

    /// Whether comment `row` mentions the operator: by the app's own link, or by their account on Linear when
    /// it was written there.
    fn mentions(&self, row: &HistoryEntry) -> bool {
        let Change::Comment { text, remote, .. } = &row.entry.change else { return false };
        mentions::parties(text).contains(&Party::operator())
            || remote.is_some() && self.logins.iter().any(|login| mentions::names_account(text, login))
    }

    /// The last comment `which` holds for, that still is news.
    fn last_comment(&self, which: impl Fn(&HistoryEntry) -> bool) -> Option<&HistoryEntry> {
        self.entries
            .iter()
            .rev()
            .filter(|row| comment(row).is_some_and(|text| !text.trim().is_empty()))
            .filter(|row| row.entry.at > self.now - NEWS_FOR)
            .find(|row| which(row))
    }

    fn watched(&self, by: &Actor) -> bool {
        party_watchers(&self.after, by).contains(&Actor::Operator)
    }

    /// What a pull from Linear brought: a ticket that's theirs now, a comment that mentions them, or one on a
    /// ticket they watch. Not a move, as Linear doesn't say who made it, and it's often the operator.
    fn pulled(&self) -> Option<News> {
        let theirs = |task: &Task| task.assignee.is_operator() && task.delegate.is_none();
        let by = self.entries.first().map(|row| &row.entry.actor);
        if self.after.is_open() && theirs(&self.after) && !self.before.as_ref().is_some_and(theirs) && by.is_some() {
            // It's theirs now, however old the ticket.
            return Some(self.news(What::Assigned, by, self.now));
        }
        if let Some(row) = self.last_comment(|row| self.mentions(row)) {
            return Some(self.said(What::Mentioned, row));
        }
        let row = self.last_comment(|row| self.watched(&row.entry.actor))?;
        Some(self.said(What::Commented, row))
    }

    /// What was done here, by a bot, an agent or the app, or followed from a pull request: the most pressing.
    fn made_here(&self, tx: &Tx<'_>) -> Result<Option<News>, Refused> {
        let Some(last) = self.entries.last().map(|row| &row.entry) else { return Ok(None) };
        if self.before.as_ref().is_some_and(|before| before.deleted) {
            return Ok(None);
        }
        if let Some(plan) = self.plan() {
            return Ok(Some(plan));
        }
        if let Some(row) = self.last_comment(|row| self.mentions(row)) {
            let what = if self.after.status == Status::Blocked { What::Question } else { What::Mentioned };
            return Ok(Some(self.said(what, row)));
        }
        if let Some(row) = self.answer() {
            return Ok(Some(self.said(What::Answered, row)));
        }
        let waits = |task: &Task, reviewed| task.waits_on_operator(reviewed);
        let review = if self.after.status == Status::InReview { open_review(tx, self.after.id)? } else { None };
        let before = self.before.as_ref().map_or_default(|before| waits(before, false));
        let new = |what| waits(&self.after, review.is_some()).contains(&what) && !before.contains(&what);
        if new(WaitsFor::Review) {
            let news = self.news(What::ToReview, Some(&last.actor), last.at);
            return Ok(Some(News { excerpt: self.after.outcome.clone().unwrap_or_default(), ..news }));
        }
        // Theirs all along, and only moved between statuses, it's no news.
        let had = self
            .before
            .as_ref()
            .is_some_and(|before| before.is_open() && before.status != Status::Backlog && before.is_operators());
        if new(WaitsFor::Work) && !had && !self.after.idle {
            return Ok(Some(self.news(What::Assigned, Some(&last.actor), last.at)));
        }
        if let Some(moved) = self.moved(tx)? {
            return Ok(Some(moved));
        }
        // What was said with a move to Blocked is for whom it mentions, and that isn't them.
        if self.entries.iter().any(|row| matches!(row.entry.change, Change::Status { to: Status::Blocked, .. })) {
            return Ok(None);
        }
        Ok(self.last_comment(|row| self.watched(&row.entry.actor)).map(|row| self.said(What::Commented, row)))
    }

    /// The version of its plan that was written for the operator to approve.
    fn plan(&self) -> Option<News> {
        if owner(&self.after) != Actor::Operator {
            return None;
        }
        self.entries.iter().rev().find_map(|row| match row.entry.change {
            Change::Plan { version, event: PlanEvent::Proposed } => Some(News {
                place: Some(Place::Plan(version)),
                ..self.news(What::PlanReady, Some(&row.entry.actor), row.entry.at)
            }),
            _ => None,
        })
    }

    /// The comment that answered their blocked ticket.
    fn answer(&self) -> Option<&HistoryEntry> {
        let already = self.before.as_ref().map_or(&[][..], |before| before.answered());
        let new: Vec<&Party> = self.after.answered().iter().filter(|party| !already.contains(party)).collect();
        if new.is_empty() || owner(&self.after) != Actor::Operator {
            return None;
        }
        self.last_comment(|row| new.iter().any(|party| party.is(&row.entry.actor)))
    }

    /// The move of a ticket they watch that its watchers hear of, but for one to Blocked: the comment with it
    /// asks whoever has to answer.
    fn moved(&self, tx: &Tx<'_>) -> Result<Option<News>, Refused> {
        let moved = self.entries.iter().rev().find_map(|row| match &row.entry.change {
            Change::Status { to, cause, .. } => Some((&row.entry, *to, cause.as_ref())),
            _ => None,
        });
        let Some((entry, to, cause)) = moved else { return Ok(None) };
        if to != self.after.status
            || to == Status::Blocked
            || status_notice(&self.after, to).is_none()
            || !self.watched(&entry.actor)
        {
            return Ok(None);
        }
        let review = match cause {
            Some(Cause::ReviewRequested { review } | Cause::Reviewed { review }) => Some(*review),
            _ => None,
        };
        if let Some(review) = review
            && told_or_done(tx, review, to)?
        {
            return Ok(None);
        }
        let news = self.news(What::Moved { to }, Some(&entry.actor), entry.at);
        Ok(Some(match to {
            Status::Done | Status::InReview => News { excerpt: self.after.outcome.clone().unwrap_or_default(), ..news },
            _ => news,
        }))
    }
}

/// Whether the ticket's move to `to`, which followed from pull request `id`, needs no entry of its own: the
/// request is the pull request's entry, and what the operator opened or merged themselves isn't news.
fn told_or_done(tx: &Tx<'_>, id: PullRequestId, to: Status) -> Result<bool, Refused> {
    let Some(review) = crate::data::review(&tx.read(), id).map_err(invalid)? else { return Ok(false) };
    if to == Status::InReview {
        return Ok(review.awaits_operator() || review.created_by == Actor::Operator);
    }
    // A pull says that it was merged and not by whom: by the operator, if they asked for it here.
    Ok(to == Status::Done && tx.read().was_sent(GITHUB, MERGE, "$.target.review", &id.key()).map_err(invalid)?)
}

fn open_review(tx: &Tx<'_>, ticket: TaskId) -> Result<Option<PullRequest>, Refused> {
    let on = tx.read().filter::<PullRequest>("json_extract(body, '$.on.ticket') = ?2", &[&ticket.key()]);
    Ok(on.map_err(invalid)?.into_iter().rfind(PullRequest::is_open))
}

fn comment(row: &HistoryEntry) -> Option<&str> {
    match &row.entry.change {
        Change::Comment { text, .. } => Some(text),
        _ => None,
    }
}
