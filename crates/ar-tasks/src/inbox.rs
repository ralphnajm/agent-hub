//! The operator's inbox: what's new for them, one entry for each ticket, pull request and chat,
//! and for each thing a bot, or the agent of a chat, wrote to them ([`crate::bot_posts`]).
//!
//! An entry says what happened last, who did it and where in its subject, and opens the subject itself. News
//! about the same subject takes the entry over, makes it unread and moves it up. Entries are made from what each
//! action changed, in its transaction ([`observe`]), whoever did it: the operator's bots and agents here, or a
//! host's pull. What the operator did themselves never makes one, and marks the subject's entry read.
//!
//! The rules for what's news are in [`tickets`], [`pull_requests`] and [`posts`]. What an agent asks in a chat, and that one
//! stopped or failed, isn't in the data layer to be found there: the app says it ([`InboxAction::Happened`]), and
//! that it's over ([`InboxAction::Settled`]). An [`InboxAction`] writes entries only: deleting one changes nothing
//! about its subject, and nothing here goes to a host.

mod posts;
mod pull_requests;
mod seed;
#[cfg(test)]
mod tests;
mod tickets;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use ar_data::{Action, Actor as DataActor, Entity, Error, Hub, Reader, Refused, Touched, Tx};
use ar_store::automation_events::one_line;
use ar_store::bots::Bot;
use ar_store::thread_data::StoredThread;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::bot_posts::{self, BotPost, BotPostId, PostKind};
use crate::data::{HistoryEntry, invalid};
use crate::model::Verdict;
use crate::pull_request_edit::CommentRef;
use crate::{Actor, PullRequest, PullRequestHost, PullRequestId, Status, Task, TaskId};

pub use seed::{Seed, seeded, tell_unread_chats};

/// How long an entry stays after its last news once it's read, in seconds.
pub const KEEP_READ: i64 = 30 * 24 * 3600;

/// What was said or answered longer ago than this isn't news when it's first seen, in seconds. Longer than an
/// automation's event has: it only tells the operator, who finds it there after some days with the app closed.
const NEWS_FOR: i64 = 7 * 24 * 3600;

/// The longest an excerpt gets, in characters.
const EXCERPT: usize = 200;

/// The kinds a view of the inbox follows.
pub const KINDS: &[&str] = &[InboxEntry::KIND];

/// What [`observe`] finds the news in.
const OBSERVED: &[&str] =
    &[Task::KIND, HistoryEntry::KIND, PullRequest::KIND, StoredThread::KIND, Bot::KIND, BotPost::KIND];

/// What an entry is about; there's one entry for each. Stored as `ticket:t42`, `pull_request:r9`,
/// `thread:<id>` or `post:bp3`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Subject {
    Ticket(TaskId),
    PullRequest(PullRequestId),
    /// A chat of the operator's or a bot's own, by its thread's id; never a thread that works for a bot.
    Thread(String),
    /// What a bot wrote to them.
    Post(BotPostId),
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ticket(id) => write!(f, "ticket:{}", id.key()),
            Self::PullRequest(id) => write!(f, "pull_request:{}", id.key()),
            Self::Thread(id) => write!(f, "thread:{id}"),
            Self::Post(id) => write!(f, "post:{id}"),
        }
    }
}

impl FromStr for Subject {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.split_once(':') {
            Some(("ticket", id)) => id.parse().map(Self::Ticket),
            Some(("pull_request", id)) => id.parse().map(Self::PullRequest),
            Some(("thread", id)) if !id.is_empty() => Ok(Self::Thread(id.to_owned())),
            Some(("post", id)) => id.parse().map(Self::Post),
            _ => Err(format!("{text} isn't what an inbox entry is about")),
        }
    }
}

impl Serialize for Subject {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Subject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

/// What happened; the interface has the words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum What {
    /// The ticket is the operator's now, and theirs to do.
    Assigned,
    /// A comment asks them something, and the ticket is blocked on their answer.
    Question,
    /// A comment mentions them.
    Mentioned,
    /// A version of the ticket's plan waits on their approval.
    PlanReady,
    /// The ticket's finished work waits for them to look at it.
    ToReview,
    /// Whom their blocked ticket waited on answered: it's theirs to move on.
    Answered,
    /// A ticket they watch moved.
    Moved { to: Status },
    /// Someone commented on a ticket they watch, or on a pull request.
    Commented,
    /// The pull request waits on their review.
    ReviewRequested,
    /// Someone reviewed the pull request.
    Reviewed { verdict: Verdict },
    /// The chat's agent asks them a question.
    Asks,
    /// The chat's agent asks to use `tool`.
    AsksToUse { tool: String },
    /// The ticket's agent ended its turn without completing it.
    Stopped,
    /// The ticket's agent failed for good, or the one of a chat without a ticket, or the bot in its own chat.
    Failed,
    /// A turn of the chat ended out of the operator's sight, with what was said last, if anything; or the bot
    /// answered them under what it wrote.
    Replied,
    /// The bot can't take what its workers ask.
    Unavailable,
    /// The bot wrote to them.
    Posted { kind: PostKind },
}

impl What {
    /// Whether it's of an agent's turn, which the app says and takes back.
    fn of_agent(&self) -> bool {
        matches!(self, Self::Asks | Self::AsksToUse { .. } | Self::Stopped | Self::Failed | Self::Unavailable)
    }

    /// What stays so until it's settled, about which `excerpt` was said: said again meanwhile, it's no news. An
    /// agent asks again after a restart, in a request with another id, so this goes by the words.
    fn standing(&self, excerpt: &str) -> Option<String> {
        match self {
            Self::Asks => Some(format!("asks: {excerpt}")),
            Self::AsksToUse { tool } => Some(format!("asks to use {tool}: {excerpt}")),
            Self::Unavailable => Some("unavailable".into()),
            _ => None,
        }
    }
}

/// Where in its subject something happened, for the page to open at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "at", rename_all = "snake_case")]
pub enum Place {
    /// The ticket's comment that's entry `n` of its history ([`HistoryEntry::n`]).
    Comment(u64),
    /// This version of the ticket's plan.
    Plan(u32),
    /// This comment or answer on the pull request.
    Said(CommentRef),
    /// The reply with this number under what a bot wrote.
    Reply(u32),
}

/// Something that happened to a subject, to tell the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct News {
    pub subject: Subject,
    pub what: What,
    /// None when nobody is known to have done it.
    pub by: Option<Actor>,
    /// What was said, if something was; kept as one short line.
    pub excerpt: String,
    /// Whether that's a private comment.
    pub private: bool,
    pub place: Option<Place>,
    /// Unix seconds.
    pub at: i64,
}

/// An entry of the inbox: the last news about its subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxEntry {
    pub subject: Subject,
    /// What a bot's post is called; the others' names are read where they are, as they change.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    pub what: What,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
    /// The start of what was said, on one line.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub excerpt: String,
    /// Whether that's from a private comment: one that stays in Agent Hub, on an item of a host.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Place>,
    /// When it happened, in Unix seconds.
    pub at: i64,
    pub unread: bool,
    /// How many times there was news about it: it only goes up, so what's followed by it is told once.
    pub n: u64,
    /// The operator deleted it: it's in no list, until there's news again or it's restored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
    /// What was told and still waits, such as each question of a chat ([`What::standing`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<String>,
}

impl Entity for InboxEntry {
    const KIND: &'static str = "inbox_entry";
    fn id(&self) -> String {
        self.subject.to_string()
    }
}

impl InboxEntry {
    /// The entry of `news`, taking the place of `last`, the one its subject has.
    fn of(news: News, last: Option<&Self>) -> Self {
        let excerpt = one_line(&crate::mentions::shown(&news.excerpt), EXCERPT);
        let standing = news.what.standing(&excerpt);
        Self {
            waits: last.map_or_default(|last| last.waits.clone()).into_iter().chain(standing).collect(),
            title: last.map_or_default(|last| last.title.clone()),
            subject: news.subject,
            what: news.what,
            by: news.by,
            excerpt,
            private: news.private,
            place: news.place,
            // What a host tells late still moves it up, never down.
            at: last.map_or(news.at, |last| last.at.max(news.at)),
            unread: true,
            n: last.map_or(0, |last| last.n) + 1,
            deleted: false,
        }
    }

    /// Whether it's only that a turn of a chat ended, which the chat's row says where it has one.
    pub fn is_chat_reply(&self) -> bool {
        matches!((&self.subject, &self.what), (Subject::Thread(_), What::Replied))
    }

    /// Whether the entry stays when its chat replies: what it asked or came to is unread, or still waits.
    fn outlasts_reply(&self) -> bool {
        !self.is_chat_reply() && (self.unread && !self.deleted || !self.waits.is_empty())
    }

    /// Whether the entry says what `new` does already: what's in a place of its own happens there once, and what
    /// waits is said once until it's settled.
    fn says(&self, new: &Self) -> bool {
        match new.what.standing(&new.excerpt) {
            Some(standing) => self.waits.contains(&standing),
            None => new.place.is_some() && self.place == new.place && self.what == new.what,
        }
    }
}

/// The inbox as it's shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inbox {
    /// The entries not deleted, newest first.
    pub entries: Vec<InboxEntry>,
    /// How many of them are unread.
    pub unread: usize,
    /// What the bots' posts are called, also those whose entries were deleted.
    pub titles: BTreeMap<BotPostId, String>,
}

/// The inbox as it is now.
pub fn load(read: &Reader<'_>) -> Result<Inbox, Error> {
    let mut entries = read.all::<InboxEntry>()?;
    let titles = entries.iter().filter_map(|entry| match &entry.subject {
        Subject::Post(id) => Some((*id, entry.title.clone())),
        _ => None,
    });
    let titles = titles.collect();
    entries.retain(|entry| !entry.deleted);
    entries.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.subject.cmp(&a.subject)));
    let unread = entries.iter().filter(|entry| entry.unread).count();
    Ok(Inbox { entries, unread, titles })
}

/// A change to the inbox: the operator's, but for [`Self::Happened`] and [`Self::Settled`], which the app says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxAction {
    Read(Subject),
    Unread(Subject),
    /// Takes the entry out of the inbox. Its subject stays as it is.
    Delete(Subject),
    /// Takes back [`Self::Delete`].
    Restore(Subject),
    /// Marks these read: the ones listed, as a chat's reply isn't.
    ReadAll(Vec<Subject>),
    /// Deletes those of these that are read.
    DeleteRead(Vec<Subject>),
    /// Something happened that isn't in the data layer, where [`observe`] would find it, such as in a thread.
    /// Said again of the same place, or while it still waits, as after a restart, it does nothing.
    Happened(News),
    /// What an agent asked or came to is over: nothing waits any more, and when it was `dealt_with` (answered, or
    /// the agent went on) rather than cut short, the entry is read. Other news about the subject stays as it is.
    Settled {
        subject: Subject,
        dealt_with: bool,
    },
}

impl Action for InboxAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Read(_) => "inbox.read",
            Self::Unread(_) => "inbox.unread",
            Self::Delete(_) => "inbox.delete",
            Self::Restore(_) => "inbox.restore",
            Self::ReadAll(_) => "inbox.read_all",
            Self::DeleteRead(_) => "inbox.delete_read",
            Self::Happened(_) => "inbox.happened",
            Self::Settled { .. } => "inbox.settled",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let (by, says) = match self {
            Self::Happened(_) | Self::Settled { .. } => (DataActor::App, "Only the app says what happened"),
            _ => (DataActor::Operator, "The inbox is the operator's"),
        };
        if *tx.actor() != by {
            return Err(Refused::NotAllowed(says.into()));
        }
        match self {
            Self::Read(subject) => change(tx, subject, |entry| entry.unread = false),
            Self::Unread(subject) => change(tx, subject, |entry| entry.unread = true),
            Self::Delete(subject) => change(tx, subject, |entry| entry.deleted = true),
            Self::Restore(subject) => change(tx, subject, |entry| entry.deleted = false),
            Self::ReadAll(subjects) => change_all(tx, subjects, |entry| entry.unread = false),
            Self::DeleteRead(subjects) => change_all(tx, subjects, |entry| entry.deleted |= !entry.unread),
            Self::Happened(news) => tell(tx, news.clone()),
            Self::Settled { subject, dealt_with } => settle(tx, subject, *dealt_with),
        }
    }
}

fn change(tx: &mut Tx<'_>, subject: &Subject, change: impl Fn(&mut InboxEntry)) -> Result<(), Refused> {
    let entry = tx.read().get::<InboxEntry>(&subject.to_string()).map_err(invalid)?;
    let entry = entry.ok_or_else(|| Refused::NotFound("This inbox entry is gone".into()))?;
    put_changed(tx, entry, change);
    Ok(())
}

/// Changes the entries of `subjects` that are still there.
fn change_all(tx: &mut Tx<'_>, subjects: &[Subject], change: impl Fn(&mut InboxEntry)) -> Result<(), Refused> {
    for subject in subjects {
        if let Some(entry) = tx.read().get::<InboxEntry>(&subject.to_string()).map_err(invalid)? {
            put_changed(tx, entry, &change);
        }
    }
    Ok(())
}

/// Writes `entry` as `change` leaves it, if that's another: what stays as it was wakes no view.
fn put_changed(tx: &mut Tx<'_>, mut entry: InboxEntry, change: impl Fn(&mut InboxEntry)) {
    let before = entry.clone();
    change(&mut entry);
    if entry != before {
        tx.put(&entry);
    }
}

/// Makes `news` its subject's entry. A chat's reply leaves what's there that the operator still has to see.
fn tell(tx: &mut Tx<'_>, news: News) -> Result<(), Refused> {
    let last = tx.read().get::<InboxEntry>(&news.subject.to_string()).map_err(invalid)?;
    let mut new = InboxEntry::of(news, last.as_ref());
    if let Subject::Post(id) = &new.subject
        && let Some(post) = bot_posts::get(&tx.read(), *id).map_err(invalid)?
    {
        new.title = post.title;
    }
    if !last.is_some_and(|last| last.says(&new) || new.is_chat_reply() && last.outlasts_reply()) {
        tx.put(&new);
    }
    Ok(())
}

fn settle(tx: &mut Tx<'_>, subject: &Subject, dealt_with: bool) -> Result<(), Refused> {
    if let Some(entry) = tx.read().get::<InboxEntry>(&subject.to_string()).map_err(invalid)? {
        put_changed(tx, entry, |entry| {
            entry.waits.clear();
            entry.unread &= !(dealt_with && entry.what.of_agent());
        });
    }
    Ok(())
}

/// Marks `subject`'s entry read, if it has one, for what the operator did with it at `at`: what happened after
/// that is still new to them.
fn seen(tx: &mut Tx<'_>, subject: &Subject, at: i64) -> Result<(), Refused> {
    if let Some(entry) = tx.read().get::<InboxEntry>(&subject.to_string()).map_err(invalid)?
        && entry.at <= at
    {
        put_changed(tx, entry, |entry| entry.unread = false);
    }
    Ok(())
}

/// Has every change to `hub`, whoever makes it, make its entries with it. Once, after what converts or imports
/// data from before: none of that is news.
pub fn observe(hub: &Hub) {
    hub.observe(OBSERVED, |tx, touched| {
        tickets::observe(tx, touched)?;
        pull_requests::observe(tx, touched)?;
        posts::observe(tx, touched)?;
        observe_threads(tx, touched)
    });
}

/// Takes out the entries of the chats among `touched` the operator doesn't come across any more: a chat that was
/// deleted or works for a bot now, or whose bot was deleted. What the chat's agent asked for in the inbox goes
/// with it, post and all.
fn observe_threads(tx: &mut Tx<'_>, touched: &[Touched]) -> Result<(), Refused> {
    for touched in touched {
        let thread = if touched.kind == StoredThread::KIND {
            if left(tx, touched)? {
                for post in bot_posts::of_thread(&tx.read(), &touched.id).map_err(invalid)? {
                    tx.delete::<InboxEntry>(&Subject::Post(post.id).to_string());
                    tx.delete::<BotPost>(&post.id.key());
                }
            }
            touched.id.clone()
        } else if touched.kind == Bot::KIND
            && let Some(bot) = touched.before::<Bot>().map_err(invalid)?
        {
            bot.thread
        } else {
            continue;
        };
        let subject = Subject::Thread(thread);
        let id = subject.to_string();
        if tx.read().get::<InboxEntry>(&id).map_err(invalid)?.is_some()
            && !is_there(&tx.read(), &subject).map_err(invalid)?
        {
            tx.delete::<InboxEntry>(&id);
        }
    }
    Ok(())
}

/// Whether the chat `touched` was the operator's until now: it was deleted, or came to work for a bot. A
/// thread is written often, and only this has its requests looked for.
fn left(tx: &Tx<'_>, touched: &Touched) -> Result<bool, Refused> {
    let theirs = |thread: &StoredThread| thread.meta.participants.works_for().is_none();
    let before = touched.before::<StoredThread>().map_err(invalid)?;
    if !before.as_ref().is_some_and(theirs) {
        return Ok(false);
    }
    let now = tx.read().get::<StoredThread>(&touched.id).map_err(invalid)?;
    Ok(!now.as_ref().is_some_and(theirs))
}

/// Whether there's still something to open for `subject`: it isn't deleted, nor is the ticket of a local
/// pull request, and a thread is the operator's.
fn is_there(read: &Reader<'_>, subject: &Subject) -> Result<bool, Error> {
    let ticket = |id: TaskId| Ok(read.get::<Task>(&id.key())?.is_some_and(|task| !task.deleted));
    match subject {
        Subject::Ticket(id) => ticket(*id),
        Subject::PullRequest(id) => match read.get::<PullRequest>(&id.key())? {
            None => Ok(false),
            Some(review) if review.host() == PullRequestHost::Github => Ok(true),
            Some(review) => review.ticket().map_or(Ok(true), ticket),
        },
        Subject::Post(id) => Ok(bot_posts::get(read, *id)?.is_some()),
        Subject::Thread(id) => {
            if let Some(bot) = ar_store::bots::all(read)?.iter().find(|bot| bot.thread == *id) {
                return Ok(bot.deleted.is_none());
            }
            Ok(read.get::<StoredThread>(id)?.is_some_and(|thread| thread.meta.participants.works_for().is_none()))
        }
    }
}

/// The entries whose subject is gone.
fn gone(read: &Reader<'_>) -> Result<BTreeSet<String>, Error> {
    let mut gone = BTreeSet::new();
    for entry in read.all::<InboxEntry>()? {
        if !is_there(read, &entry.subject)? {
            gone.insert(entry.id());
        }
    }
    Ok(gone)
}

/// The entries to forget at `now`: those read (or deleted) whose last news is older than [`KEEP_READ`], and
/// those whose subject is gone. What a bot wrote stays, read or not, until the operator deletes it, and so does
/// a request that's still open.
fn stale(read: &Reader<'_>, now: i64) -> Result<BTreeSet<String>, Error> {
    let old = read.filter::<InboxEntry>(
        "json_extract(body, '$.at') < ?2
         AND (json_extract(body, '$.unread') IS NOT 1 OR json_extract(body, '$.deleted') IS 1)",
        &[&(now - KEEP_READ)],
    )?;
    let mut stale = gone(read)?;
    for entry in old {
        let kept = match entry.subject {
            Subject::Post(id) if !entry.deleted => {
                bot_posts::get(read, id)?.is_some_and(|post| post.thread.is_none() || post.is_open())
            }
            _ => false,
        };
        if !kept {
            stale.insert(entry.id());
        }
    }
    Ok(stale)
}

/// Forgets the entries that are old and read, or about something that's gone: at start and once a day. How many.
pub fn prune(hub: &Hub) -> Result<usize, Error> {
    let count = hub.read(|read| stale(read, hub.now()))?.len();
    if count > 0 {
        hub.apply(&DataActor::App, &Prune)?;
    }
    Ok(count)
}

#[derive(Debug)]
struct Prune;

impl Action for Prune {
    fn name(&self) -> &'static str {
        "inbox.prune"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        for id in stale(&tx.read(), tx.now()).map_err(invalid)? {
            // What's only in the inbox goes with its entry.
            if let Ok(Subject::Post(post)) = id.parse() {
                tx.delete::<BotPost>(&post.key());
            }
            tx.delete::<InboxEntry>(&id);
        }
        Ok(())
    }
}
