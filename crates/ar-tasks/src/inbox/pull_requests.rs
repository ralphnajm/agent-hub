//! What's news about a pull request, found by comparing it before and after as its events are
//! ([`crate::events::pull_requests`]): that it waits on the operator's review, that a comment written here mentions
//! them, and what others answered or said.

use ar_data::{Actor as DataActor, Entity as _, Refused, Touched, Tx};

use super::{InboxEntry, NEWS_FOR, News, Place, Subject, What, is_there, seen, tell};
use crate::asked::is_operators_answer;
use crate::data::invalid;
use crate::events::pull_requests::{Item, What as Said, in_round, new_items};
use crate::model::{PullRequestState, Verdict};
use crate::pull_request_edit::CommentRef;
use crate::sync::comment_audience;
use crate::{Actor, Host, Party, PullRequest, PullRequestHost, Task, mentions};

/// Makes the entries of the pull requests among `touched`.
pub(super) fn observe(tx: &mut Tx<'_>, touched: &[Touched]) -> Result<(), Refused> {
    for touched in touched.iter().filter(|touched| touched.kind == PullRequest::KIND) {
        let Some(after) = tx.read().get::<PullRequest>(&touched.id).map_err(invalid)? else {
            let id = touched.id.parse().map_err(Refused::Invalid)?;
            tx.delete::<InboxEntry>(&Subject::PullRequest(id).to_string());
            continue;
        };
        let subject = Subject::PullRequest(after.id);
        if *tx.actor() == DataActor::Operator {
            let now = tx.now();
            seen(tx, &subject, now)?;
            continue;
        }
        let hidden = after.request.hosted.as_ref().is_some_and(|hosted| !hosted.in_scope);
        if hidden || !is_there(&tx.read(), &subject).map_err(invalid)? {
            continue;
        }
        let before = touched.before::<PullRequest>().map_err(invalid)?;
        let mut new = new_items(before.as_ref(), &after);
        let own = new.iter().filter(|item| is_own(&after, item)).map(|item| item.at).max();
        if let Some(at) = own {
            seen(tx, &subject, at)?;
        }
        // What was said before the operator's own last word isn't new to them, nor is what's too old.
        new.retain(|item| !is_own(&after, item) && item.at >= own.unwrap_or(i64::MIN) && item.at > tx.now() - NEWS_FOR);
        let ticket = match after.ticket() {
            Some(ticket) => tx.read().get::<Task>(&ticket.key()).map_err(invalid)?,
            None => None,
        };
        let pulled = matches!(tx.actor(), DataActor::Connector { name } if name == Host::Github.key());
        let news = requested(before.as_ref(), &after, &new, tx.now())
            .or_else(|| mentioned(&after, &new))
            .or_else(|| answered(&after, &new))
            .or_else(|| commented(&after, ticket.as_ref(), &new, pulled));
        if let Some(news) = news {
            tell(tx, news)?;
        }
    }
    Ok(())
}

/// Whether the operator did it: an agent that answers a local one records what they told it.
fn is_own(review: &PullRequest, item: &Item<'_>) -> bool {
    match item.by {
        Actor::Operator => true,
        by => matches!(item.what, Said::Round(verdict) if is_operators_answer(review, by, verdict)),
    }
}

/// The pull request `review`, as it is, waiting on the operator's review, as of `at`.
pub(super) fn waiting(review: &PullRequest, by: Option<&Actor>, excerpt: &str, at: i64) -> News {
    News {
        subject: Subject::PullRequest(review.id),
        what: What::ReviewRequested,
        by: by.cloned(),
        excerpt: excerpt.to_owned(),
        private: false,
        place: None,
        at,
    }
}

/// That it newly waits on the operator's review, or its author asks them again: so now, however old what led to it.
fn requested(before: Option<&PullRequest>, after: &PullRequest, new: &[Item<'_>], now: i64) -> Option<News> {
    // One of theirs with changes requested waits on them too, which the answer says.
    if !after.awaits_operator() || after.state() == PullRequestState::ChangesRequested {
        return None;
    }
    let operator = Party::operator();
    let update = new.iter().rev().find(|item| item.what == Said::Update);
    if before.is_some_and(PullRequest::awaits_operator) && update.is_none() {
        return None;
    }
    let added = new.iter().rev().find(|item| matches!(item.what, Said::Added(party) if *party == operator));
    let host = after.host().remote().map(|host| Actor::Host { host });
    let (by, said) = match (added, update) {
        (Some(added), _) => (Some(added.by), added.text),
        // What its author said of the update is the comment right after it.
        (None, Some(update)) => (Some(update.by), said_with(update, new).map_or("", |said| said.text)),
        (None, None) if before.is_none() => (Some(&after.created_by), ""),
        // The host doesn't say who asked.
        (None, None) => (host.as_ref(), ""),
    };
    Some(waiting(after, by, said, now))
}

/// The comment that came with `update`.
fn said_with<'a, 'b>(update: &Item<'_>, new: &'b [Item<'a>]) -> Option<&'b Item<'a>> {
    new.iter().find(|item| {
        item.what == Said::Comment
            && item.event == update.event.map(|n| n + 1)
            && (item.at, item.by) == (update.at, update.by)
    })
}

/// Whether `review` is the operator's to follow: they opened it, or review it.
fn is_operators(review: &PullRequest) -> bool {
    review.created_by == Actor::Operator || review.has_reviewer(&Party::operator())
}

/// The last comment or answer that mentions the operator, whoever's the pull request is. Only one written here does:
/// what's written on GitHub names accounts there, and GitHub tells of those itself.
fn mentioned(review: &PullRequest, new: &[Item<'_>]) -> Option<News> {
    let item = new
        .iter()
        .filter(|item| matches!(item.what, Said::Comment | Said::Line { .. } | Said::Round(_)))
        .filter(|item| item.remote.is_none() && matches!(item.by, Actor::Bot { .. } | Actor::Agent { .. }))
        .filter(|item| mentions::parties(item.text).contains(&Party::operator()))
        .max_by_key(|item| item.at)?;
    let (text, place) = said(review, item, new)?;
    Some(news(review, What::Mentioned, item, text, place))
}

/// The last answer to it with a verdict.
fn answered(review: &PullRequest, new: &[Item<'_>]) -> Option<News> {
    if !is_operators(review) {
        return None;
    }
    let (item, verdict) = new
        .iter()
        .filter_map(|item| match item.what {
            // Merging it without an answer notes one: its ticket says that it's done.
            Said::Round(Verdict::Merge) if review.request.merged.is_some() => None,
            Said::Round(Verdict::Commented) => None,
            Said::Round(verdict) => Some((item, verdict)),
            _ => None,
        })
        .max_by_key(|(item, _)| item.at)?;
    let (text, place) = said(review, item, new)?;
    Some(news(review, What::Reviewed { verdict: verdict.clone() }, item, text, place))
}

/// The last thing said on it by someone the operator hears: here as its other participants do, and on GitHub
/// (`pulled`) when they opened it or review it.
fn commented(review: &PullRequest, ticket: Option<&Task>, new: &[Item<'_>], pulled: bool) -> Option<News> {
    let hears =
        |by: &Actor| is_operators(review) || !pulled && comment_audience(review, ticket, by).contains(&Actor::Operator);
    let with_updates: Vec<Option<usize>> = new
        .iter()
        .filter(|item| item.what == Said::Update)
        .filter_map(|update| said_with(update, new))
        .map(|item| item.event)
        .collect();
    new.iter()
        .filter(|item| match item.what {
            // Agent Hub's own word on it, as that it's gone from GitHub.
            Said::Comment if item.remote.is_none() && matches!(item.by, Actor::Host { .. }) => false,
            Said::Comment => !with_updates.contains(&item.event),
            Said::Line { .. } | Said::Round(Verdict::Commented) => true,
            _ => false,
        })
        .filter(|item| hears(item.by))
        .filter_map(|item| Some((item, said(review, item, new)?)))
        .filter(|(_, (text, _))| !text.trim().is_empty())
        .max_by_key(|(item, _)| item.at)
        .map(|(item, (text, place))| news(review, What::Commented, item, text, place))
}

/// What `item` says and where: an answer without words of its own says what its first comment on a line does.
fn said<'a>(review: &PullRequest, item: &Item<'a>, new: &[Item<'a>]) -> Option<(&'a str, CommentRef)> {
    if let Said::Line { thread, index } = item.what {
        return Some((item.text, CommentRef::Thread { thread, index }));
    }
    let event = item.event?;
    if item.text.trim().is_empty() {
        let round = in_round(&review.request.timeline.get(event)?.what);
        let line = new.iter().find_map(|line| match line.what {
            Said::Line { thread, index } if round.contains(&(thread, index)) => {
                Some((line.text, CommentRef::Thread { thread, index }))
            }
            _ => None,
        });
        if line.is_some() {
            return line;
        }
    }
    Some((item.text, review.request.event_ref(event)?))
}

fn news(review: &PullRequest, what: What, item: &Item<'_>, text: &str, place: CommentRef) -> News {
    // What it says may be its first comment's on a line, which has a state of its own.
    let private = review.host() == PullRequestHost::Github && review.request.comment_is_private(place);
    News {
        subject: Subject::PullRequest(review.id),
        what,
        by: Some(item.by.clone()),
        excerpt: text.to_owned(),
        private,
        place: Some(Place::Said(place)),
        at: item.at,
    }
}
