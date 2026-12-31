//! Turns whose final words aren't for the chat ([`Addressee`]): the bot's answer to what the user wrote under
//! one of its posts in their inbox, and an automation's report, which becomes an update there. The chat shows
//! such a turn as one closed row.
//!
//! Whom a turn answers goes with it: what has a turn go on after a restart, a pause, a usage limit or a failure
//! is for the same ([`ThreadRunner::goes_on_as`]), and so is what comes of a command it left running. A message
//! of the user's own that joins the turn brings it back to the chat. Whether a reply still waits is kept with
//! its post (`ar_tasks::bot_posts`), so one that came to nothing, whatever happened to its turn, is found as
//! the bot's next turn ends, and the bot is asked for the answer once.
//!
//! The answer to the request of a chat's agent is none of this: it goes into the chat as the user's own message
//! ([`ThreadRunner::accept_answer`]), and what they write there first ends the request ([`request_over`]).

use gpui::Context;

use ar_agents::delivery::{Addressee, Origin, Queued};
use ar_agents::transcript::{cut_off_addressee, is_no_reply};
use ar_data::{Actor, Error};
use ar_store::processes;
use ar_store::thread_data::ThreadAction;
use ar_store::threads::Participant;
use ar_tasks::bot_posts::{self, BotPost, BotPostAction, BotPostId, Op, ReplyState, RequestOver, Settled};

use super::{ThreadRunner, message_id};
use crate::clock::now;

/// Goes after what starts a turn on a reply in the inbox.
const REPLY_NOTE: &str = "Your last words in this turn go under it in their inbox as your answer: they read those \
                          there, and nothing of this in your chat. If it needs no answer, as when they only thank \
                          you, end the turn with exactly NO_REPLY.";

/// Goes ahead of a reply the bot is asked to answer, its turn having come to nothing.
const UNANSWERED: &str = "This is still without your answer, so it's sent to you once more.";

/// Asks for the report of the automation named `name`, whose turn the user's message took to the chat.
fn unreported(name: &str) -> String {
    format!(
        "The user wrote in your chat while you worked on your automation \"{name}\", so what you said last went to \
         them there. If its report isn't in their inbox yet, write it now."
    )
}

/// Goes after what starts an automation's turn, for the update named `name`.
fn report_note(name: &str) -> String {
    format!(
        "Your last words in this turn go to the user's inbox as an update titled \"{name}\", which they read on its \
         own: write what's new since the last one, and nothing about sending it. If there's nothing for them, end \
         the turn with exactly NO_REPLY. If you send them something yourself with inbox_send, nothing else is sent."
    )
}

/// The number in an automation's id, `a3`.
pub fn automation_number(id: &str) -> Option<u64> {
    id.strip_prefix('a')?.parse().ok()
}

/// A message that starts a turn for `addressee`.
fn told(text: String, addressee: Addressee) -> Queued {
    Queued {
        id: message_id(),
        text,
        attachments: Vec::new(),
        images: Vec::new(),
        origin: addressee.into(),
        cards: Vec::new(),
        pauses: Vec::new(),
    }
}

/// Ends the open request of the agent of `thread` in the user's inbox, if it has one. Whether it had.
pub fn request_over(thread: &str, how: RequestOver) -> bool {
    let hub = crate::data::database();
    // Most have none, and nothing is written for them.
    let open = hub.read(|read| bot_posts::open_requests(read, thread)).unwrap_or_else(|err| {
        tracing::error!("Could not read the requests in the inbox: {err}");
        Vec::new()
    });
    if open.is_empty() {
        return false;
    }
    let over = BotPostAction::new(Op::Over { thread: thread.to_owned(), how });
    match hub.apply(&Actor::App, &over) {
        Ok(_) => over.take().is_some(),
        Err(err) => {
            tracing::error!(thread, "Could not end a request in the inbox: {err}");
            false
        }
    }
}

impl ThreadRunner {
    /// Puts the user's reply `n` under `post` in the queue of the bot's thread, once, and has it go as soon as it
    /// can: a turn that was stopped or failed doesn't hold it back, a pause does.
    pub fn accept_inbox_reply(&mut self, post: &BotPost, n: u32, cx: &mut Context<Self>) -> Result<(), Error> {
        let message = told(post.told(n), Addressee::Inbox { post: post.id.0, reply: n });
        let queue = ThreadAction::Enqueue { repo: self.cwd.clone(), thread: self.id.clone(), message: message.clone() };
        let take = BotPostAction::new(Op::Take { post: post.id, reply: n, queue });
        crate::data::database().apply(&Actor::App, &take)?;
        self.saved_queue.0.push(message.clone());
        // The user asked for it, as with a message in the chat.
        self.as_asked(cx, |this, cx| {
            let steps = this.delivery.deliver(message);
            this.run(steps, cx);
            this.release_stopped(cx);
            this.release_failed(cx);
            this.check_pause(cx);
        });
        Ok(())
    }

    /// Puts the user's answer `n` to the chat's request `post` in the queue as their message, once. It goes as one
    /// typed in the chat does, and also has a chat go on whose turn was stopped or failed; a pause holds it.
    pub fn accept_answer(&mut self, post: &BotPost, n: u32, cx: &mut Context<Self>) -> Result<(), Error> {
        let message = Queued {
            id: message_id(),
            text: post.answer(n),
            attachments: Vec::new(),
            images: Vec::new(),
            origin: Origin::User,
            cards: Vec::new(),
            pauses: Vec::new(),
        };
        let queue = ThreadAction::Enqueue { repo: self.cwd.clone(), thread: self.id.clone(), message: message.clone() };
        let take = BotPostAction::new(Op::Take { post: post.id, reply: n, queue });
        crate::data::database().apply(&Actor::App, &take)?;
        self.saved_queue.0.push(message.clone());
        self.moved = now();
        self.begin(Participant::Operator, cx);
        self.finished_at = None;
        self.as_asked(cx, |this, cx| {
            this.retry_sdk(cx);
            let steps = this.delivery.deliver(message);
            this.run(steps, cx);
            this.release_stopped(cx);
            this.release_failed(cx);
            this.check_pause(cx);
        });
        self.user_went_on(cx);
        Ok(())
    }

    /// The user wrote in the chat, or is done with it: what its agent asked them, here or in their inbox, is over.
    pub(super) fn user_went_on(&mut self, cx: &mut Context<Self>) {
        self.close_questions(cx);
        request_over(&self.id, RequestOver::InChat);
    }

    /// What a message that has the turn cut short go on is: for whom the turn was, else the app's.
    pub(super) fn goes_on_as(&self) -> Origin {
        cut_off_addressee(&self.transcript.items).map_or(Origin::App, Origin::from)
    }

    /// Whom the running turn answers, when that isn't the chat.
    pub fn answering(&self) -> Option<Addressee> {
        self.answering
    }

    /// Whether the turn cut short was the answer to a reply in the inbox.
    pub(super) fn cut_off_reply(&self) -> bool {
        matches!(cut_off_addressee(&self.transcript.items), Some(Addressee::Inbox { .. }))
    }

    /// Notes whom the turn `origin` starts answers. Returns `origin` as the conversation keeps it, and what the
    /// bot is told of where its words go.
    pub(super) fn begin_addressed(&mut self, origin: Origin) -> (Origin, Option<String>) {
        let (addressee, note) = match origin.addressee() {
            None => {
                self.answering = None;
                return (origin, None);
            }
            Some(addressee @ Addressee::Inbox { .. }) => (addressee, REPLY_NOTE.to_owned()),
            Some(Addressee::Automation { automation, after }) => {
                // A turn that goes on with another keeps what counts as sent in it.
                let after = after.or_else(|| {
                    let last = crate::data::database().read(bot_posts::last);
                    last.inspect_err(|err| tracing::error!("Could not read the bots' posts: {err}")).ok()
                });
                (Addressee::Automation { automation, after }, report_note(&self.automation_name(automation)))
            }
        };
        self.answering = Some(addressee);
        (addressee.into(), Some(note))
    }

    /// The bot goes on by itself with what it left running in a turn that answered elsewhere: this turn is for
    /// the same. Returns the place of what marks it so in the conversation.
    pub(super) fn go_on_addressed(&mut self) -> Option<usize> {
        let addressee = self.background_for.take()?;
        let (origin, _) = self.begin_addressed(addressee.into());
        self.transcript.push_user(String::new(), Vec::new(), Vec::new(), origin, Vec::new());
        Some(self.transcript.items.len() - 1)
    }

    /// What automation number `number` is called.
    fn automation_name(&self, number: u64) -> String {
        let bot = self.bot.as_ref();
        let found = bot.and_then(|bot| bot.store.automations(&bot.id).get(&format!("a{number}")));
        found.map_or_else(|| "Report".to_owned(), |automation| automation.name)
    }

    /// The user's own message joins the turn: from here on it's for the chat. What the bot had just said is its
    /// answer elsewhere; without it, the bot is asked for that once the turn is over.
    pub(super) fn back_to_chat(&mut self) {
        let Some(addressee) = self.answering.take() else { return };
        let Some(said) = self.transcript.said_just_now() else {
            self.unreported = Some(addressee).filter(|to| matches!(to, Addressee::Automation { .. }));
            return;
        };
        match addressee {
            Addressee::Inbox { post, reply } => {
                let with = if is_no_reply(&said) { Settled::NotNeeded } else { Settled::Answered(said) };
                // The turn goes on, so its thread stays as it is.
                self.settle_reply(post, reply, with, None);
            }
            Addressee::Automation { automation, after } if !is_no_reply(&said) => {
                if self.report(automation, after, said, None).is_err() {
                    self.unreported = Some(addressee);
                }
            }
            Addressee::Automation { .. } => {}
        }
    }

    /// Someone stopped the turn that runs, or one about to go on: a reply it was to answer isn't any more.
    pub(super) fn stop_answering(&mut self) {
        self.unreported = None;
        let waits_to_go_on = self.retry.is_some() || self.restart_message.is_some();
        let addressee =
            self.answering.take().or_else(|| cut_off_addressee(&self.transcript.items).filter(|_| waits_to_go_on));
        if let Some(Addressee::Inbox { post, reply }) = addressee {
            self.settle_reply(post, reply, Settled::Stopped, None);
        }
    }

    /// Notes what came of a reply, and, with it, that the turn of the thread `ended`. Whether it was stored.
    fn settle_reply(&self, post: u64, reply: u32, with: Settled, ended: Option<String>) -> bool {
        let settle = BotPostAction::new(Op::Settle { post: BotPostId(post), reply, with, ended });
        crate::data::database()
            .apply(&Actor::App, &settle)
            .inspect_err(|err| tracing::warn!(thread = %self.id, "Could not answer in the inbox: {err}"))
            .is_ok()
    }

    /// Sends `text` as what the automation came to; the post it is, unless the bot sent one itself.
    fn report(
        &self,
        automation: u64,
        after: Option<u64>,
        text: String,
        ended: Option<String>,
    ) -> Result<Option<BotPostId>, Error> {
        let Some(bot) = self.bot.as_ref().map(|bot| bot.id.clone()) else { return Ok(None) };
        let title = self.automation_name(automation);
        let report = BotPostAction::new(Op::Report { bot, title, text, after, ended });
        crate::data::database().apply(&Actor::App, &report).inspect_err(|err| {
            tracing::error!(thread = %self.id, "Could not send an automation's report to the inbox: {err}");
        })?;
        Ok(report.take())
    }

    /// Whether the bot sent something to the inbox itself past its post number `after`.
    fn sent_since(&self, after: Option<u64>) -> bool {
        let Some(bot) = &self.bot else { return false };
        crate::data::database()
            .read(|read| bot_posts::sent_since(read, &bot.id, after.unwrap_or(u64::MAX)))
            .unwrap_or_default()
    }

    /// Whom the commands the thread waits on are for.
    fn commands_for(&self) -> Vec<Addressee> {
        crate::data::database().read(|read| processes::awaited_for(read, &self.id)).unwrap_or_else(|err| {
            tracing::error!("Could not read the thread's commands: {err}");
            Vec::new()
        })
    }

    /// Whom the open questions no call waits on were asked for.
    fn asked_for(&self) -> Vec<Addressee> {
        let items = &self.transcript.items;
        self.transcript.posted().filter_map(|(at, _)| cut_off_addressee(&items[..at])).collect()
    }

    /// Takes the final words of the turn that just went through to whom it answered. Returns the first item that
    /// shows otherwise for it, or `None` when the turn was the chat's.
    pub(super) fn end_addressed(&mut self) -> Option<usize> {
        let addressee = self.answering.take()?;
        let start = self.transcript.turn_start()?;
        if self.background_work > 0 {
            self.background_for = Some(addressee);
        }
        let more_comes =
            self.background_work > 0 || self.transcript.ended_asking() || self.commands_for().contains(&addressee);
        let said = self.transcript.final_words();
        // Nobody reads it in the chat, so it's no news there.
        (self.quiet_end, self.wordless_end) = (true, true);
        match (addressee, said) {
            (Addressee::Inbox { post, reply }, said) => {
                let stored = match said {
                    Some(said) if !is_no_reply(&said) => {
                        self.settle_reply(post, reply, Settled::Answered(said), Some(self.id.clone()))
                    }
                    // What the command comes to, or being asked for it, settles it.
                    None => true,
                    Some(_) if more_comes => true,
                    Some(_) => self.settle_reply(post, reply, Settled::NotNeeded, Some(self.id.clone())),
                };
                // What couldn't be stored shows in the chat, rather than nowhere.
                (self.quiet_end, self.wordless_end) = (stored, stored);
                self.transcript.settle_review_turn(stored, true);
            }
            // The report is what the command comes to.
            (Addressee::Automation { .. }, Some(said)) if more_comes || is_no_reply(&said) => {}
            (Addressee::Automation { automation, after }, Some(said)) => {
                match self.report(automation, after, said, Some(self.id.clone())) {
                    Ok(Some(post)) => drop(self.transcript.settle_report(post.0)),
                    // The bot sent something itself.
                    Ok(None) => {}
                    // What couldn't be sent shows in the chat, rather than nowhere.
                    Err(_) => {
                        self.transcript.settle_unsent();
                        (self.quiet_end, self.wordless_end) = (false, false);
                    }
                }
            }
            (Addressee::Automation { .. }, None) if more_comes => {}
            // It went on working after its last words: unless it sent something itself, the chat has those.
            (Addressee::Automation { after, .. }, None) => {
                if !self.sent_since(after) && self.transcript.settle_unsent().is_some() {
                    self.quiet_end = false;
                }
            }
        }
        Some(start)
    }

    /// Asks the bot, as a turn of its went through, for the answers to replies in the inbox that came to nothing:
    /// each once, in a turn of its own.
    pub(super) fn ask_for_inbox_answers(&mut self) {
        let Some(bot) = self.bot.as_ref().map(|bot| bot.id.clone()) else { return };
        if let Some(addressee @ Addressee::Automation { automation, after }) = self.unreported.take()
            && !self.sent_since(after)
        {
            let text = unreported(&self.automation_name(automation));
            self.delivery.wait_first(told(text, addressee));
        }
        let waiting = crate::data::database().read(bot_posts::waiting).unwrap_or_else(|err| {
            tracing::error!("Could not read which replies wait: {err}");
            Vec::new()
        });
        let commands = if waiting.is_empty() { Vec::new() } else { self.commands_for() };
        for post in waiting.iter().filter(|post| post.bot == bot).rev() {
            for reply in post.replies.iter().rev() {
                let addressee = Addressee::Inbox { post: post.id.0, reply: reply.n };
                let to_come = self.background_for == Some(addressee)
                    || self.asked_for().contains(&addressee)
                    || commands.contains(&addressee)
                    || self.delivery.pending().any(|message| message.origin.addressee() == Some(addressee));
                match reply.state {
                    Some(ReplyState::Taken) if !to_come => self.ask_for_answer(post, reply.n, addressee),
                    Some(ReplyState::Asked) if !to_come => {
                        self.settle_reply(post.id.0, reply.n, Settled::Unanswered, None);
                    }
                    _ => {}
                }
            }
        }
    }

    fn ask_for_answer(&mut self, post: &BotPost, n: u32, addressee: Addressee) {
        let message = told(format!("{UNANSWERED}\n\n{}", post.told(n)), addressee);
        let queue = ThreadAction::Enqueue { repo: self.cwd.clone(), thread: self.id.clone(), message: message.clone() };
        let ask = BotPostAction::new(Op::Ask { post: post.id, reply: n, queue });
        if let Err(err) = crate::data::database().apply(&Actor::App, &ask) {
            tracing::error!("Could not ask the bot for its answer: {err}");
            return;
        }
        self.saved_queue.0.push(message.clone());
        self.delivery.wait_first(message);
    }
}

#[cfg(all(test, unix))]
#[path = "elsewhere_tests.rs"]
mod tests;
