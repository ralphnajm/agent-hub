//! What a bot writes to the operator's inbox that belongs to no ticket or pull request ([`BotPost`]): an
//! update, or a message that can't wait. Each is an entry of its own ([`crate::inbox`]) and never takes the
//! place of another; the conversation under it is the operator's replies and what the bot answers.
//!
//! A reply is stored with its post, and goes to the bot's one thread from there: [`Op::Take`] puts it in the
//! thread's queue in the transaction that notes it did, so it arrives once, also over a restart. The final
//! words of the turn it starts are the answer (`ar_agents::delivery::Addressee`), which [`Op::Settle`] writes
//! with the thread no longer running, so a turn isn't answered for twice. A reply waits
//! ([`PostReply::waits`]) until something came of it.
//!
//! The agent of a chat of the operator's writes here too, when it can't go on without them: a request, a post
//! with that chat ([`BotPost::thread`]) in place of a bot. A chat has one open at a time, and it's over once
//! the operator answers under it or writes in the chat, or the agent asks there ([`RequestOver`]). The
//! answer isn't a turn for the inbox: it goes into the chat as the operator's own message, so nothing waits
//! once it's there.

use std::fmt;
use std::fmt::Write as _;
use std::str::FromStr;
use std::sync::Mutex;

use ar_agents::AgentKind;
use ar_data::{Action, Actor as DataActor, Entity, Error, Reader, Refused, Tx};
use ar_store::automation_events::one_line;
use ar_store::bots::Bot;
use ar_store::thread_data::{StoredThread, ThreadAction};
use ar_store::threads::ThreadState;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::data::invalid;
use crate::inbox::{InboxEntry, Subject};
use crate::{Actor, ThreadRef};

/// The longest a post's title gets, in characters.
const TITLE: usize = 120;

/// A post's number, stored as [`Self::key`]: `bp3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BotPostId(pub u64);

impl BotPostId {
    pub fn key(self) -> String {
        format!("bp{}", self.0)
    }
}

impl fmt::Display for BotPostId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bp{}", self.0)
    }
}

impl FromStr for BotPostId {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let number = text.strip_prefix("bp").and_then(|digits| digits.parse().ok()).filter(|number| *number > 0);
        number.map(Self).ok_or_else(|| format!("{text} isn't a bot's post, such as bp3"))
    }
}

impl Serialize for BotPostId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for BotPostId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostKind {
    /// Unread in the inbox, and no more: such as a report on a schedule.
    Update,
    /// What can't wait for the next update: it also makes a desktop notification.
    Message,
}

impl PostKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Update => "Update",
            Self::Message => "Message",
        }
    }
}

/// Where a reply of the operator's is on its way, and what came of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyState {
    /// Written, and not with the bot's thread yet.
    Sent,
    /// The bot's thread has it, waiting or at work on it.
    Taken,
    /// The bot's turn ended without an answer, and it was asked for one.
    Asked,
    /// The bot answered.
    Answered,
    /// The bot said it needs no answer.
    NotNeeded,
    /// The bot was asked for one, and still gave none.
    Unanswered,
    /// The bot was stopped before it answered.
    Stopped,
}

/// Something written under a post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostReply {
    /// Its place in the conversation, from 1.
    pub n: u32,
    /// The operator, or the bot.
    pub by: Actor,
    /// Markdown.
    pub text: String,
    /// Unix seconds.
    pub at: i64,
    /// For the operator's: what came of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ReplyState>,
}

impl PostReply {
    /// Whether the operator waits for what comes of it.
    pub fn waits(&self) -> bool {
        matches!(self.state, Some(ReplyState::Sent | ReplyState::Taken | ReplyState::Asked))
    }
}

/// What ended an agent's request before it was answered under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestOver {
    /// The operator went on in the chat.
    InChat,
    /// The agent asked them there.
    Asked,
}

/// What a bot, or the agent of a chat, wrote to the operator's inbox, with the conversation under it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPost {
    pub id: BotPostId,
    /// Whose it is, by id; empty for a request of a chat's agent, which has `thread`.
    pub bot: String,
    /// What the bot, or the agent, was called, for when it's gone.
    pub bot_name: String,
    pub kind: PostKind,
    pub title: String,
    /// Markdown.
    pub text: String,
    /// Unix seconds.
    pub at: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<PostReply>,
    /// Whether any of them waits ([`PostReply::waits`]), to find those that do.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    /// The operator's chat whose agent wrote it: it's a request then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadRef>,
    /// What ended the request, unless it was the answer under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<RequestOver>,
}

impl Entity for BotPost {
    const KIND: &'static str = "bot_post";

    fn id(&self) -> String {
        self.id.key()
    }
}

impl BotPost {
    /// The bot, or the agent of the chat, that wrote it.
    pub fn author(&self) -> Actor {
        match &self.thread {
            Some(thread) => Actor::Agent { thread: thread.clone() },
            None => Actor::Bot { id: self.bot.clone() },
        }
    }

    /// What it's called: a request has a kind of its own only here, as an older version reads the stored one.
    pub fn label(&self) -> &'static str {
        if self.thread.is_some() { "Request" } else { self.kind.label() }
    }

    /// Whether it's a request the operator can still answer.
    pub fn is_open(&self) -> bool {
        self.thread.is_some() && self.over.is_none() && self.replies.is_empty()
    }

    /// The operator's reply `n` to a request, as their message in its chat.
    pub fn answer(&self, n: u32) -> String {
        let said = self.replies.iter().find(|reply| reply.n == n).map_or("", |reply| &reply.text);
        format!("Answer to your request \"{}\":\n\n{said}", self.title)
    }

    fn reply_mut(&mut self, n: u32) -> Result<&mut PostReply, Refused> {
        let id = self.id;
        self.replies
            .iter_mut()
            .find(|reply| reply.n == n && reply.state.is_some())
            .ok_or_else(|| Refused::NotFound(format!("{id} has no reply {n} of the user's")))
    }

    fn add(&mut self, by: Actor, text: String, at: i64, state: Option<ReplyState>) {
        let n = self.replies.last().map_or(0, |last| last.n) + 1;
        self.replies.push(PostReply { n, by, text, at, state });
    }

    fn put(mut self, tx: &mut Tx<'_>) {
        self.waiting = self.replies.iter().any(PostReply::waits);
        tx.put(&self);
    }

    /// What the bot is told of the operator's reply `n`: the post it's under and what was said there
    /// before, as it may have written it many sessions ago.
    pub fn told(&self, n: u32) -> String {
        let kind = self.kind.label().to_lowercase();
        let mut text = format!(
            "The user replied in their inbox to your {kind} \"{}\".\n\nYour {kind}:\n\n{}",
            self.title, self.text
        );
        let mut said = "";
        for reply in &self.replies {
            if reply.n == n {
                said = &reply.text;
                break;
            }
            let who = if reply.by == Actor::Operator { "The user" } else { "You" };
            let _ = write!(text, "\n\n{who}, before:\n\n{}", reply.text);
        }
        let _ = write!(text, "\n\nThe user's reply now:\n\n{said}");
        text
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Counter {
    next: u64,
}

impl Entity for Counter {
    const KIND: &'static str = "bot_post_counter";

    fn id(&self) -> String {
        "next".into()
    }
}

/// The kinds a view of the posts follows.
pub const KINDS: &[&str] = &[BotPost::KIND];

pub fn get(read: &Reader<'_>, id: BotPostId) -> Result<Option<BotPost>, Error> {
    read.get::<BotPost>(&id.key())
}

/// The number of the last post there is, 0 before the first.
pub fn last(read: &Reader<'_>) -> Result<u64, Error> {
    Ok(read.get::<Counter>("next")?.map_or(0, |counter| counter.next - 1))
}

/// Whether `bot` sent something past post number `after`.
pub fn sent_since(read: &Reader<'_>, bot: &str, after: u64) -> Result<bool, Error> {
    let sent = read.filter::<BotPost>("json_extract(body, '$.bot') = ?2", &[&bot])?;
    Ok(sent.iter().any(|post| post.id.0 > after))
}

/// The posts with a reply that waits, oldest first.
pub fn waiting(read: &Reader<'_>) -> Result<Vec<BotPost>, Error> {
    let mut posts = read.filter::<BotPost>("json_extract(body, '$.waiting')", &[])?;
    posts.sort_by_key(|post| post.id);
    Ok(posts)
}

/// The requests of the agent of `thread` that are still open: one, but for any the operator deleted from the
/// inbox before.
pub fn open_requests(read: &Reader<'_>, thread: &str) -> Result<Vec<BotPost>, Error> {
    let mut posts = of_thread(read, thread)?;
    posts.retain(BotPost::is_open);
    Ok(posts)
}

/// Every request of the agent of `thread`.
pub(crate) fn of_thread(read: &Reader<'_>, thread: &str) -> Result<Vec<BotPost>, Error> {
    read.filter::<BotPost>("json_extract(body, '$.thread.id') = ?2", &[&thread])
}

/// What came of a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// The bot answered this.
    Answered(String),
    NotNeeded,
    Unanswered,
    Stopped,
}

#[derive(Debug, Clone)]
pub enum Op {
    /// Writes to the operator's inbox: a bot's, as itself.
    Send { kind: PostKind, title: String, text: String },
    /// The agent of `thread`, a chat of the operator's, can't go on without them.
    Request { thread: ThreadRef, title: String, text: String },
    /// The open request of the agent of `thread` is over, if it has one: the app's to say.
    Over { thread: String, how: RequestOver },
    /// What an automation of `bot`'s came to, as an update: the app's to send, for a turn that ended with
    /// words. Nothing, if the bot sent something itself past its post number `after`. `ended`
    /// is the thread whose turn is over with it.
    Report { bot: String, title: String, text: String, after: Option<u64>, ended: Option<String> },
    /// The operator replies under a post.
    Reply { post: BotPostId, text: String },
    /// A reply goes to the bot's thread, with the action that queues it there.
    Take { post: BotPostId, reply: u32, queue: ThreadAction },
    /// The bot is asked once for the answer it didn't give, with the action that queues that.
    Ask { post: BotPostId, reply: u32, queue: ThreadAction },
    /// Something came of a reply, or of what the bot did for it since. `ended` is the thread whose turn is
    /// over with it.
    Settle { post: BotPostId, reply: u32, with: Settled, ended: Option<String> },
}

/// A change to the bots' posts.
#[derive(Debug)]
pub struct BotPostAction {
    op: Op,
    done: Mutex<Option<BotPostId>>,
}

impl BotPostAction {
    pub fn new(op: Op) -> Self {
        Self { op, done: Mutex::new(None) }
    }

    /// The post it made or changed, once committed; none when there was nothing to do.
    pub fn take(&self) -> Option<BotPostId> {
        self.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }
}

impl Action for BotPostAction {
    fn name(&self) -> &'static str {
        match self.op {
            Op::Send { .. } => "bot_post.send",
            Op::Request { .. } => "bot_post.request",
            Op::Over { .. } => "bot_post.over",
            Op::Report { .. } => "bot_post.report",
            Op::Reply { .. } => "bot_post.reply",
            Op::Take { .. } => "bot_post.take",
            Op::Ask { .. } => "bot_post.ask",
            Op::Settle { .. } => "bot_post.settle",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let actor = tx.actor().clone();
        let done = match &self.op {
            Op::Send { kind, title, text } => {
                let DataActor::Bot { id } = &actor else {
                    return Err(Refused::NotAllowed("Only bots write to the user's inbox".into()));
                };
                Some(send(tx, id, *kind, title, text)?)
            }
            Op::Request { thread, title, text } => {
                if !matches!(&actor, DataActor::Agent { thread: caller } if *caller == thread.id) {
                    return Err(Refused::NotAllowed("Only the agent of a chat sends its request".into()));
                }
                Some(request(tx, thread, title, text)?)
            }
            Op::Reply { post, text } => {
                if actor != DataActor::Operator {
                    return Err(Refused::NotAllowed("Only the user replies in their inbox".into()));
                }
                Some(reply(tx, *post, text)?)
            }
            _ if actor != DataActor::App => {
                return Err(Refused::NotAllowed("Only the app says what came of a post".into()));
            }
            Op::Over { thread, how } => {
                let open = open_requests(&tx.read(), thread).map_err(invalid)?;
                let last = open.last().map(|post| post.id);
                for mut post in open {
                    post.over = Some(*how);
                    post.put(tx);
                }
                last
            }
            Op::Report { bot, title, text, after, ended } => report(tx, bot, title, text, *after, ended.as_deref())?,
            Op::Take { post, reply, queue } => {
                let mut found = require(&tx.read(), *post)?;
                // In the chat, the answer is the operator's message as any other: nothing more comes back here.
                let taken = if found.thread.is_some() { ReplyState::Answered } else { ReplyState::Taken };
                let waiting = found.reply_mut(*reply)?;
                if waiting.state != Some(ReplyState::Sent) {
                    return Err(Refused::NotFound(format!("Reply {reply} to {post} was already taken")));
                }
                waiting.state = Some(taken);
                queue.apply(tx)?;
                found.put(tx);
                Some(*post)
            }
            Op::Ask { post, reply, queue } => {
                let mut found = require(&tx.read(), *post)?;
                found.reply_mut(*reply)?.state = Some(ReplyState::Asked);
                queue.apply(tx)?;
                found.put(tx);
                Some(*post)
            }
            Op::Settle { post, reply, with, ended } => {
                settle(tx, *post, *reply, with)?;
                turn_ended(tx, ended.as_deref())?;
                Some(*post)
            }
        };
        *self.done.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = done;
        Ok(())
    }
}

fn require(read: &Reader<'_>, id: BotPostId) -> Result<BotPost, Refused> {
    get(read, id).map_err(invalid)?.ok_or_else(|| Refused::NotFound("This is gone from the inbox".into()))
}

fn send(tx: &mut Tx<'_>, bot: &str, kind: PostKind, title: &str, text: &str) -> Result<BotPostId, Refused> {
    let found = tx.read().get::<Bot>(bot).map_err(invalid)?.filter(|bot| bot.deleted.is_none());
    let bot = found.ok_or_else(|| Refused::NotFound(format!("There's no bot {bot}")))?;
    post(tx, Author::Bot(bot), kind, title, text)
}

/// Whose a new post is.
enum Author {
    Bot(Bot),
    Chat(ThreadRef, AgentKind),
}

fn post(tx: &mut Tx<'_>, author: Author, kind: PostKind, title: &str, text: &str) -> Result<BotPostId, Refused> {
    let title = one_line(title, TITLE);
    if title.is_empty() {
        return Err(Refused::Invalid("Give it a title".into()));
    }
    let text = written(text)?;
    let (bot, bot_name, thread) = match author {
        Author::Bot(bot) => (bot.id, bot.name, None),
        Author::Chat(thread, agent) => (String::new(), agent.name().to_owned(), Some(thread)),
    };
    let id = BotPostId(tx.read().get::<Counter>("next").map_err(invalid)?.map_or(1, |counter| counter.next));
    tx.put(&Counter { next: id.0 + 1 });
    tx.put(&BotPost {
        id,
        bot,
        bot_name,
        kind,
        title,
        text,
        at: tx.now(),
        replies: Vec::new(),
        waiting: false,
        thread,
        over: None,
    });
    Ok(id)
}

fn request(tx: &mut Tx<'_>, thread: &ThreadRef, title: &str, text: &str) -> Result<BotPostId, Refused> {
    let read = tx.read();
    let chat = read.get::<StoredThread>(&thread.id).map_err(invalid)?;
    let chat = chat.ok_or_else(|| Refused::NotFound("This chat is gone".into()))?;
    if chat.meta.participants.works_for().is_some() {
        return Err(Refused::NotAllowed("You work for a bot: ask it, not the user".into()));
    }
    for open in open_requests(&read, &thread.id).map_err(invalid)? {
        let entry = read.get::<InboxEntry>(&Subject::Post(open.id).to_string()).map_err(invalid)?;
        if entry.is_some_and(|entry| !entry.deleted) {
            return Err(Refused::Invalid(format!(
                "Your request \"{}\" ({}) is still in their inbox: it waits for their answer, which comes as a \
                 message in this chat. End your turn",
                open.title, open.id
            )));
        }
    }
    post(tx, Author::Chat(thread.clone(), chat.meta.agent), PostKind::Message, title, text)
}

fn written(text: &str) -> Result<String, Refused> {
    let text = text.trim();
    if text.is_empty() {
        return Err(Refused::Invalid("There's nothing written in it".into()));
    }
    Ok(text.to_owned())
}

fn report(
    tx: &mut Tx<'_>,
    bot: &str,
    title: &str,
    text: &str,
    after: Option<u64>,
    ended: Option<&str>,
) -> Result<Option<BotPostId>, Refused> {
    if let Some(after) = after
        && sent_since(&tx.read(), bot, after).map_err(invalid)?
    {
        return Ok(None);
    }
    let id = send(tx, bot, PostKind::Update, title, text)?;
    turn_ended(tx, ended)?;
    Ok(Some(id))
}

fn reply(tx: &mut Tx<'_>, id: BotPostId, text: &str) -> Result<BotPostId, Refused> {
    let mut post = require(&tx.read(), id)?;
    let text = written(text)?;
    if let Some(thread) = &post.thread {
        if !post.is_open() {
            return Err(Refused::Invalid("This request is over".into()));
        }
        if tx.read().get::<StoredThread>(&thread.id).map_err(invalid)?.is_none() {
            return Err(Refused::Invalid("The chat was deleted".into()));
        }
    } else if tx.read().get::<Bot>(&post.bot).map_err(invalid)?.is_none_or(|bot| bot.deleted.is_some()) {
        return Err(Refused::Invalid(format!("{} was deleted", post.bot_name)));
    }
    post.add(Actor::Operator, text, tx.now(), Some(ReplyState::Sent));
    post.put(tx);
    Ok(id)
}

fn settle(tx: &mut Tx<'_>, id: BotPostId, reply: u32, with: &Settled) -> Result<(), Refused> {
    let mut post = require(&tx.read(), id)?;
    let waiting = post.reply_mut(reply)?;
    let state = match with {
        Settled::Answered(_) => ReplyState::Answered,
        // It was answered before, and this is what a command it left running came to.
        _ if !waiting.waits() => return Ok(()),
        Settled::NotNeeded => ReplyState::NotNeeded,
        Settled::Unanswered => ReplyState::Unanswered,
        Settled::Stopped => ReplyState::Stopped,
    };
    waiting.state = Some(state);
    if let Settled::Answered(text) = with {
        let by = Actor::Bot { id: post.bot.clone() };
        post.add(by, written(text)?, tx.now(), None);
    }
    post.put(tx);
    Ok(())
}

/// The turn of `thread` is over, noted with where its words went: after a crash it isn't gone on with.
fn turn_ended(tx: &mut Tx<'_>, thread: Option<&str>) -> Result<(), Refused> {
    let Some(thread) = thread else { return Ok(()) };
    if tx.read().get::<StoredThread>(thread).map_err(invalid)?.is_none() {
        return Ok(());
    }
    ThreadAction::SetState { id: thread.to_owned(), state: ThreadState::Idle, at: tx.now() }.apply(tx)
}

#[cfg(test)]
mod tests;
