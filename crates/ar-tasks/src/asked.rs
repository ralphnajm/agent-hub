//! Whom the operator's reply on a ticket or a pull request goes to: whoever asked them something there.
//!
//! A comment that mentions the operator ([`crate::mentions`]) asks them, and their next word in the same place is
//! the reply: on the ticket, on the pull request's conversation (where a review answers too) or in the thread. So who
//! asked is read off what was said there since the operator's last word, and nothing is kept beside it. In a
//! ticket's thread ([`crate::replies`]) all who wrote there hear the operator, whether they asked or not. Only bots
//! and agents can be told; [`crate::sync`] tells them, unless they hear it anyway as the owner, a watcher or the author.

use ar_data::{Reader, Refused};

use crate::data::{HistoryEntry, invalid};
use crate::history::{Change, ReplyTo};
use crate::mentions::{self, Mentionable};
use crate::model::{Actor, CommentThread, Party, PullRequestChange, Task, Verdict};
use crate::pull_request::{PullRequest, PullRequestNews};
use crate::tasks::{Op, Tasks};
use crate::{PullRequestHost, Role};

/// Whether `text`, said by `by`, asks the operator something, and can be told the reply.
fn asks(by: &Actor, text: &str) -> bool {
    matches!(by, Actor::Bot { .. } | Actor::Agent { .. }) && mentions::parties(text).contains(&Party::operator())
}

fn add<'a>(askers: &mut Vec<&'a Actor>, by: &'a Actor) {
    if !askers.contains(&by) {
        askers.push(by);
    }
}

/// Whom the operator's comment on `task` replies to, by its `history` from before it. In the thread of comment
/// `thread`, those who wrote there; else those who asked them something since their last comment outside a thread,
/// but what they answered in its own thread. Not an agent whose work on it went on in another thread: that one
/// hears the operator now.
pub(crate) fn on_ticket(task: &Task, history: &[HistoryEntry], thread: Option<u64>) -> Vec<Actor> {
    let worked = |by: &Actor| {
        let Actor::Agent { thread } = by else { return false };
        task.threads.planner.as_ref() == Some(thread)
            || history.iter().any(|row| match &row.entry.change {
                Change::Started { thread: on } | Change::Linked { thread: on, executing: true } => on == thread,
                _ => false,
            })
    };
    let replaced =
        |by: &Actor| worked(by) && task.work_thread().is_some_and(|now| *by != Actor::Agent { thread: now.clone() });
    let mut askers = Vec::new();
    // The threads the operator replied in after what's read now.
    let mut answered: Vec<u64> = Vec::new();
    for row in history.iter().rev() {
        let (Change::Comment { text, reply_to, .. }, Some(root)) = (&row.entry.change, crate::replies::root(row))
        else {
            continue;
        };
        let by = &row.entry.actor;
        if let Some(thread) = thread {
            if root == thread && matches!(by, Actor::Bot { .. } | Actor::Agent { .. }) {
                add(&mut askers, by);
            }
        } else if *by == Actor::Operator {
            match reply_to {
                Some(ReplyTo::Entry(root)) => answered.push(*root),
                Some(ReplyTo::Remote(_)) => {}
                None => break,
            }
        } else if asks(by, text) && !answered.contains(&root) {
            add(&mut askers, by);
        }
    }
    askers.into_iter().filter(|by| !replaced(by)).cloned().collect()
}

/// Whether `by`'s answer to `review` is the operator's: their own, or one they gave an agent in chat, which it
/// recorded on a local pull request.
pub(crate) fn is_operators_answer(review: &PullRequest, by: &Actor, verdict: &Verdict) -> bool {
    *by == Actor::Operator
        || matches!(by, Actor::Agent { .. }) && review.host() == PullRequestHost::Local && *verdict != Verdict::Merge
}

/// Something just said on a pull request.
pub(crate) struct Said<'a> {
    /// The thread it was said in; none for the conversation.
    pub thread: Option<&'a CommentThread>,
    pub text: &'a str,
    pub private: bool,
    /// Whom it replies to: those who asked the operator something there. Empty for what others say.
    askers: Vec<&'a Actor>,
}

impl Said<'_> {
    /// Whether it's for `to`: it replies to them or mentions them.
    pub fn is_for(&self, to: &Actor) -> bool {
        self.askers.contains(&to) || self.mentioned().contains(to)
    }

    /// The bots it mentions.
    fn mentioned(&self) -> Vec<Actor> {
        let parties = mentions::parties(self.text);
        parties.iter().filter_map(Party::actor).filter(|to| matches!(to, Actor::Bot { .. })).collect()
    }

    /// Everyone it's for.
    pub fn people(&self) -> Vec<Actor> {
        let mut people: Vec<Actor> = self.askers.iter().map(|by| (*by).clone()).collect();
        people.extend(self.mentioned().into_iter().filter(|to| !self.askers.contains(&to)));
        people
    }
}

/// What `actor` said on `review` with `news`, its last.
pub(crate) fn said<'a>(review: &'a PullRequest, actor: &Actor, news: &PullRequestNews) -> Vec<Said<'a>> {
    let request = &review.request;
    let in_thread = |number: u64, index: usize, reply: bool| {
        let thread = request.thread(number)?;
        let comment = thread.comments.get(index)?;
        let askers = if reply { in_thread(thread, index) } else { Vec::new() };
        Some(Said { thread: Some(thread), text: &comment.text, private: comment.private, askers })
    };
    let own = *actor == Actor::Operator;
    match news {
        PullRequestNews::Said { thread, .. } => {
            let last = request.thread(*thread).map_or(0, |thread| thread.comments.len().saturating_sub(1));
            in_thread(*thread, last, own).into_iter().collect()
        }
        PullRequestNews::Commented => {
            let Some(at) = request.timeline.len().checked_sub(1) else { return Vec::new() };
            let PullRequestChange::Comment { text, private, .. } = &request.timeline[at].what else {
                return Vec::new();
            };
            let askers = if own { on_conversation(review, at) } else { Vec::new() };
            vec![Said { thread: None, text, private: *private, askers }]
        }
        PullRequestNews::Answered { verdict, .. } => {
            let own = is_operators_answer(review, actor, verdict);
            let answer = request
                .timeline
                .iter()
                .rposition(|event| matches!(event.what, PullRequestChange::Submitted { .. }) && event.by == *actor);
            let Some(at) = answer else { return Vec::new() };
            let PullRequestChange::Submitted { comment, round, private, .. } = &request.timeline[at].what else {
                return Vec::new();
            };
            let askers = if own { on_conversation(review, at) } else { Vec::new() };
            let note = Said { thread: None, text: comment.as_deref().unwrap_or(""), private: *private, askers };
            let lines = round.iter().flatten().filter_map(|line| in_thread(line.thread, line.index, own));
            std::iter::once(note).chain(lines).collect()
        }
        _ => Vec::new(),
    }
}

/// Who asked the operator something in `thread` since their last word there, before its comment `index`.
fn in_thread(thread: &CommentThread, index: usize) -> Vec<&Actor> {
    let mut askers = Vec::new();
    for comment in thread.comments[..index].iter().rev() {
        if comment.by == Actor::Operator {
            break;
        }
        if asks(&comment.by, &comment.text) {
            add(&mut askers, &comment.by);
        }
    }
    askers
}

/// The same on `review`'s conversation, before entry `at` of its timeline.
fn on_conversation(review: &PullRequest, at: usize) -> Vec<&Actor> {
    let mut askers = Vec::new();
    for event in review.request.timeline[..at].iter().rev() {
        let text = match &event.what {
            PullRequestChange::Comment { .. } if event.by == Actor::Operator => break,
            PullRequestChange::Submitted { verdict, .. } if is_operators_answer(review, &event.by, verdict) => break,
            PullRequestChange::Comment { text, .. } => text.as_str(),
            PullRequestChange::Submitted { comment, .. } => comment.as_deref().unwrap_or_default(),
            _ => continue,
        };
        if asks(&event.by, text) {
            add(&mut askers, &event.by);
        }
    }
    askers
}

/// Whom a comment can mention: the operator, and the bots there are.
fn mentionable(read: &Reader<'_>) -> Result<Vec<Mentionable>, Refused> {
    let operator = read.get::<crate::people::Person>(crate::OPERATOR).map_err(invalid)?;
    let mut parties = vec![Mentionable::operator(operator.as_ref().map(|person| person.name.as_str()))];
    let bots = ar_store::bots::all(read).map_err(invalid)?;
    parties.extend(bots.iter().filter(|bot| bot.deleted.is_none()).map(|bot| Mentionable::bot(&bot.id, &bot.name)));
    Ok(parties)
}

/// Makes the plain `@name`s in what `op` says on a pull request mentions, whoever says it and from wherever. What goes
/// to GitHub stays as it was written: a mention is a link only Agent Hub knows.
pub(crate) fn resolve(read: &Reader<'_>, tasks: &Tasks, role: &Role, op: &mut Op) -> Result<(), Refused> {
    let goes = match op {
        Op::Private(_) => false,
        Op::ForOperator(_) => true,
        _ => *role == Role::Operator,
    };
    let mut texts: Vec<&mut String> = Vec::new();
    match op.unwrapped_mut() {
        Op::ReviewComment { id, thread, text: Some(text), .. } => {
            let Some(review) = tasks.review(*id) else { return Ok(()) };
            let private = thread.is_some_and(|thread| in_private_thread(review, thread));
            if review.remote.is_none() || !goes || private {
                texts.push(text);
            }
        }
        Op::EditReviewComment { id, comment, text: Some(text) } => {
            let Some(review) = tasks.review(*id) else { return Ok(()) };
            if review.remote.is_none() || review.request.comment_is_private(*comment) {
                texts.push(text);
            }
        }
        Op::Answer { id, answer } => {
            let Some(review) = tasks.review(*id) else { return Ok(()) };
            let stays = review.remote.is_none() || !goes;
            texts.extend(answer.comment.as_mut().filter(|_| stays));
            let lines = answer.line_comments.iter_mut().filter(|line| stays || line.private);
            texts.extend(lines.map(|line| &mut line.text));
            let replies = answer.replies.iter_mut();
            let replies = replies.filter(|to| stays || to.private || in_private_thread(review, to.thread));
            texts.extend(replies.map(|reply| &mut reply.text));
        }
        // What's said of an update is a comment; of a new one it's the summary, which may go to GitHub.
        Op::RequestReview { review, .. } => {
            let thread = review.thread.clone().or_else(|| match role {
                Role::Agent { thread } => Some(thread.clone()),
                _ => None,
            });
            let on = tasks.review_request_on(review.ticket, thread.as_ref());
            if on.is_ok_and(|on| matches!(tasks.review_for_request(&on), Ok(Some(_)))) {
                texts.push(&mut review.request.summary);
            }
        }
        _ => {}
    }
    texts.retain(|text| text.contains('@'));
    if texts.is_empty() {
        return Ok(());
    }
    let mentionable = mentionable(read)?;
    for text in texts {
        *text = mentions::resolve(text, &mentionable);
    }
    Ok(())
}

fn in_private_thread(review: &PullRequest, thread: u64) -> bool {
    review.request.thread(thread).is_some_and(CommentThread::is_private)
}

#[cfg(test)]
mod tests;
