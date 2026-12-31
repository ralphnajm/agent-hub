//! Whom each turn of a bot's conversation answers: whoever reads the chat, a
//! place elsewhere, or nobody. [`Turns`] is the one rule of it, which the
//! runner and the chat both go by, read off the items alone.
//!
//! The user's message is answered in the chat, and so is what goes on with it:
//! the turn after a restart, a pause, a usage limit or a failure, what a
//! command it left running comes to, and any turn while the user still waits
//! for an answer. A message of the user's that joins a turn has it answer them
//! from there on. A turn a notice, a worker, another thread, a script or an
//! automation started answers nobody in the chat.
//!
//! Where the items don't say, a turn answers the chat: its words then show,
//! rather than fold where the user may miss them.

use std::collections::HashMap;

use super::{Item, Rewind, Tool, finishes_turn, from_operator, is_no_reply, words};
use crate::ToolKind;
use crate::delivery::{Addressee, Origin};
use crate::prompts::{AppPrompt, is_answer};

/// Whom a turn answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answers {
    /// Whoever reads the chat.
    Chat,
    /// The user in their inbox: under a bot's post, or with an automation's report.
    Inbox(Addressee),
    /// The user's comment on the pull request with this id.
    PullRequest(u64),
    /// Nobody: what the bot does and says is its work.
    Nobody,
}

impl Answers {
    /// Whom what goes on with a turn that answers `self` is for, when it isn't marked as for a place elsewhere.
    fn passed_on(self) -> Self {
        if self == Self::Nobody { Self::Nobody } else { Self::Chat }
    }
}

/// Whom the turns of a conversation answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turns {
    /// The first item of each stretch with the same answer, in order.
    from: Vec<(usize, Answers)>,
    /// The first item of each turn, in order.
    starts: Vec<usize>,
    owes: bool,
    said: bool,
    ended: bool,
}

impl Turns {
    /// Reads the turns off `items`, where the one that begins at `running` still runs.
    pub fn of(items: &[Item], running: Option<usize>) -> Self {
        let mut pass = Pass::default();
        for (at, item) in items.iter().enumerate() {
            if at == 0 || starts_turn(items, at, running, &pass) {
                pass.start(at, item);
            } else if matches!(item, Item::User { .. }) {
                pass.join(at, item);
            } else if pass.fold == Some(at) {
                // What it said last isn't where it was to go: the chat has it.
                pass.set(at, Answers::Chat);
            }
            pass.take(items, at);
        }
        let ended = pass.ended;
        Self { from: pass.from, starts: pass.starts, owes: pass.owes, said: pass.said, ended }
    }

    /// Whom the item at `index` answers.
    pub fn at(&self, index: usize) -> Answers {
        let after = self.from.partition_point(|(from, _)| *from <= index);
        after.checked_sub(1).map_or(Answers::Chat, |at| self.from[at].1)
    }

    /// Whether a turn starts with the item at `index`.
    pub fn starts_at(&self, index: usize) -> bool {
        self.starts.binary_search(&index).is_ok()
    }

    /// The first of the items up to `count` that `earlier`, which began `before` items later, had answer someone
    /// else, or in another turn.
    pub fn changed_since(&self, earlier: &Self, before: usize, count: usize) -> Option<usize> {
        let of = |turns: &Self| turns.from.iter().map(|(at, _)| *at).chain(turns.starts.iter().copied()).collect();
        let (new, old): (Vec<usize>, Vec<usize>) = (of(self), of(earlier));
        let differs = |&at: &usize| {
            let was = at - before;
            self.at(at) != earlier.at(was) || self.starts_at(at) != earlier.starts_at(was)
        };
        let places = new.into_iter().chain(old.into_iter().map(|at| at + before)).chain([before]);
        places.filter(|at| (before..count).contains(at)).filter(differs).min()
    }

    /// Whom the last turn answers, at its end.
    pub fn last(&self) -> Answers {
        self.from.last().map_or(Answers::Chat, |(_, answers)| *answers)
    }

    /// Whether the last turn went through, rather than being cut short.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Whether the user's last message still waits for an answer: no turn has
    /// gone through since that said anything to them. One they stopped owes none.
    pub fn owes_answer(&self) -> bool {
        self.owes
    }

    /// Whether the agent has said anything to the user since their last message:
    /// any words but [`super::NO_REPLY`], on the way or at the end of a turn.
    pub fn answered_operator(&self) -> bool {
        self.said
    }
}

/// Whether a turn starts at `at`, past the first item.
fn starts_turn(items: &[Item], at: usize, running: Option<usize>, pass: &Pass) -> bool {
    if let Some(running) = running.filter(|&running| at >= running) {
        return at == running;
    }
    let before = &items[at - 1];
    match &items[at] {
        Item::Error { .. } | Item::Notice { .. } => false,
        _ if matches!(before, Item::Agent { ends_turn: true, .. } | Item::Error { .. } | Item::Notice { .. }) => true,
        // One in the middle of a turn is how the agent made room for the rest of it.
        Item::FreshSession { .. } => !pass.marked,
        item @ Item::User { text, rewind, origin, .. } => {
            // One sent into a running turn can't be gone back to.
            rewind.is_some()
                || origin.starts_turn()
                || AppPrompt::of(text, *origin).is_some()
                // Only the user's own joins a turn that answers elsewhere.
                || matches!(pass.now(), Answers::Inbox(_) | Answers::PullRequest(_)) && !from_operator(item)
                || !pass.marked && !pass.rewinds && !matches!(before, Item::User { .. }) && !goes_on(&items[at + 1..])
        }
        _ => false,
    }
}

/// Whether the turn that a message of an old thread came in went on after it, with `rest`: threads from before
/// turns' ends were kept don't say.
fn goes_on(rest: &[Item]) -> bool {
    rest.iter().find_map(|item| match item {
        Item::Agent { ends_turn: true, .. } => Some(true),
        Item::Error { .. } | Item::Notice { .. } | Item::FreshSession { .. } => Some(false),
        item => from_operator(item).then_some(false),
    }) == Some(true)
}

#[derive(Default)]
struct Pass {
    from: Vec<(usize, Answers)>,
    starts: Vec<usize>,
    /// Where the running turn's row elsewhere ends, when that's known.
    fold: Option<usize>,
    /// The turn was cut short, by an error or by being stopped.
    cut: bool,
    /// The turn went through.
    ended: bool,
    /// The agent said something in the turn, to whomever.
    spoke: bool,
    /// Whether any turn before is marked as ended, and any message as one to go back to.
    marked: bool,
    rewinds: bool,
    owes: bool,
    said: bool,
    /// The user's last message is a slash command, which the agent may carry out without a word.
    command: bool,
    /// What the turn left running so far.
    leaving: Vec<Left>,
    /// Whom the commands still running are for, by their ids.
    commands: HashMap<String, Answers>,
    /// Whom the work is for that the agent takes up by itself as it ends, which doesn't say which that was.
    work: Vec<Answers>,
}

/// What a call left running.
enum Left {
    /// The command with this id, whose end comes as a message.
    Command(String),
    /// Work the agent itself follows.
    Work,
}

impl Pass {
    fn now(&self) -> Answers {
        self.from.last().map_or(Answers::Chat, |(_, answers)| *answers)
    }

    fn set(&mut self, at: usize, answers: Answers) {
        if self.from.is_empty() || self.now() != answers {
            self.from.push((at, answers));
        }
    }

    fn start(&mut self, at: usize, item: &Item) {
        let (before, cut) = (self.now(), self.cut);
        self.starts.push(at);
        self.close();
        let mut answers = match item {
            Item::User { .. } => self.asked_by(item, before),
            // Its handoff has it go on with what was cut short.
            Item::FreshSession { .. } if cut => before.passed_on(),
            Item::FreshSession { .. } => Answers::Nobody,
            // It went on by itself.
            _ if at == 0 || cut => before,
            _ => self.woken(before),
        };
        if answers == Answers::Nobody && self.owes {
            answers = Answers::Chat;
        }
        self.set(at, answers);
        self.fold = match item {
            Item::User {
                origin:
                    Origin::ReviewComment { folded, .. }
                    | Origin::InboxReply { folded, .. }
                    | Origin::Automation { folded, .. },
                ..
            } => folded.map(|folded| at.saturating_add(folded)),
            _ => None,
        };
    }

    /// The turn before is over: what it left running is for whom it answered in the end.
    fn close(&mut self) {
        let answers = self.now();
        for left in std::mem::take(&mut self.leaving) {
            match left {
                Left::Command(id) => drop(self.commands.insert(id, answers)),
                Left::Work => self.work.push(answers),
            }
        }
        let went_through = !self.cut && !self.from.is_empty();
        // Threads from before turns' ends were kept don't say which words were a turn's last.
        if went_through && (self.command || !self.marked && self.spoke && self.said) {
            self.owes = false;
        }
        (self.cut, self.ended, self.spoke) = (false, false, false);
    }

    /// The message `item` came into the running turn.
    fn join(&mut self, at: usize, item: &Item) {
        let now = self.now();
        if from_operator(item) || now == Answers::Nobody && self.asked_by(item, now) == Answers::Chat {
            self.set(at, Answers::Chat);
        }
    }

    /// Whom the message `item` has the agent answer, after a turn that answered `before`.
    fn asked_by(&mut self, item: &Item, before: Answers) -> Answers {
        let Item::User { text, origin, .. } = item else { return Answers::Nobody };
        if let Some(addressee) = origin.addressee() {
            return Answers::Inbox(addressee);
        }
        match *origin {
            Origin::User | Origin::Review => Answers::Chat,
            Origin::ReviewComment { review, .. } => Answers::PullRequest(review),
            Origin::App if is_answer(text) => Answers::Chat,
            Origin::App => match AppPrompt::of(text, *origin) {
                Some(AppPrompt::Unanswered) => Answers::Chat,
                Some(_) => before.passed_on(),
                None => Answers::Nobody,
            },
            Origin::Command => self.command_ended(text),
            _ => Answers::Nobody,
        }
    }

    /// Whom the commands are for that `text` says ended.
    fn command_ended(&mut self, text: &str) -> Answers {
        let mut answers = None;
        for line in text.lines() {
            let command = line.strip_prefix("Your command ").or_else(|| line.strip_prefix("Your background command "));
            let Some(id) = command.and_then(|line| line.split_once(" ended: ")).map(|(id, _)| id) else { continue };
            let left = self.commands.remove(id).unwrap_or(Answers::Chat).passed_on();
            if answers != Some(Answers::Chat) {
                answers = Some(left);
            }
        }
        answers.unwrap_or(Answers::Chat)
    }

    /// Whom a turn answers that the agent started by itself, as when work it left running ended.
    fn woken(&mut self, before: Answers) -> Answers {
        if self.work.is_empty() {
            return before.passed_on();
        }
        let chats = self.work.iter().any(|answers| *answers != Answers::Nobody);
        // Which work ended isn't known: what's the chat's counts as running until nothing else can be.
        let nobodys = self.work.iter().position(|answers| *answers == Answers::Nobody);
        self.work.remove(nobodys.unwrap_or(0));
        if chats { Answers::Chat } else { Answers::Nobody }
    }

    /// Notes what the item at `at` changes.
    fn take(&mut self, items: &[Item], at: usize) {
        match &items[at] {
            item @ Item::User { text, rewind, .. } => {
                self.rewinds |= matches!(rewind, Some(Rewind::After(_)));
                if from_operator(item) {
                    (self.owes, self.said, self.command) = (true, false, text.starts_with('/'));
                    // They may have been told of what still runs, and wait for it from here on.
                    self.commands.values_mut().for_each(|answers| *answers = Answers::Chat);
                    self.work.fill(Answers::Chat);
                }
            }
            item @ Item::Agent { ends_turn, .. } => {
                let chat = self.now() == Answers::Chat;
                if words(item).is_some_and(|text| !is_no_reply(text)) {
                    self.spoke = true;
                    self.said |= chat;
                }
                if *ends_turn {
                    self.marked = true;
                    self.ended = true;
                    if chat && self.said && finishes_turn(items, at) {
                        self.owes = false;
                    }
                }
            }
            Item::Tool(tool) => {
                self.leaving.extend(left_running(tool));
                // The user answered what it asked: what it says next is to them.
                let answered = tool.asked.as_ref().is_some_and(|asked| asked.answers.is_some());
                if answered && self.now() == Answers::Nobody {
                    self.set(at + 1, Answers::Chat);
                }
            }
            // Someone stopped it, who isn't waiting any more.
            Item::Notice { .. } => (self.owes, self.cut) = (false, true),
            Item::Error { .. } => self.cut = true,
            // What the agent followed itself ended with its session.
            Item::FreshSession { .. } => self.work.clear(),
            Item::Thinking { .. } | Item::Compacted { .. } => {}
        }
    }
}

/// What `tool` left running as its turn went on: a command of the app's (`ar_tools::processes`, and the helper's
/// `bash`), or work the agent follows itself.
fn left_running(tool: &Tool) -> Option<Left> {
    let output = tool.output.as_deref().unwrap_or_default();
    // What it says of that is all of it, or its last line.
    let last = output.trim_end().rsplit('\n').next().unwrap_or_default();
    let named = last
        .strip_prefix("Running in the background as ")
        .or_else(|| last.strip_prefix("[Still running after ")?.split_once(", as ").map(|(_, rest)| rest));
    if let Some(id) = named.and_then(|rest| rest.split(['.', ':']).next()) {
        return Some(Left::Command(id.to_owned()));
    }
    let own = matches!(tool.kind, ToolKind::Run | ToolKind::Delegate) && tool.input.contains("run_in_background");
    let input: serde_json::Value = serde_json::from_str(own.then_some(&tool.input)?).ok()?;
    input.get("run_in_background")?.as_bool()?.then_some(Left::Work)
}

#[cfg(test)]
#[path = "turns_tests.rs"]
mod tests;
