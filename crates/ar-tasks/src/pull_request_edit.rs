//! Rewriting what was said on a review, as on a GitHub pull request: its title and summary, and
//! comments once they're posted.
//!
//! Comments carry no id of their own, so one is named by where it is ([`CommentRef`]):
//! - `t3.1`: the second comment (counting from 0) of thread 3. Comments are only appended and a
//!   deleted one stays as a tombstone, so on a local pull request the position never changes. On
//!   GitHub's, a pull can put a comment from there before one that's only here.
//! - `c1766300000`, or `c1766300000.1` for the second one in that second: a comment on the
//!   review's conversation, by the second it was written, in timeline order.
//! - `a1766300000`: the note of the answer sent at that second, in the same way.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::model::{Actor, PullRequestChange, PullRequestEvent, ReviewRequest};
use crate::pull_request::PullRequest;
use crate::tasks::Refused;

/// Which comment of a review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentRef {
    /// Comment `index` of thread `thread`.
    Thread { thread: u64, index: usize },
    /// The `n`th comment on the conversation written at `at`.
    Overview { at: i64, n: usize },
    /// The note of the `n`th answer sent at `at`.
    Answer { at: i64, n: usize },
}

impl fmt::Display for CommentRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = match *self {
            Self::Thread { thread, index } => return write!(f, "t{thread}.{index}"),
            Self::Overview { at, n } => {
                write!(f, "c{at}")?;
                n
            }
            Self::Answer { at, n } => {
                write!(f, "a{at}")?;
                n
            }
        };
        if n > 0 { write!(f, ".{n}") } else { Ok(()) }
    }
}

impl FromStr for CommentRef {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let bad = || format!("{text:?} isn't a comment id: pull_request_get lists them, such as t3.1 or c1766300000");
        let text = text.trim();
        let (kind, rest) = text.split_at_checked(1).ok_or_else(bad)?;
        let (first, second) = match rest.split_once('.') {
            Some((first, second)) => (first, Some(second)),
            None => (rest, None),
        };
        match kind {
            "t" => Ok(Self::Thread {
                thread: first.parse().map_err(|_| bad())?,
                index: second.ok_or_else(bad)?.parse().map_err(|_| bad())?,
            }),
            "c" | "a" => {
                let at = first.parse().map_err(|_| bad())?;
                let n = second.map_or(Ok(0), str::parse).map_err(|_| bad())?;
                Ok(if kind == "c" { Self::Overview { at, n } } else { Self::Answer { at, n } })
            }
            _ => Err(bad()),
        }
    }
}

/// Kept as it's named, `t3.1`.
impl Serialize for CommentRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for CommentRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

/// Whether `what` is the kind of event [`CommentRef`] counts, for conversation comments
/// (`answer: false`) or answers.
fn counted(what: &PullRequestChange, answer: bool) -> bool {
    if answer {
        matches!(what, PullRequestChange::Submitted { .. })
    } else {
        matches!(what, PullRequestChange::Comment { .. })
    }
}

impl ReviewRequest {
    /// What names the conversation comment or answer at `index` of the timeline.
    pub fn event_ref(&self, index: usize) -> Option<CommentRef> {
        let event = self.timeline.get(index)?;
        let answer = matches!(event.what, PullRequestChange::Submitted { .. });
        if !counted(&event.what, answer) {
            return None;
        }
        let n =
            self.timeline[..index].iter().filter(|other| other.at == event.at && counted(&other.what, answer)).count();
        Some(if answer { CommentRef::Answer { at: event.at, n } } else { CommentRef::Overview { at: event.at, n } })
    }

    /// The timeline event `comment` names, for a conversation comment or an answer.
    pub fn event_index(&self, comment: CommentRef) -> Option<usize> {
        let (at, n, answer) = match comment {
            CommentRef::Thread { .. } => return None,
            CommentRef::Overview { at, n } => (at, n, false),
            CommentRef::Answer { at, n } => (at, n, true),
        };
        self.timeline
            .iter()
            .enumerate()
            .filter(|(_, event)| event.at == at && counted(&event.what, answer))
            .nth(n)
            .map(|(i, _)| i)
    }

    /// Who wrote `comment`, if it's there.
    pub fn comment_author(&self, comment: CommentRef) -> Option<&Actor> {
        match comment {
            CommentRef::Thread { thread, index } => Some(&self.thread(thread)?.comments.get(index)?.by),
            _ => Some(&self.timeline.get(self.event_index(comment)?)?.by),
        }
    }

    /// Whether `comment` is private: only in Agent Hub, on a pull request that's on GitHub.
    pub fn comment_is_private(&self, comment: CommentRef) -> bool {
        match comment {
            CommentRef::Thread { thread, index } => {
                self.thread(thread).and_then(|thread| thread.comments.get(index)).is_some_and(|said| said.private)
            }
            _ => self.event_index(comment).is_some_and(|at| self.timeline[at].is_private()),
        }
    }

    /// Whether `comment` is on GitHub yet when it should be (it has no identity there), and so
    /// can't be rewritten there until that's done.
    pub fn comment_is_unsent(&self, comment: CommentRef) -> bool {
        match comment {
            CommentRef::Thread { thread, index } => {
                self.thread(thread).and_then(|thread| thread.comments.get(index)).is_some_and(|c| c.remote.is_none())
            }
            _ => self.event_index(comment).and_then(|i| self.timeline.get(i)).is_some_and(|event| match &event.what {
                PullRequestChange::Comment { remote, .. } | PullRequestChange::Submitted { remote, .. } => {
                    remote.is_none()
                }
                _ => false,
            }),
        }
    }
}

/// What rewriting or deleting a comment did, for what must follow it on a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rewrote {
    /// The comment is the same.
    Nothing,
    Edited,
    /// Its text went; it stays where it is.
    Deleted,
    /// It was a thread's only comment: the thread went with it.
    ThreadRemoved,
}

/// Rewrites `comment` of `review` to `text` at `now`, or (`None`) deletes it.
pub(crate) fn rewrite(
    review: &mut PullRequest,
    comment: CommentRef,
    text: Option<&str>,
    now: i64,
) -> Result<Rewrote, Refused> {
    let id = review.id;
    if review.closed_with_ticket() {
        return Err(Refused::Invalid(format!("Pull request {id} closed with its ticket")));
    }
    let text = text.map(str::trim);
    if text == Some("") {
        return Err(Refused::Invalid("The comment is empty: delete it instead".into()));
    }
    let gone = || Refused::Invalid(format!("Pull request {id} has no comment {comment}: pull_request_get lists them"));
    let request = &mut review.request;
    match comment {
        CommentRef::Thread { thread: number, index } => {
            let thread = request.threads.iter_mut().find(|thread| thread.id == number).ok_or_else(gone)?;
            let only = thread.comments.len() == 1;
            let said = thread.comments.get_mut(index).ok_or_else(gone)?;
            if said.deleted {
                return Err(Refused::Invalid(format!("Comment {comment} is already deleted")));
            }
            match text {
                Some(text) if text == said.text => Ok(Rewrote::Nothing),
                Some(text) => {
                    text.clone_into(&mut said.text);
                    said.edited = Some(now);
                    Ok(Rewrote::Edited)
                }
                None if index == 0 && only => {
                    request.threads.retain(|thread| thread.id != number);
                    forget_thread(request, number);
                    Ok(Rewrote::ThreadRemoved)
                }
                None => {
                    said.text.clear();
                    said.deleted = true;
                    Ok(Rewrote::Deleted)
                }
            }
        }
        CommentRef::Overview { .. } | CommentRef::Answer { .. } => {
            let at = request.event_index(comment).ok_or_else(gone)?;
            let event = &mut request.timeline[at];
            match &mut event.what {
                PullRequestChange::Comment { text: said, edited, deleted, .. } => {
                    if *deleted {
                        return Err(Refused::Invalid(format!("Comment {comment} is already deleted")));
                    }
                    match text {
                        Some(text) if text == said => Ok(Rewrote::Nothing),
                        Some(text) => {
                            text.clone_into(said);
                            *edited = Some(now);
                            Ok(Rewrote::Edited)
                        }
                        None => {
                            said.clear();
                            *deleted = true;
                            Ok(Rewrote::Deleted)
                        }
                    }
                }
                PullRequestChange::Submitted { comment: note, edited, .. } => match (note.as_deref(), text) {
                    (None, _) => Err(Refused::Invalid(format!("{comment} has no note: only a note can be rewritten"))),
                    (Some(old), Some(text)) if old == text => Ok(Rewrote::Nothing),
                    (Some(_), Some(text)) => {
                        *note = Some(text.to_owned());
                        *edited = Some(now);
                        Ok(Rewrote::Edited)
                    }
                    (Some(_), None) => {
                        *note = None;
                        Ok(Rewrote::Deleted)
                    }
                },
                _ => Err(gone()),
            }
        }
    }
}

/// Takes what refers to thread `number`, which is gone, out of the timeline.
fn forget_thread(request: &mut ReviewRequest, number: u64) {
    request.timeline.retain(|event| {
        !matches!(
            event.what,
            PullRequestChange::Commented { thread } | PullRequestChange::Resolved { thread } | PullRequestChange::Reopened { thread }
                if thread == number
        )
    });
    for PullRequestEvent { what, .. } in &mut request.timeline {
        if let PullRequestChange::Submitted { threads, round, .. } = what {
            threads.retain(|thread| *thread != number);
            if let Some(round) = round {
                round.retain(|comment| comment.thread != number);
            }
        }
    }
}

/// Whether `who` wrote the comment (or, for the operator's, the operator does).
pub(crate) fn wrote(request: &ReviewRequest, comment: CommentRef, who: &Actor, for_operator: bool) -> bool {
    request.comment_author(comment).is_some_and(|by| by == who || (for_operator && *by == Actor::Operator))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for name in ["t3.1", "t12.0", "c1766300000", "c1766300000.2", "a5", "a5.1"] {
            assert_eq!(name.parse::<CommentRef>().unwrap().to_string(), name);
        }
        for name in ["", "t3", "x1", "c", "cx", "t.1", "t3.x"] {
            assert!(name.parse::<CommentRef>().is_err(), "{name}");
        }
    }
}
