//! Replies to a ticket's comments: a comment names the one it answers ([`ReplyTo`]), and all of them that answer
//! the same one are its thread, one level deep as in Linear. A reply to a reply goes to the thread's first comment.
//!
//! In tools a comment is named by its number in the ticket's history, as `c12`.

use ar_data::{Reader, Refused as DataRefused, Tx};
use ar_store::automation_events::quoted;
use ar_store::quoting::lines;

use crate::data::{HistoryEntry, history_rows, invalid};
use crate::history::{Change, ReplyTo};
use crate::model::{Actor, TaskId};
use crate::tasks::{Op, Refused, Tasks};

/// The thread a reply went to, for those who hear of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    /// Its first comment, by its number in the ticket's history.
    pub root: u64,
    /// Who wrote that one, and its first line.
    pub by: Actor,
    pub starts: String,
}

impl Thread {
    /// Its first comment, as `to` is told of it: `your comment c12 ("Which one?")`. The line it starts with is on
    /// one line in quotes, as it can be anyone's.
    pub(crate) fn told(&self, to: &Actor, writer: impl Fn(&Actor) -> String) -> String {
        let (name, starts) = (name(self.root), quoted(&self.starts));
        if self.by == *to {
            format!("your comment {name} ({starts})")
        } else {
            format!("{name} by {} ({starts})", writer(&self.by))
        }
    }
}

/// How comment `n` of a ticket is named in tools: `c12`.
pub fn name(n: u64) -> String {
    format!("c{n}")
}

/// The number of the comment `name` names.
pub fn number(name: &str) -> Option<u64> {
    let name = name.trim();
    name.strip_prefix(['c', 'C']).unwrap_or(name).parse().ok()
}

/// The first comment of the thread `row` is in, itself if it starts one; none for what's no comment. A reply
/// whose comment isn't here yet stands on its own.
pub fn root(row: &HistoryEntry) -> Option<u64> {
    match &row.entry.change {
        Change::Comment { reply_to: Some(ReplyTo::Entry(root)), .. } => Some(*root),
        Change::Comment { .. } => Some(row.n),
        _ => None,
    }
}

/// `text`'s first line with words.
fn first_line(text: &str) -> String {
    let text = crate::mentions::plain(text);
    lines(&text).map(str::trim).find(|line| !line.is_empty()).unwrap_or_default().to_owned()
}

/// Whether comment `row` is private.
fn is_private(row: &HistoryEntry) -> bool {
    matches!(row.entry.change, Change::Comment { private: true, .. })
}

/// The comment `to` of `task` and the first one of its thread, among `rows`.
fn find<'a>(
    tasks: &Tasks,
    task: TaskId,
    rows: &'a [HistoryEntry],
    to: u64,
) -> Result<(&'a HistoryEntry, &'a HistoryEntry), Refused> {
    let comment = |n: u64| rows.iter().find(|row| row.n == n && root(row).is_some());
    let missing =
        || Refused::Invalid(format!("{} has no comment {}: task_get lists them", tasks.known_key(task), name(to)));
    let named = comment(to).ok_or_else(missing)?;
    let first = root(named).and_then(comment).ok_or_else(missing)?;
    Ok((named, first))
}

/// Why nobody posts a reply for the operator in a thread that's only here.
fn stays_here(to: u64) -> Refused {
    Refused::NotAllowed(format!("{} is private: it's only in Agent Hub, so leave out for_operator", name(to)))
}

/// Whether a reply to comment `to` of `task` can be made, `for_operator` or not, or why not.
pub fn check(
    read: &Reader<'_>,
    tasks: &Tasks,
    task: TaskId,
    to: u64,
    for_operator: bool,
) -> Result<Result<(), Refused>, ar_data::Error> {
    let rows = history_rows(read, task)?;
    Ok(find(tasks, task, &rows, to).and_then(|(named, first)| {
        if for_operator && (is_private(named) || is_private(first)) { Err(stays_here(to)) } else { Ok(()) }
    }))
}

/// Has a reply go to the first comment of the thread it names, kept private in a private one; the thread, or
/// why it can't. None for any other op.
pub(crate) fn resolve(
    read: &Reader<'_>,
    tasks: &Tasks,
    op: &mut Op,
) -> Result<Result<Option<Thread>, Refused>, DataRefused> {
    let Op::Reply { to, op } = op else { return Ok(Ok(None)) };
    let Some(task) = op.task().filter(|id| tasks.get(*id).is_some()) else { return Ok(Ok(None)) };
    let rows = history_rows(read, task).map_err(invalid)?;
    let (named, first) = match find(tasks, task, &rows, *to) {
        Ok(found) => found,
        Err(refused) => return Ok(Err(refused)),
    };
    if is_private(named) || is_private(first) {
        if matches!(op.unwrapped(), Op::CommentForOperator { .. }) {
            return Ok(Err(stays_here(*to)));
        }
        if !matches!(**op, Op::Private(_)) {
            **op = Op::Private(op.clone());
        }
    }
    *to = first.n;
    let Change::Comment { text, .. } = &first.entry.change else { return Ok(Ok(None)) };
    Ok(Ok(Some(Thread { root: first.n, by: first.entry.actor.clone(), starts: first_line(text) })))
}

/// Gives each reply of `task` that names its comment by its id on the host that comment's number, once it's
/// here. `pending` has the comments on their way to the host: their entries, by the id they'll have.
pub(crate) fn settle(
    tx: &mut Tx<'_>,
    task: TaskId,
    pending: &std::collections::BTreeMap<String, String>,
) -> Result<(), DataRefused> {
    let rows = history_rows(&tx.read(), task).map_err(invalid)?;
    let waits =
        |row: &&HistoryEntry| matches!(row.entry.change, Change::Comment { reply_to: Some(ReplyTo::Remote(_)), .. });
    if !rows.iter().any(|row| waits(&row)) {
        return Ok(());
    }
    let on_host = |id: &str| {
        let found = rows.iter().find(|row| {
            matches!(&row.entry.change, Change::Comment { remote: Some(remote), .. } if remote.id.as_deref() == Some(id))
        });
        found.map(|row| row.n).or_else(|| {
            let entry = pending.get(id)?;
            rows.iter().find(|row| HistoryEntry::key(row.task, row.n) == *entry).map(|row| row.n)
        })
    };
    // Where each reply goes: what was said here to one that stood on its own goes along with it.
    let settled = |n: u64| {
        rows.iter().find(|row| row.n == n).and_then(|row| match &row.entry.change {
            Change::Comment { reply_to: Some(ReplyTo::Remote(id)), .. } => on_host(id).filter(|root| *root != n),
            _ => None,
        })
    };
    for row in &rows {
        let Change::Comment { reply_to: Some(to), .. } = &row.entry.change else { continue };
        let root = match to {
            ReplyTo::Remote(_) => settled(row.n),
            ReplyTo::Entry(root) => settled(*root),
        };
        let Some(root) = root else { continue };
        let mut moved = row.clone();
        if let Change::Comment { reply_to, .. } = &mut moved.entry.change {
            *reply_to = Some(ReplyTo::Entry(root));
        }
        tx.put(&moved);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
