//! A conversation as the chat shows it, built from a session's [`Event`]s.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::decision::Reply;
use crate::delivery::{Addressee, Origin};
use crate::{
    AgentKind, Answer, Capabilities, ContextUsage, Event, ModelOption, PermissionRequest, PlanStep, Prompt,
    PromptAnswer, Question, ToolKind,
};

/// The current time in Unix seconds, as items keep it.
fn now() -> Option<i64> {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_secs()).ok()
}

// Serde's `skip_serializing_if` takes a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_typed(origin: &Origin) -> bool {
    *origin == Origin::User
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Item {
    /// A message from the user, with the labels of its attachments.
    User {
        text: String,
        attachments: Vec<String>,
        /// The images that went with it, as files kept with the thread.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<PathBuf>,
        /// Where the agent's conversation goes back to, to take this message
        /// back; `None` when that isn't known, as in older threads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rewind: Option<Rewind>,
        /// Who it's from: the user, or the app for them (a task, a worker's report).
        #[serde(default, skip_serializing_if = "is_typed")]
        origin: Origin,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cards: Vec<crate::delivery::MessageCard>,
        /// When it was sent, in Unix seconds; `None` in threads saved before
        /// it was kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
    },
    Agent {
        text: String,
        /// When its first text came, in Unix seconds: when the work before
        /// it ended. `None` in threads saved before it was kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
        /// Whether a turn ended with this as its last message. A turn the
        /// agent starts by itself has no message to mark where it began. Not
        /// set in threads saved before it was kept.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ends_turn: bool,
    },
    Tool(Box<Tool>),
    /// Something that happened to the conversation, such as the user stopping a turn.
    Notice {
        text: String,
    },
    Error {
        text: String,
        /// What the user can do about it, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
        /// What the agent said of it, where `text` puts that in plain words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// What the agent thought before it went on. Agents may keep the text to
    /// themselves, so it can be empty.
    Thinking {
        text: String,
        /// How long it thought, once it's done.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seconds: Option<u64>,
    },
    /// The conversation so far was summarized to free up context.
    Compacted {
        manual: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens_before: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens_after: Option<u64>,
    },
    /// The agent's session gave way to a fresh one here: a bot's full or old
    /// session to its next, or the thread's agent to another that carries it
    /// on (`continued`). What was done to hand over isn't in the
    /// conversation: only this marks it.
    FreshSession {
        /// The bot's name then.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        bot: String,
        /// What the fresh session started with as its first message: what the
        /// bot wrote for it, or what the app told the agent taking over; none
        /// when it starts from the bot's memory alone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handoff: Option<String>,
        /// When the earlier session ended, in Unix seconds; `None` in threads
        /// saved before it was kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
        /// Set when the fresh session is another agent's or model's, which
        /// carries the thread on: the conversation says with whom, and why.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continued: Option<Continued>,
    },
}

/// A thread going on with another agent or model, as its conversation marks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Continued {
    /// Who it goes on with, as shown: "Claude Opus 5.5".
    pub with: String,
    /// Who worked on it until then: "Codex".
    pub from: String,
    /// Why, when known: "Codex reached its usage limit".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The session it had with another agent until then, which that agent can
    /// still resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PreviousSession>,
}

/// What a thread ran on before it went on with another agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousSession {
    pub agent: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Continued {
    /// The mark as one line: who carries on, and why, or else what it ran on before.
    pub fn label(&self) -> String {
        match self.reason.as_deref().map(str::trim).filter(|reason| !reason.is_empty()) {
            Some(reason) => format!("Continued with {} · {reason}", self.with),
            None if self.previous.is_some() => format!("Continued with {} · ran on {} before", self.with, self.from),
            None => format!("Continued with {}", self.with),
        }
    }
}

/// Where an agent's conversation goes back to, to take a message back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rewind {
    /// Its beginning: the message was the first.
    Start,
    /// Just after the agent's message with this id.
    After(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub kind: ToolKind,
    pub summary: String,
    pub status: ToolStatus,
    pub output: Option<String>,
    /// The tool's own name, to show; see [`Tool::label`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// The MCP server the tool is from, if it is one's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The tool's input, as the agent sent it (JSON); empty in threads saved
    /// before it was kept.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub input: String,
    /// The subagent the call started, and what it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentRun>,
    /// The questions the call asked the user, and how they were answered,
    /// once they no longer wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<Asked>,
}

/// Questions the agent asked through a tool call, kept with their answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub questions: Vec<Question>,
    /// The answer to each question, in order; `None` when they were skipped
    /// or the turn ended first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<Vec<Answer>>,
}

impl Asked {
    /// The questions `request` asks, unanswered; `None` when it asks none.
    fn unanswered(request: &PermissionRequest) -> Option<Self> {
        match &request.prompt {
            Some(Prompt::Questions { questions }) => Some(Self { questions: questions.clone(), answers: None }),
            _ => None,
        }
    }
}

/// A subagent's work, under the tool call that started it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRun {
    /// Which subagent, when the agent says.
    pub kind: Option<String>,
    pub description: String,
    /// What it's doing now, as it last said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    /// Its own tool calls, in order.
    #[serde(default)]
    pub calls: Vec<Tool>,
    #[serde(default)]
    pub finished: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Tool {
    /// A call that has just started.
    pub fn started(call: crate::ToolCall) -> Self {
        Self {
            id: call.id,
            name: call.name,
            kind: call.kind,
            summary: call.summary,
            status: ToolStatus::Running,
            output: None,
            label: call.label,
            server: call.server,
            input: call.input,
            subagent: None,
            asked: None,
        }
    }

    /// Takes in what more is known of the call.
    fn told_again(&mut self, call: crate::ToolCall) {
        (self.name, self.label, self.server) = (call.name, call.label, call.server);
        (self.kind, self.summary, self.input) = (call.kind, call.summary, call.input);
    }

    /// Records the call's result.
    fn finish(&mut self, output: String, is_error: bool) {
        if self.status != ToolStatus::Denied {
            self.status = if is_error { ToolStatus::Failed } else { ToolStatus::Done };
        }
        self.output = Some(output);
    }

    /// The request it waits on an answer to, whichever way that goes to the agent; none for questions from before
    /// a restart, which wait for the thread to resume.
    pub fn waiting(&self) -> Option<&PermissionRequest> {
        match &self.status {
            ToolStatus::Asking(request) => Some(request),
            ToolStatus::Held(request) if request.is_posted() && self.asked.is_none() => Some(request),
            _ => None,
        }
    }

    /// Whether it's a question no call waits on ([`PermissionRequest::is_posted`]), unanswered.
    fn is_posted(&self) -> bool {
        matches!(self.status, ToolStatus::Held(_)) && self.waiting().is_some()
    }

    /// Gives up on what it asks or does: its questions stay on record, unanswered.
    fn cut_short(&mut self) {
        if let ToolStatus::Asking(request) | ToolStatus::Held(request) = &self.status {
            self.asked = Asked::unanswered(request);
        }
        if matches!(self.status, ToolStatus::Running | ToolStatus::Asking(_) | ToolStatus::Held(_)) {
            self.status = ToolStatus::Interrupted;
        }
    }

    /// Takes the decision made on its questions, which no call waited on: answered it's done, skipped denied.
    fn take_decision(&mut self) -> Option<Asked> {
        let (ToolStatus::Held(_), Some(asked)) = (&self.status, &self.asked) else { return None };
        self.status = if asked.answers.is_some() { ToolStatus::Done } else { ToolStatus::Denied };
        Some(asked.clone())
    }

    /// The tool's name to show.
    pub fn label(&self) -> &str {
        if self.label.is_empty() { &self.name } else { &self.label }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// Waiting for the user to allow or deny it.
    Asking(PermissionRequest),
    Running,
    Done,
    Failed,
    Denied,
    /// The agent stopped, or the app quit, before it finished.
    Interrupted,
    /// Questions no call waits on, which the user still answers (or skips):
    /// `asked` is `None` while they wait, and holds the decision once made.
    /// Asked with the app's own tool ([`PermissionRequest::is_posted`]), the
    /// agent gets it as a message; asked before the app quit, with its resume
    /// message. Never as a live request.
    Held(PermissionRequest),
}

/// What the agent is doing during a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    /// Nothing has come back since the user's message.
    Starting,
    /// Working out what to do next, between tools and text.
    Thinking,
    /// Writing its reply.
    Writing,
    /// Using a tool of this kind.
    Tool(ToolKind),
    /// Waiting for the user to allow a tool.
    Waiting,
    /// A bot handing over to its next session, out of the conversation: the
    /// thread's runner says so, the transcript never does.
    HandingOver,
}

#[derive(Debug, Default)]
pub struct Transcript {
    /// The items at hand: the conversation's newest, from [`Self::offset`] on.
    /// Indices into it are the items' places less the offset.
    pub items: Vec<Item>,
    /// How many of the conversation's first items aren't at hand (a long
    /// thread opens with only its newest; earlier ones come as they're needed).
    pub offset: usize,
    /// Whether the agent is working on a turn.
    pub busy: bool,
    /// The place in the conversation of the running turn's first item; not
    /// kept, and `None` between turns.
    turn: Option<usize>,
    pub session_id: Option<String>,
    /// The agent's last message the conversation can be rewound to.
    pub checkpoint: Option<String>,
    /// The model in use, as the agent names it.
    pub model: Option<String>,
    /// The effort level in use, if the agent says.
    pub effort: Option<String>,
    /// The models the user can switch to.
    pub models: Vec<ModelOption>,
    pub context: Option<ContextUsage>,
    /// The agent's plan for its work, as last set.
    pub plan: Vec<PlanStep>,
    /// What the session offers, once the agent has said.
    pub capabilities: Option<Capabilities>,
    /// Whether the agent began a block of text that has no item yet.
    text_started: bool,
    /// When the thinking in progress began.
    thinking_since: Option<std::time::Instant>,
    /// What the agent said of the error the turn is about to finish with ([`Event::PassingError`]).
    error_detail: Option<String>,
    /// When the running turn's commands started, in Unix seconds, by their calls' ids; not kept.
    running_since: HashMap<String, i64>,
}

/// A command the agent's turn runs now, and waits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningCommand {
    /// Its call's id.
    pub id: String,
    /// The command, on one line.
    pub command: String,
    /// When it started, in Unix seconds.
    pub since: i64,
}

impl Transcript {
    /// A transcript continuing `items` from an earlier run, whose agent is no
    /// longer running: what was still going on then was interrupted.
    pub fn restore(items: Vec<Item>) -> Self {
        Self::restore_from(0, items)
    }

    /// [`Self::restore`] with only the conversation's items from place `offset` on.
    pub fn restore_from(offset: usize, items: Vec<Item>) -> Self {
        Self::restore_holding(offset, items, false)
    }

    /// [`Self::restore_from`], where the questions that waited stay for the
    /// user to answer (when `hold_questions`), to go to the agent as it resumes.
    pub fn restore_holding(offset: usize, items: Vec<Item>, hold_questions: bool) -> Self {
        let mut transcript = Self { items, offset, ..Self::default() };
        transcript.interrupt(hold_questions);
        transcript
    }

    /// Puts `earlier`, the items just before those at hand, in front of them.
    pub fn prepend(&mut self, earlier: Vec<Item>) {
        self.offset = self.offset.saturating_sub(earlier.len());
        self.items.splice(0..0, earlier);
    }

    /// The conversation's whole length.
    pub fn len(&self) -> usize {
        self.offset + self.items.len()
    }

    /// Whether the conversation has no items.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Where the running turn begins among the items at hand: its message, or
    /// what the agent did first when it went on by itself. `None` while no
    /// turn runs, or one with nothing to show yet.
    pub fn turn_start(&self) -> Option<usize> {
        self.turn.filter(|_| self.busy).map(|turn| turn.saturating_sub(self.offset))
    }

    /// The pull request being answered in the running turn, if it started with a comment.
    pub fn answering_review(&self) -> Option<u64> {
        let Item::User { origin: Origin::ReviewComment { review, .. }, .. } = self.items.get(self.turn_start()?)?
        else {
            return None;
        };
        Some(*review)
    }

    /// What the running turn, about to end, comes to.
    pub fn turn_ending(&self) -> TurnEnding {
        let turn = self.turn_start().and_then(|start| self.items.get(start..)).unwrap_or_default();
        TurnEnding {
            reply: turn.iter().rev().filter_map(words).find(|text| !is_no_reply(text)).map(str::to_owned),
            to_operator: turn.iter().any(from_operator),
        }
    }

    /// Finalizes the quiet row before the next turn can start. Keep a last
    /// message outside the row if nothing was posted and the agent had words
    /// for the user. On failure, the error or stop notice is added separately.
    pub fn settle_review_turn(&mut self, posted: bool, finished: bool) -> Option<usize> {
        let start = self.turn_start()?;
        let (_, None) = elsewhere(self.items.get(start)?)? else { return None };
        let work = &self.items[start + 1..];
        let end = if let Some(operator) = work.iter().position(from_operator) {
            start + 1 + operator
        } else if finished
            && !posted
            && let Some(last) = work.iter().rposition(|item| words(item).is_some())
            && words(&work[last]).is_some_and(|text| !is_no_reply(text))
        {
            // Consecutive text blocks at the end make up the final message.
            let first = work[..last].iter().rposition(|item| !matches!(item, Item::Agent { .. }));
            start + 1 + first.map_or(0, |at| at + 1)
        } else {
            self.items.len()
        };
        if let Item::User { origin: Origin::ReviewComment { folded, .. } | Origin::InboxReply { folded, .. }, .. } =
            &mut self.items[start]
        {
            *folded = Some(end - start);
        }
        Some(start)
    }

    /// Notes that the final words of the running turn, an automation's, became
    /// the bot's post number `sent`: the turn folds. Returns where it begins.
    pub fn settle_report(&mut self, sent: u64) -> Option<usize> {
        let start = self.turn_start()?;
        let length = self.items.len() - start;
        let Item::User { origin: Origin::Automation { post, folded, .. }, .. } = self.items.get_mut(start)? else {
            return None;
        };
        (*post, *folded) = (Some(sent), Some(length));
        Some(start)
    }

    /// What the running turn, about to end, says last: its words with nothing done
    /// after them. None when it says nothing, or did something since it last did.
    pub fn final_words(&self) -> Option<String> {
        let turn = self.items.get(self.turn_start()?..)?;
        let last = turn.iter().rposition(|item| !matches!(item, Item::Thinking { .. }))?;
        words(&turn[last])?;
        // Consecutive text blocks at the end make up the final message.
        let first = turn[..last].iter().rposition(|item| !matches!(item, Item::Agent { .. })).map_or(0, |at| at + 1);
        Some(turn[first..=last].iter().filter_map(words).map(str::trim).collect::<Vec<_>>().join("\n\n"))
    }

    /// What the running turn has just said, with nothing done since: a message
    /// taken in now comes after an answer rather than in the middle of the work.
    pub fn said_just_now(&self) -> Option<String> {
        self.items.last().and_then(words)?;
        self.final_words()
    }

    /// The folding row of a turn that answers somewhere else at `index`, either
    /// streaming or kept with history.
    pub fn elsewhere_turn_at(&self, index: usize) -> Option<ElsewhereTurn> {
        let items = &self.items;
        if matches!(items.get(index)?, Item::Error { .. }) {
            // What cut a turn short that went on right after is part of its row.
            let before = items[..index].iter().rposition(|item| !matches!(item, Item::Error { .. }))?;
            return self.elsewhere_turn_at(before).filter(|turn| turn.range.contains(&index));
        }
        let live = self.turn_start().filter(|&start| start <= index).and_then(|start| {
            let (about, None) = elsewhere(items.get(start)?)? else { return None };
            let end = fold_end(items, start, None);
            (index < end).then_some(ElsewhereTurn { about, range: start..end, live: end == items.len() })
        });
        Some(joined(items, live.or_else(|| saved_turn(items, index))?, self.turn_start()))
    }

    /// Notes that a turn starts with the next item, unless one already runs.
    fn start_turn(&mut self) {
        if !self.busy || self.turn.is_none() {
            self.turn = Some(self.len());
            self.running_since.clear();
        }
    }

    /// The commands the running turn waits on, in the order they started. A subagent's aren't among
    /// them, nor one that waits to be allowed.
    pub fn running_commands(&self) -> Vec<RunningCommand> {
        let Some(start) = self.turn_start() else { return Vec::new() };
        let running = |item: &Item| match item {
            Item::Tool(tool) if tool.kind == ToolKind::Run && tool.status == ToolStatus::Running => {
                let since = *self.running_since.get(&tool.id)?;
                let command = tool.summary.lines().next().unwrap_or_default().to_owned();
                Some(RunningCommand { id: tool.id.clone(), command, since })
            }
            _ => None,
        };
        self.items.iter().skip(start).filter_map(running).collect()
    }

    /// Marks the running turn's last message as the one it ended with; returns
    /// its index.
    fn end_turn(&mut self) -> Option<usize> {
        let start = self.turn.take()?.saturating_sub(self.offset);
        let (index, item) = self
            .items
            .iter_mut()
            .enumerate()
            .skip(start)
            .rfind(|(_, item)| matches!(item, Item::Agent { text, .. } if !text.trim().is_empty()))?;
        if let Item::Agent { ends_turn, .. } = item {
            *ends_turn = true;
        }
        Some(index)
    }

    /// Marks the tool calls still running or waiting as interrupted, a
    /// subagent's too. Questions no call waits on go on waiting.
    fn interrupt(&mut self, hold_questions: bool) {
        fn stop(tool: &mut Tool) {
            tool.cut_short();
            if let Some(run) = &mut tool.subagent {
                run.calls.iter_mut().for_each(stop);
            }
        }
        for item in &mut self.items {
            if let Item::Tool(tool) = item {
                match &tool.status {
                    _ if tool.is_posted() => {}
                    ToolStatus::Held(_) if hold_questions => {}
                    ToolStatus::Asking(request) if hold_questions && Asked::unanswered(request).is_some() => {
                        tool.status = ToolStatus::Held(request.clone());
                        tool.asked = None;
                    }
                    _ => stop(tool),
                }
            }
        }
    }

    /// Where the agent's conversation goes back to, to take back the user's
    /// message at `index`; `None` when that isn't known, or the message is
    /// from before a fresh session, whose conversation never held it.
    pub fn rewind_point(&self, index: usize) -> Option<&Rewind> {
        let Some(Item::User { rewind: Some(rewind), .. }) = self.items.get(index) else { return None };
        let fresh_since = self.items[index..].iter().any(|item| matches!(item, Item::FreshSession { .. }));
        (!fresh_since).then_some(rewind)
    }

    /// Takes back the user's message at `index` and what followed it;
    /// returns where the agent's conversation goes back to, or `None` (and
    /// changes nothing) when it can't ([`Self::rewind_point`]).
    pub fn rewind(&mut self, index: usize) -> Option<Rewind> {
        let rewind = self.rewind_point(index)?.clone();
        self.items.truncate(index);
        self.busy = false;
        self.turn = None;
        match &rewind {
            Rewind::After(id) => self.checkpoint = Some(id.clone()),
            Rewind::Start => {
                self.checkpoint = None;
                self.session_id = None;
            }
        }
        Some(rewind)
    }

    /// The last message of the user's own, which updates sent with it
    /// (shown as an item right after it) don't take the place of.
    pub fn last_message_index(&self) -> Option<usize> {
        let last = self.items.iter().rposition(|item| matches!(item, Item::User { .. }))?;
        let own = |index: usize| matches!(self.items.get(index), Some(Item::User { origin: Origin::User, .. }));
        Some(if !own(last) && last > 0 && own(last - 1) { last - 1 } else { last })
    }

    pub fn push_user(
        &mut self,
        text: String,
        attachments: Vec<String>,
        images: Vec<PathBuf>,
        origin: Origin,
        cards: Vec<crate::delivery::MessageCard>,
    ) {
        let replied = self.offset > 0 || self.items.iter().any(|item| !matches!(item, Item::User { .. }));
        let rewind = match &self.checkpoint {
            Some(id) => Some(Rewind::After(id.clone())),
            // Nothing from the agent yet: taking the message back starts over.
            None if !replied && self.session_id.is_none() => Some(Rewind::Start),
            None => None,
        };
        self.error_detail = None;
        self.start_turn();
        self.items.push(Item::User { text, attachments, images, rewind, origin, cards, at: now() });
        self.busy = true;
    }

    /// Adds a message the agent took into its turn ([`crate::Event::Steered`]).
    /// The conversation can't go back to just before it: that would cut
    /// the turn in the middle.
    pub fn push_steered(
        &mut self,
        text: String,
        attachments: Vec<String>,
        images: Vec<PathBuf>,
        origin: Origin,
        cards: Vec<crate::delivery::MessageCard>,
    ) {
        self.end_thinking();
        self.items.push(Item::User { text, attachments, images, rewind: None, origin, cards, at: now() });
        self.busy = true;
    }

    /// Records `event`; returns the index of the first item it changed, if any.
    pub fn apply(&mut self, event: Event) -> Option<usize> {
        // What the agent does after thinking ends the thinking.
        let thought = match &event {
            Event::TextStarted
            | Event::TextDelta(_)
            | Event::ToolCall(_)
            | Event::PermissionRequest(_)
            | Event::TurnFinished { .. }
            | Event::Exited { .. }
            | Event::ThinkingStarted => self.end_thinking(),
            _ => None,
        };
        // The agent at work with no message that started it went on by itself,
        // as when work it left running in the background ended: it's busy again.
        if event.is_work() {
            self.start_turn();
            self.busy = true;
        }
        let changed = self.apply_event(event);
        match (thought, changed) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Times the thinking in progress, if there is one; returns its index.
    fn end_thinking(&mut self) -> Option<usize> {
        let since = self.thinking_since.take()?;
        let index = self.items.iter().rposition(|item| matches!(item, Item::Thinking { seconds: None, .. }))?;
        if let Item::Thinking { seconds, .. } = &mut self.items[index] {
            *seconds = Some(since.elapsed().as_secs());
        }
        Some(index)
    }

    /// Changes the subagent run of the call `id`; returns the call's index.
    fn subagent(&mut self, id: &str, change: impl FnOnce(&mut SubagentRun)) -> Option<usize> {
        let index = self.tool_index(Some(id), None)?;
        let Item::Tool(tool) = &mut self.items[index] else { return None };
        change(tool.subagent.get_or_insert_with(SubagentRun::default));
        Some(index)
    }

    /// Records what a subagent did under the call `id` that started it.
    fn subagent_event(&mut self, id: &str, event: Event) -> Option<usize> {
        match event {
            Event::ToolCall(call) => {
                self.subagent(id, |run| match run.calls.iter_mut().rev().find(|tool| tool.id == call.id) {
                    Some(tool) => tool.told_again(call),
                    None => run.calls.push(Tool::started(call)),
                })
            }
            Event::ToolResult { id: call, output, is_error } => {
                // A subagent's call the user was asked about also has a card of its own.
                let asked = self.tool_index(Some(&call), None);
                if let Some(asked) = asked
                    && let Item::Tool(tool) = &mut self.items[asked]
                {
                    tool.finish(output.clone(), is_error);
                }
                let changed = self.subagent(id, |run| {
                    if let Some(tool) = run.calls.iter_mut().rev().find(|tool| tool.id == call) {
                        tool.finish(output, is_error);
                    }
                });
                match (asked, changed) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
            }
            _ => None,
        }
    }

    /// Records `event`, after the thinking it ends.
    fn apply_event(&mut self, event: Event) -> Option<usize> {
        match event {
            Event::Started { id, model, .. } => {
                self.session_id = Some(id);
                self.model = model;
                None
            }
            Event::TextStarted => {
                // The block gets its item with its first text, so an empty block shows nothing.
                self.text_started = true;
                None
            }
            Event::TextDelta(text) => {
                if !std::mem::take(&mut self.text_started)
                    && let Some(Item::Agent { text: current, ends_turn: false, .. }) = self.items.last_mut()
                {
                    current.push_str(&text);
                    Some(self.items.len() - 1)
                } else {
                    Some(self.push(Item::Agent { text, at: now(), ends_turn: false }))
                }
            }
            Event::Dropped => {
                self.text_started = false;
                self.thinking_since = None;
                let start = self.turn_start()?;
                let written = |item: &Item| matches!(item, Item::Agent { .. } | Item::Thinking { .. });
                let kept =
                    self.items[start..].iter().rposition(|item| !written(item)).map_or(start, |at| start + at + 1);
                (kept < self.items.len()).then(|| {
                    self.items.truncate(kept);
                    kept
                })
            }
            Event::ToolCall(call) => {
                // More of the input of one that's shown already.
                let open = |tool: &Tool| matches!(tool.status, ToolStatus::Running | ToolStatus::Asking(_));
                if let Some(index) = self.tool_index(Some(&call.id), None)
                    && let Item::Tool(tool) = &mut self.items[index]
                    && open(tool)
                {
                    tool.told_again(call);
                    return Some(index);
                }
                if call.kind == ToolKind::Run
                    && let Some(now) = now()
                {
                    self.running_since.insert(call.id.clone(), now);
                }
                Some(self.push(Item::Tool(Box::new(Tool::started(call)))))
            }
            Event::ToolResult { id, output, is_error } => {
                let index = self.tool_index(Some(&id), None)?;
                let Item::Tool(tool) = &mut self.items[index] else { return None };
                tool.finish(output, is_error);
                Some(index)
            }
            Event::PermissionRequest(request) => {
                if let Some(index) = self.tool_index(request.tool_call_id.as_deref(), Some(&request.tool))
                    && let Item::Tool(tool) = &mut self.items[index]
                {
                    tool.status = ToolStatus::Asking(request);
                    return Some(index);
                }
                Some(self.push(Item::Tool(Box::new(Tool {
                    id: request.tool_call_id.clone().unwrap_or_default(),
                    name: request.tool.clone(),
                    kind: request.kind,
                    summary: request.summary.clone(),
                    output: None,
                    label: String::new(),
                    server: None,
                    input: request.input.clone(),
                    subagent: None,
                    asked: None,
                    status: ToolStatus::Asking(request),
                }))))
            }
            Event::PassingError { detail, .. } => {
                self.error_detail = Some(detail);
                None
            }
            Event::TurnFinished { error } => {
                self.busy = false;
                let detail = self.error_detail.take();
                match error {
                    Some(text) => {
                        // Words cut off by an error aren't what the turn ended with.
                        self.turn = None;
                        Some(self.push(Item::Error { text, hint: None, detail }))
                    }
                    None => self.end_turn(),
                }
            }
            Event::Models(models) => {
                self.models = models;
                None
            }
            Event::Settings { model, effort } => {
                self.model = model.or(self.model.take());
                self.effort = effort.or(self.effort.take());
                None
            }
            Event::ContextUsage(usage) => {
                self.context = Some(usage);
                None
            }
            // The thread follows the move; the conversation doesn't change.
            Event::Capabilities(capabilities) => {
                self.capabilities = Some(capabilities);
                None
            }
            // The app keeps the usage and the thread its mode, and the delivery follows a message sent
            // into the turn (which joins the conversation as it's taken in): the conversation doesn't change.
            Event::WorkspaceChanged { .. }
            | Event::WorkUsage(_)
            | Event::ModelsUsed(_)
            | Event::Usage(_)
            | Event::CreditsCharged { .. }
            | Event::LimitResetApplied(_)
            | Event::NotRewound { .. }
            | Event::PermissionMode(_)
            | Event::Steered { .. }
            | Event::ContextEntry(_)
            | Event::BackgroundWork { .. }
            | Event::AppToolCall(_)
            | Event::AppToolCancelled { .. }
            | Event::TokenNeeded { .. }
            | Event::Handoff { .. } => None,
            Event::ThinkingStarted => {
                self.thinking_since = Some(std::time::Instant::now());
                Some(self.push(Item::Thinking { text: String::new(), seconds: None }))
            }
            Event::ThinkingDelta(more) => match self.items.last_mut() {
                Some(Item::Thinking { text, seconds: None }) => {
                    text.push_str(&more);
                    Some(self.items.len() - 1)
                }
                _ => None,
            },
            Event::Compacted(compaction) => Some(self.push(Item::Compacted {
                manual: compaction.manual,
                tokens_before: compaction.tokens_before,
                tokens_after: compaction.tokens_after,
            })),
            Event::SubagentStarted { tool_call_id, subagent, description } => self.subagent(&tool_call_id, |run| {
                run.kind = subagent;
                run.description = description;
            }),
            Event::SubagentProgress { tool_call_id, description } => {
                self.subagent(&tool_call_id, |run| run.progress = Some(description))
            }
            Event::SubagentFinished { tool_call_id, error } => self.subagent(&tool_call_id, |run| {
                run.finished = true;
                run.error = error;
            }),
            Event::Subagent { tool_call_id, event } => self.subagent_event(&tool_call_id, *event),
            Event::Plan(plan) => {
                self.plan = plan;
                None
            }
            Event::Checkpoint { id } => {
                self.checkpoint = Some(id);
                None
            }
            Event::Exited { error } => {
                self.busy = false;
                self.turn = None;
                self.interrupt(false);
                let error = error.unwrap_or_else(|| "The agent has stopped.".to_owned());
                Some(self.push(Item::Error { text: error, hint: None, detail: None }))
            }
        }
    }

    /// The model in use among the ones the user can pick.
    pub fn current_model(&self) -> Option<&ModelOption> {
        let model = self.model.as_deref()?;
        self.models.iter().find(|option| option.model.as_deref() == Some(model) || option.id == model)
    }

    /// What the agent is doing now; `None` when it isn't working.
    pub fn activity(&self) -> Option<Activity> {
        if !self.busy {
            return None;
        }
        let tools = self.items.iter().rev().take_while(|item| !matches!(item, Item::User { .. }));
        let mut running = None;
        for item in tools {
            if let Item::Tool(tool) = item {
                match tool.status {
                    ToolStatus::Asking(_) => return Some(Activity::Waiting),
                    ToolStatus::Running if running.is_none() => running = Some(tool.kind),
                    _ => {}
                }
            }
        }
        if let Some(kind) = running {
            return Some(Activity::Tool(kind));
        }
        Some(match self.items.last() {
            // Nothing has come back yet for the message, or for a fresh session's handoff.
            Some(Item::User { .. } | Item::FreshSession { .. }) | None => Activity::Starting,
            Some(Item::Agent { .. }) => Activity::Writing,
            Some(
                Item::Tool(_)
                | Item::Error { .. }
                | Item::Notice { .. }
                | Item::Thinking { .. }
                | Item::Compacted { .. },
            ) => Activity::Thinking,
        })
    }

    /// The agent's last reply among the items at hand.
    pub fn last_reply(&self) -> Option<&str> {
        let (index, text) =
            self.items.iter().enumerate().rev().find_map(|(index, item)| Some((index, words(item)?)))?;
        self.elsewhere_turn_at(index).is_none().then_some(text)
    }

    /// Whether the agent's session started with what it wrote for itself at
    /// the end of the one before ([`Item::FreshSession`]), as far as the
    /// items at hand say. What the app wrote for an agent taking over isn't that.
    pub fn began_with_handoff(&self) -> bool {
        self.items.iter().rev().find_map(|item| match item {
            Item::FreshSession { handoff, continued, .. } => Some(handoff.is_some() && continued.is_none()),
            _ => None,
        }) == Some(true)
    }

    /// Forgets the agent's session, for a thread that goes on with another
    /// agent or model: its id, where it could be rewound to, and what it
    /// said of itself (its model, effort, models, context and what it offers).
    /// The conversation and the plan stay.
    pub fn forget_session(&mut self) {
        self.busy = false;
        self.interrupt(false);
        self.session_id = None;
        self.checkpoint = None;
        self.model = None;
        self.effort = None;
        self.models.clear();
        self.context = None;
        self.capabilities = None;
        self.text_started = false;
        self.thinking_since = None;
    }

    /// Ends the turn the user stopped: whatever the agent reports for it is
    /// replaced by a notice, and what was still running is interrupted.
    pub fn stopped(&mut self) -> usize {
        self.stopped_with("Stopped".into())
    }

    /// Ends a stopped turn as [`Self::stopped`] does, with `notice` saying
    /// who stopped it, such as "Stopped by Hubie: pausing all work".
    /// The first item it changed: a question it closed ([`Self::close_posted`]), or the notice.
    pub fn stopped_with(&mut self, notice: String) -> usize {
        self.busy = false;
        self.interrupt(false);
        let closed = self.close_posted();
        let notice = self.push(Item::Notice { text: notice });
        closed.unwrap_or(notice)
    }

    /// Asks `request`, questions no call waits on ([`PermissionRequest::is_posted`]); where they are.
    pub fn post(&mut self, request: PermissionRequest) -> usize {
        self.push(Item::Tool(Box::new(Tool {
            id: request.id.clone(),
            name: request.tool.clone(),
            kind: request.kind,
            summary: request.summary.clone(),
            output: None,
            label: "ask_user".to_owned(),
            server: None,
            input: request.input.clone(),
            subagent: None,
            asked: None,
            status: ToolStatus::Held(request),
        })))
    }

    /// The open questions no call waits on, and where they are.
    pub fn posted(&self) -> impl Iterator<Item = (usize, &PermissionRequest)> {
        self.items.iter().enumerate().filter_map(|(index, item)| match item {
            Item::Tool(tool) if tool.is_posted() => Some((index, tool.waiting()?)),
            _ => None,
        })
    }

    /// Whether the turn that ran last asked such a question, which is still open.
    pub fn ended_asking(&self) -> bool {
        let message = self.items.iter().rposition(|item| matches!(item, Item::User { .. }));
        self.posted().last().is_some_and(|(index, _)| Some(index) > message)
    }

    /// Closes the open questions no call waits on, unanswered; the first there was.
    pub fn close_posted(&mut self) -> Option<usize> {
        let mut first = None;
        for (index, item) in self.items.iter_mut().enumerate() {
            if let Item::Tool(tool) = item
                && tool.is_posted()
            {
                tool.cut_short();
                first = first.or(Some(index));
            }
        }
        first
    }

    /// Where the tool call waiting on request `id` is, and the request, if one still waits on it.
    pub fn asking(&self, id: &str) -> Option<(usize, &PermissionRequest)> {
        self.items.iter().enumerate().rev().find_map(|(index, item)| match item {
            Item::Tool(tool) => Some((index, tool.waiting().filter(|request| request.id == id)?)),
            _ => None,
        })
    }

    /// Where the questions no call waits on that wait for an answer are, asked
    /// with the app's own tool or before the app restarted; and their requests.
    pub fn held_questions(&self) -> impl Iterator<Item = (usize, &PermissionRequest)> {
        self.items.iter().enumerate().filter_map(|(index, item)| match item {
            Item::Tool(tool) => match (&tool.status, &tool.asked) {
                (ToolStatus::Held(request), None) => Some((index, request)),
                _ => None,
            },
            _ => None,
        })
    }

    /// The first questions from before the restart that still wait for the user,
    /// whose answers the thread resumes with.
    pub fn first_held(&self) -> Option<usize> {
        self.held_questions().find(|(_, request)| !request.is_posted()).map(|(index, _)| index)
    }

    /// Whether questions from before the restart still wait for the user.
    pub fn holds_questions(&self) -> bool {
        self.first_held().is_some()
    }

    /// Where held request `id` is, while it waits.
    pub fn held_at(&self, id: &str) -> Option<(usize, &PermissionRequest)> {
        self.held_questions().find(|(_, request)| request.id == id)
    }

    /// Records the user's `reply` to the held questions at `index`; the
    /// request, when they were waiting.
    pub fn decide_held(&mut self, index: usize, reply: &Reply) -> Option<PermissionRequest> {
        let Some(Item::Tool(tool)) = self.items.get_mut(index) else { return None };
        let ToolStatus::Held(request) = &tool.status else { return None };
        if tool.asked.is_some() {
            return None;
        }
        let request = request.clone();
        let answers = match reply {
            Reply::Prompt(PromptAnswer::Answers(answers)) => Some(answers.clone()),
            _ => None,
        };
        tool.asked = Asked::unanswered(&request).map(|asked| Asked { answers, ..asked });
        Some(request)
    }

    /// Takes the decisions made on held questions, to send them to the
    /// agent: those answered are done, those skipped denied.
    pub fn take_held_decisions(&mut self) -> Vec<Asked> {
        let taken = self.items.iter_mut().filter_map(|item| match item {
            Item::Tool(tool) => tool.take_decision(),
            _ => None,
        });
        taken.collect()
    }

    /// Takes the decision made on the questions at `index`, as [`Self::take_held_decisions`] does.
    pub fn take_decision(&mut self, index: usize) -> Option<Asked> {
        let Some(Item::Tool(tool)) = self.items.get_mut(index) else { return None };
        tool.take_decision()
    }

    /// Gives up on the questions held since a restart, answered or not: they're cut short.
    pub fn drop_held(&mut self) {
        for item in &mut self.items {
            if let Item::Tool(tool) = item
                && matches!(tool.status, ToolStatus::Held(_))
                && !tool.is_posted()
            {
                tool.cut_short();
            }
        }
    }

    /// The requests the agent waits on, oldest first.
    pub fn requests(&self) -> impl Iterator<Item = &PermissionRequest> {
        self.items.iter().filter_map(|item| match item {
            Item::Tool(tool) => tool.waiting(),
            _ => None,
        })
    }

    /// Records `reply` to the request of the tool at `index`, returning the
    /// request to pass on to the agent. Questions are kept with their answers.
    pub fn answer(&mut self, index: usize, reply: &Reply) -> Option<PermissionRequest> {
        let Some(Item::Tool(tool)) = self.items.get_mut(index) else { return None };
        let ToolStatus::Asking(request) = &tool.status else { return None };
        let request = request.clone();
        tool.asked = Asked::unanswered(&request).map(|asked| Asked {
            answers: match reply {
                Reply::Prompt(PromptAnswer::Answers(answers)) => Some(answers.clone()),
                _ => None,
            },
            ..asked
        });
        tool.status = if reply.allows() { ToolStatus::Running } else { ToolStatus::Denied };
        Some(request)
    }

    fn push(&mut self, item: Item) -> usize {
        self.items.push(item);
        self.items.len() - 1
    }

    /// The latest tool call with `id`; or without one, the latest running call of `name`.
    fn tool_index(&self, id: Option<&str>, name: Option<&str>) -> Option<usize> {
        self.items.iter().rposition(|item| match (item, id) {
            (Item::Tool(tool), Some(id)) => tool.id == id,
            (Item::Tool(tool), None) => Some(tool.name.as_str()) == name && tool.status == ToolStatus::Running,
            _ => false,
        })
    }
}

/// `text` with the paths in `folder` relative to it, for showing tool calls in a repo.
pub fn relative_paths(text: &str, folder: &std::path::Path) -> String {
    let mut prefix = folder.to_string_lossy().into_owned();
    if prefix.is_empty() {
        return text.to_owned();
    }
    prefix.push(std::path::MAIN_SEPARATOR);
    text.replace(&prefix, "")
}

/// A token count the short way: 950, 26k, 386.9k, 1M.
#[allow(clippy::cast_precision_loss)]
pub fn tokens_label(tokens: u64) -> String {
    // Counts stay far below where f64 loses precision.
    let (value, unit) = match tokens {
        0..1_000 => return tokens.to_string(),
        1_000..1_000_000 => (tokens as f64 / 1_000., "k"),
        _ => (tokens as f64 / 1_000_000., "M"),
    };
    format!("{}{unit}", one_decimal(value))
}

/// `part` out of `whole` as a percentage: 58%, 35.1%, 0%.
#[allow(clippy::cast_precision_loss)]
pub fn percent_label(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "0%".to_owned();
    }
    format!("{}%", one_decimal(part as f64 * 100. / whole as f64))
}

/// `value` with one decimal, without a trailing `.0`.
fn one_decimal(value: f64) -> String {
    let text = format!("{:.1}", (value * 10.).round() / 10.);
    text.strip_suffix(".0").map_or_else(|| text.clone(), str::to_owned)
}

/// The files in pasted text, when it is only `file://` URIs, one per line, as
/// file managers copy files; `None` for any other text.
pub fn pasted_paths(text: &str) -> Option<Vec<PathBuf>> {
    let lines: Vec<&str> =
        text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).collect();
    if lines.is_empty() {
        return None;
    }
    lines
        .into_iter()
        .map(|line| {
            let path = line.strip_prefix("file://")?;
            // Only local files: `file:///path` or `file://localhost/path`.
            let path = path.strip_prefix("localhost").unwrap_or(path);
            path.starts_with('/').then(|| PathBuf::from(percent_decode(path)))
        })
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) =
                (bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex))
        {
            decoded.push(u8::try_from(high * 16 + low).unwrap_or(b'?'));
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Where a turn whose work is one closed row in the chat had its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elsewhere {
    /// On the pull request with this id, whose comment it answered.
    PullRequest(u64),
    /// In the user's inbox, under the bot's post with this number.
    Reply(u64),
    /// In the user's inbox: an automation's report, as the post with this number.
    Report(u64),
}

/// The one quiet row of the work of a turn, or of several that went on with one
/// another, that answered somewhere else than in the chat.
pub struct ElsewhereTurn {
    pub about: Elsewhere,
    pub range: Range<usize>,
    pub live: bool,
}

fn elsewhere(item: &Item) -> Option<(Elsewhere, Option<usize>)> {
    let Item::User { origin, .. } = item else { return None };
    match *origin {
        Origin::ReviewComment { review, folded } => Some((Elsewhere::PullRequest(review), folded)),
        Origin::InboxReply { post, folded, .. } => Some((Elsewhere::Reply(post), folded)),
        // Until it's reported, an automation's turn shows as any other does.
        Origin::Automation { post: Some(post), folded: Some(folded), .. } => {
            Some((Elsewhere::Report(post), Some(folded)))
        }
        _ => None,
    }
}

/// A stored count marks the exact boundary. Without one (live, or cut
/// short by a restart), a later message, failure or new session ends the row.
fn fold_end(items: &[Item], start: usize, folded: Option<usize>) -> usize {
    folded.map_or_else(
        || {
            items[start + 1..]
                .iter()
                .position(|item| {
                    matches!(
                        item,
                        Item::User { .. } | Item::FreshSession { .. } | Item::Notice { .. } | Item::Error { .. }
                    )
                })
                .map_or(items.len(), |next| start + 1 + next)
        },
        |folded| start.saturating_add(folded).min(items.len()),
    )
}

fn saved_turn(items: &[Item], index: usize) -> Option<ElsewhereTurn> {
    let (start, (about, folded)) = items
        .get(..=index)?
        .iter()
        .enumerate()
        .rev()
        .take_while(|(_, item)| !from_operator(item))
        .find_map(|(start, item)| elsewhere(item).map(|turn| (start, turn)))?;
    let end = fold_end(items, start, folded);
    (index < end).then_some(ElsewhereTurn { about, range: start..end, live: false })
}

/// `turn` with those right before and after it in the same conversation of the
/// inbox, such as one a usage limit cut short and the one that went on with it.
/// `running` is where the running turn begins.
fn joined(items: &[Item], mut turn: ElsewhereTurn, running: Option<usize>) -> ElsewhereTurn {
    if !matches!(turn.about, Elsewhere::Reply(_)) {
        return turn;
    }
    let work = |item: &Item| !matches!(item, Item::Error { .. });
    while let Some(next) = items[turn.range.end..].iter().position(work).map(|at| turn.range.end + at)
        && let Some((about, folded)) = elsewhere(&items[next])
        && about == turn.about
    {
        turn.range.end = fold_end(items, next, folded);
        turn.live = folded.is_none() && running == Some(next) && turn.range.end == items.len();
    }
    while let Some(before) = items[..turn.range.start].iter().rposition(work)
        && let Some(earlier) = saved_turn(items, before)
        && earlier.about == turn.about
    {
        turn.range.start = earlier.range.start;
    }
    turn
}

/// `items` said to whoever reads the chat, with their places: without the turns that
/// answered somewhere else.
fn in_chat(items: &[Item]) -> impl DoubleEndedIterator<Item = (usize, &Item)> {
    let mut until = 0;
    let shown: Vec<_> = items
        .iter()
        .enumerate()
        .filter(|&(at, item)| {
            if let Some((_, folded)) = elsewhere(item) {
                until = until.max(fold_end(items, at, folded));
            }
            at >= until
        })
        .collect();
    shown.into_iter()
}

/// Whom the turn that ends `items` answers, when it was cut short and that isn't
/// the chat: what has it go on is for them too. None once it ended by itself, or
/// a message of the operator's joined it.
pub fn cut_off_addressee(items: &[Item]) -> Option<Addressee> {
    items.iter().rev().find_map(|item| match item {
        Item::User { origin, .. } => Some(origin.addressee()),
        Item::Agent { ends_turn: true, .. } | Item::FreshSession { .. } => Some(None),
        _ => None,
    })?
}

/// Whether the item is a message the operator wrote (typed, or a review
/// answer). A comment answered on a pull request, or a reply in the inbox, does not break the run.
fn from_operator(item: &Item) -> bool {
    matches!(item, Item::User { origin, .. } if origin.is_user())
}

/// Where the run of a bot's replies the operator hasn't answered starts and
/// ends around `index`: after the operator message before it, up to the next.
pub fn unanswered_run(items: &[Item], index: usize) -> Option<Range<usize>> {
    if items.get(index).is_none_or(from_operator) {
        return None;
    }
    let start = items[..index].iter().rposition(from_operator).map_or(0, |at| at + 1);
    let end = items[index..].iter().position(from_operator).map_or(items.len(), |at| index + at);
    Some(start..end)
}

/// The word a bot ends a turn with when the user has nothing to read in it.
pub const NO_REPLY: &str = "NO_REPLY";

/// Whether `text` is only [`NO_REPLY`].
pub fn is_no_reply(text: &str) -> bool {
    text.trim() == NO_REPLY
}

/// What `item` says, if it's words of the agent's.
fn words(item: &Item) -> Option<&str> {
    match item {
        Item::Agent { text, .. } if !text.trim().is_empty() => Some(text),
        _ => None,
    }
}

/// What a turn came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnEnding {
    /// Its last words but [`NO_REPLY`]; none when it said nothing.
    pub reply: Option<String>,
    /// Whether a message of the operator's started or joined it.
    pub to_operator: bool,
}

/// Whether a finished turn of these items left nothing to read: its last words
/// are [`NO_REPLY`], or it has none.
pub fn ends_silently(turn: &[Item]) -> bool {
    let folded = turn.first().and_then(elsewhere).and_then(|(_, folded)| folded).unwrap_or(0);
    turn.get(folded..).unwrap_or_default().iter().rev().find_map(words).is_none_or(is_no_reply)
}

/// Whether a turn ended with the words at `index` and went through: one cut
/// short by an error, such as a usage limit's, has that after its last work.
fn finishes_turn(items: &[Item], index: usize) -> bool {
    let work = |item: &&Item| matches!(item, Item::Tool(_) | Item::Thinking { .. });
    matches!(items[index], Item::Agent { ends_turn: true, .. })
        && !matches!(items[index + 1..].iter().find(|item| !work(item)), Some(Item::Error { .. }))
}

/// Whether the agent has said anything to the operator since their last
/// message: any words but [`NO_REPLY`], on the way or at the end of a turn.
pub fn answered_operator(items: &[Item]) -> bool {
    let since = items.iter().rposition(from_operator).map_or(0, |at| at + 1);
    in_chat(&items[since..]).filter_map(|(_, item)| words(item)).any(|text| !is_no_reply(text))
}

/// Whether the operator's last message still waits for an answer: no turn has
/// gone through since that said anything. One they stopped owes none.
pub fn owes_answer(items: &[Item]) -> bool {
    let Some(asked) = items.iter().rposition(from_operator) else { return false };
    if items[asked..].iter().any(|item| matches!(item, Item::Notice { .. })) {
        return false;
    }
    let finished =
        in_chat(items).rev().map(|(at, _)| at).take_while(|&at| at > asked).find(|&at| finishes_turn(items, at));
    finished.is_none_or(|at| !answered_operator(&items[asked..=at]))
}

/// Whether the item at `index` is in a turn that ended with [`NO_REPLY`] and
/// that no message of the operator's started or joined: none of its words is
/// a reply. The operator is always answered, so what came before the word in
/// their turn still is.
pub fn in_silent_turn(items: &[Item], index: usize) -> bool {
    let between = |item: &Item| {
        matches!(item, Item::User { .. } | Item::Notice { .. } | Item::Error { .. } | Item::FreshSession { .. })
    };
    let last = |item: &Item| matches!(item, Item::Agent { ends_turn: true, .. });
    let start = items[..index].iter().rposition(|item| between(item) || last(item)).map_or(0, |at| at + 1);
    let end = items[index..]
        .iter()
        .position(|item| between(item) || last(item))
        .map_or(items.len(), |at| index + at + usize::from(last(&items[index + at])));
    items[start..end.max(start)].iter().rev().find_map(words).is_some_and(is_no_reply)
        && !items[..start].iter().rev().take_while(|item| matches!(item, Item::User { .. })).any(from_operator)
}

/// The parts of one run (no operator message in `items`) that each end in a
/// reply: the agent's last words before the next message that isn't the
/// operator's or before its session gives way to a fresh one, or before the
/// end once the turn is over. Words in the middle
/// of a turn aren't replies, and a turn still running (`busy`) has none yet.
/// Nor does a turn that ended with [`NO_REPLY`] ([`in_silent_turn`]).
/// The first reply after an operator's message is its turn's last words, whatever
/// was sent into that turn meanwhile; where threads from before turns' ends were
/// kept don't say which those are, any message ends it too.
/// A segment starts after the previous one's reply.
pub fn reply_segments(items: &[Item], busy: bool) -> Vec<Range<usize>> {
    segments_in(items, 0..items.len(), busy)
}

/// [`reply_segments`] of `run`, as ranges of `items`.
fn segments_in(items: &[Item], run: Range<usize>, busy: bool) -> Vec<Range<usize>> {
    let mut segments = Vec::new();
    let (mut start, mut reply) = (run.start, None);
    let mut answering = run.start > 0 && from_operator(&items[run.start - 1]);
    let last_end = run.clone().rev().find(|&at| finishes_turn(items, at));
    for at in run {
        if at < start {
            continue;
        }
        match &items[at] {
            Item::User { .. } | Item::FreshSession { .. } => {
                // The turn that answers goes on: these were words on the way.
                let goes_on = answering && last_end.is_some_and(|end| end > at);
                if goes_on && elsewhere(&items[at]).is_none() {
                    continue;
                }
                if let Some(end) = reply.take() {
                    answering = false;
                    segments.push(start..end + 1);
                    start = end + 1;
                }
                if let Some((_, folded)) = elsewhere(&items[at]) {
                    start = fold_end(items, at, folded);
                }
            }
            item if words(item).is_some_and(|text| !is_no_reply(text)) && !in_silent_turn(items, at) => {
                reply = Some(at);
            }
            _ => {}
        }
        if reply.is_some() && finishes_turn(items, at) {
            answering = false;
        }
    }
    if let Some(end) = reply.filter(|_| !busy) {
        segments.push(start..end + 1);
    }
    segments
}

/// The segments of `run` ([`unanswered_run`]) that replace each other, as
/// ranges of `items`: its replies ([`reply_segments`]) except the first one
/// after an operator's message, which answers it and stays.
pub fn updates_in(items: &[Item], run: Range<usize>, busy: bool) -> Vec<Range<usize>> {
    let answered = run.start > 0 && from_operator(&items[run.start - 1]);
    segments_in(items, run, busy).into_iter().skip(usize::from(answered)).collect()
}

/// The bot's last update, with when it came, if the operator hasn't written
/// since; `None` when they have, or when all it said since is its answer to
/// them.
pub fn unanswered_reply(items: &[Item]) -> Option<(&str, Option<i64>)> {
    let start = items.iter().rposition(from_operator).map_or(0, |at| at + 1);
    let last = updates_in(items, start..items.len(), false).pop()?;
    items[last].iter().rev().find_map(|item| match item {
        Item::Agent { text, at, .. } if !text.trim().is_empty() => Some((text.as_str(), *at)),
        _ => None,
    })
}

/// When the bot answered the operator's last message, if that answer is all it
/// has said since; `None` otherwise.
pub fn answer_alone(items: &[Item]) -> Option<Option<i64>> {
    let start = items.iter().rposition(from_operator)? + 1;
    let [answer] = segments_in(items, start..items.len(), false).try_into().ok()?;
    match &items[answer.end - 1] {
        Item::Agent { at, .. } => Some(*at),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_comes_to_its_own_last_words_and_says_whether_they_were_asked_for() {
        let mut chat = Transcript::default();
        assert_eq!(chat.turn_ending(), TurnEnding::default());
        chat.push_user("Which color?".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(Event::TextDelta("Blue".into()));
        assert_eq!(chat.turn_ending(), TurnEnding { reply: Some("Blue".into()), to_operator: true });
        chat.apply(Event::TurnFinished { error: None });
        // The next says nothing of its own.
        chat.push_user("Tick".into(), Vec::new(), Vec::new(), Origin::App, Vec::new());
        assert_eq!(chat.turn_ending(), TurnEnding::default());
        chat.apply(Event::TextDelta(NO_REPLY.into()));
        assert_eq!(chat.turn_ending(), TurnEnding::default());
    }

    #[test]
    fn labels_tokens_and_percentages() {
        assert_eq!(tokens_label(950), "950");
        assert_eq!(tokens_label(26_000), "26k");
        assert_eq!(tokens_label(386_912), "386.9k");
        assert_eq!(tokens_label(1_000_000), "1M");
        assert_eq!(percent_label(580_000, 1_000_000), "58%");
        assert_eq!(percent_label(351_000, 1_000_000), "35.1%");
        assert_eq!(percent_label(212, 1_000_000), "0%");
        assert_eq!(percent_label(1, 0), "0%");
    }

    #[test]
    fn pasted_file_uris_become_paths() {
        assert_eq!(
            pasted_paths("file:///home/me/My%20Notes.md\r\nfile://localhost/tmp/a.png\n"),
            Some(vec![PathBuf::from("/home/me/My Notes.md"), PathBuf::from("/tmp/a.png")])
        );
        assert_eq!(pasted_paths("copy\nfile:///tmp/a"), None);
        assert_eq!(pasted_paths("file://server/share/a"), None);
        assert_eq!(pasted_paths("   "), None);
    }

    fn request(tool_call_id: Option<&str>) -> PermissionRequest {
        PermissionRequest {
            id: "req".into(),
            tool_call_id: tool_call_id.map(str::to_owned),
            tool: "Bash".into(),
            kind: ToolKind::Run,
            summary: "ls".into(),
            input: "{}".into(),
            always: None,
            prompt: None,
        }
    }

    #[test]
    fn tools_saved_before_their_input_was_kept_still_load() {
        let saved =
            r#"{"type":"tool","id":"t","name":"Bash","kind":"run","summary":"ls","status":"done","output":"a"}"#;
        let Item::Tool(tool) = serde_json::from_str::<Item>(saved).unwrap() else { panic!() };
        assert_eq!((tool.label(), tool.input.as_str(), tool.server.as_deref()), ("Bash", "", None));
    }

    #[test]
    fn thinking_is_timed_and_ends_with_what_comes_next() {
        let mut chat = Transcript::default();
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert_eq!(chat.apply(Event::ThinkingStarted), Some(1));
        assert_eq!(chat.apply(Event::ThinkingDelta("Let me see".into())), Some(1));
        assert_eq!(chat.activity(), Some(Activity::Thinking));
        assert_eq!(chat.apply(Event::TextStarted), Some(1));
        chat.apply(Event::TextDelta("Hello".into()));
        assert!(matches!(&chat.items[1], Item::Thinking { text, seconds: Some(_) } if text == "Let me see"));
        assert!(matches!(&chat.items[2], Item::Agent { text, .. } if text == "Hello"));
        chat.apply(Event::Compacted(crate::Compaction { manual: true, tokens_before: Some(9), tokens_after: Some(2) }));
        assert!(matches!(
            chat.items[3],
            Item::Compacted { manual: true, tokens_before: Some(9), tokens_after: Some(2) }
        ));
    }

    #[test]
    fn a_subagents_calls_go_under_the_call_that_started_it() {
        let mut chat = Transcript::default();
        chat.push_user("count".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        let call = |id: &str, name: &str| crate::ToolCall {
            id: id.into(),
            name: name.into(),
            label: name.into(),
            server: None,
            kind: ToolKind::Delegate,
            summary: String::new(),
            input: "{}".into(),
        };
        let under = |event: Event| Event::Subagent { tool_call_id: "task".into(), event: Box::new(event) };
        chat.apply(Event::ToolCall(call("task", "Agent")));
        chat.apply(Event::SubagentStarted {
            tool_call_id: "task".into(),
            subagent: Some("general-purpose".into()),
            description: "Count lines".into(),
        });
        assert_eq!(chat.apply(under(Event::ToolCall(call("inner", "Bash")))), Some(1));
        chat.apply(Event::SubagentProgress { tool_call_id: "task".into(), description: "Counting".into() });
        assert_eq!(
            chat.apply(under(Event::ToolResult { id: "inner".into(), output: "2".into(), is_error: false })),
            Some(1)
        );
        chat.apply(Event::SubagentFinished { tool_call_id: "task".into(), error: None });
        assert_eq!(chat.items.len(), 2, "the subagent's call isn't a card of its own");
        let Item::Tool(task) = &chat.items[1] else { panic!() };
        let run = task.subagent.as_ref().unwrap();
        assert_eq!(
            (run.kind.as_deref(), run.description.as_str(), run.progress.as_deref()),
            (Some("general-purpose"), "Count lines", Some("Counting"))
        );
        assert_eq!((run.calls.len(), run.calls[0].status.clone(), run.finished), (1, ToolStatus::Done, true));
        // Saved and read back as it was.
        let saved = serde_json::to_string(&chat.items[1]).unwrap();
        assert_eq!(serde_json::from_str::<Item>(&saved).unwrap(), chat.items[1]);
    }

    fn tool_call() -> Event {
        Event::ToolCall(crate::ToolCall {
            id: "t1".into(),
            name: "Bash".into(),
            label: "Bash".into(),
            server: None,
            kind: ToolKind::Run,
            summary: "ls".into(),
            input: r#"{"command":"ls"}"#.into(),
        })
    }

    /// A call of `kind` with the id `id`, which runs `summary`.
    fn call_of(id: &str, kind: ToolKind, summary: &str) -> Event {
        let (name, input) = (String::from("Tool"), "{}".into());
        let label = name.clone();
        Event::ToolCall(crate::ToolCall {
            id: id.into(),
            name,
            label,
            server: None,
            kind,
            summary: summary.into(),
            input,
        })
    }

    fn running(chat: &Transcript) -> Vec<String> {
        chat.running_commands().into_iter().map(|running| running.command).collect()
    }

    #[test]
    fn lists_the_commands_the_turn_waits_on() {
        let mut chat = Transcript::default();
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert_eq!(running(&chat), [""; 0]);
        chat.apply(call_of("a", ToolKind::Run, "make check\nmake build"));
        chat.apply(call_of("r", ToolKind::Read, "README.md"));
        chat.apply(call_of("e", ToolKind::Edit, "README.md"));
        chat.apply(call_of("b", ToolKind::Run, "sleep 5"));
        let began = chat.running_commands()[0].since;
        assert!(now().unwrap() - began < 60, "{began}");
        assert_eq!(running(&chat), ["make check", "sleep 5"]);
        // Two at once end each on its own.
        chat.apply(Event::ToolResult { id: "a".into(), output: String::new(), is_error: false });
        assert_eq!(running(&chat), ["sleep 5"]);
        chat.apply(Event::ToolResult { id: "b".into(), output: String::new(), is_error: true });
        assert_eq!(running(&chat), [""; 0]);
    }

    #[test]
    fn a_command_waiting_to_be_allowed_isnt_running() {
        let mut chat = Transcript::default();
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(tool_call());
        chat.apply(Event::PermissionRequest(PermissionRequest {
            id: "p".into(),
            tool: "Bash".into(),
            tool_call_id: Some("t1".into()),
            kind: ToolKind::Run,
            summary: "ls".into(),
            input: "{}".into(),
            always: None,
            prompt: None,
        }));
        assert_eq!(running(&chat), [""; 0]);
    }

    #[test]
    fn no_command_runs_once_the_turn_is_over() {
        let ends: [fn(&mut Transcript); 4] = [
            |chat| _ = chat.apply(Event::TurnFinished { error: None }),
            |chat| _ = chat.apply(Event::Exited { error: None }),
            |chat| _ = chat.stopped(),
            |chat| *chat = Transcript::restore(chat.items.clone()),
        ];
        for end in ends {
            let mut chat = Transcript::default();
            chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
            chat.apply(tool_call());
            assert_eq!(running(&chat), ["ls"]);
            end(&mut chat);
            assert_eq!(running(&chat), [""; 0]);
            // Nor in the next turn.
            chat.push_user("go on".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
            assert_eq!(running(&chat), [""; 0]);
        }
    }

    #[test]
    fn a_stopped_turn_ends_with_a_notice() {
        let mut chat = Transcript::default();
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(tool_call());
        let notice = chat.stopped();
        assert!(!chat.busy);
        assert_eq!(chat.items[notice], Item::Notice { text: "Stopped".into() });
        assert!(matches!(&chat.items[1], Item::Tool(tool) if tool.status == ToolStatus::Interrupted));
        assert_eq!(chat.activity(), None);
    }

    #[test]
    fn restored_and_exited_turns_interrupt_running_tools() {
        let mut chat = Transcript::default();
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(tool_call());
        let restored = Transcript::restore(chat.items.clone());
        assert!(!restored.busy);
        assert!(matches!(&restored.items[1], Item::Tool(tool) if tool.status == ToolStatus::Interrupted));
        chat.apply(Event::Exited { error: None });
        assert!(matches!(&chat.items[1], Item::Tool(tool) if tool.status == ToolStatus::Interrupted));
    }

    #[test]
    fn keeps_the_model_effort_and_context() {
        let mut chat = Transcript::default();
        let opus = ModelOption {
            id: "opus".into(),
            model: Some("claude-opus-5-5".into()),
            name: "Opus 5.5".into(),
            efforts: vec![],
            detail: None,
        };
        chat.apply(Event::Models(vec![opus.clone()]));
        chat.apply(Event::Started { id: "s".into(), model: Some("claude-opus-5-5".into()), folder: None });
        assert_eq!(chat.current_model(), Some(&opus));
        chat.apply(Event::Settings { model: None, effort: Some("high".into()) });
        assert_eq!((chat.model.as_deref(), chat.effort.as_deref()), (Some("claude-opus-5-5"), Some("high")));
        chat.apply(Event::Settings { model: Some("claude-sonnet-5-5".into()), effort: None });
        assert_eq!(chat.current_model(), None);
        assert_eq!(chat.effort.as_deref(), Some("high"));
        assert_eq!(chat.items, []);
    }

    #[test]
    fn follows_what_the_agent_is_doing() {
        let mut chat = Transcript::default();
        assert_eq!(chat.activity(), None);
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert_eq!(chat.activity(), Some(Activity::Starting));
        chat.apply(tool_call());
        assert_eq!(chat.activity(), Some(Activity::Tool(ToolKind::Run)));
        chat.apply(Event::PermissionRequest(request(Some("t1"))));
        assert_eq!(chat.activity(), Some(Activity::Waiting));
        chat.answer(1, &Reply::Permission(true));
        chat.apply(Event::ToolResult { id: "t1".into(), output: String::new(), is_error: false });
        assert_eq!(chat.activity(), Some(Activity::Thinking));
        chat.apply(Event::TextStarted);
        chat.apply(Event::TextDelta("Done".into()));
        assert_eq!(chat.activity(), Some(Activity::Writing));
        chat.apply(Event::TurnFinished { error: None });
        assert_eq!(chat.activity(), None);
    }

    #[test]
    fn a_window_of_the_newest_items_grows_earlier_ones_in_front() {
        let agent = |text: &str| Item::Agent { text: text.into(), at: None, ends_turn: false };
        let mut transcript = Transcript::restore_from(3, vec![agent("d"), agent("e")]);
        assert_eq!((transcript.len(), transcript.offset), (5, 3));
        transcript.prepend(vec![agent("b"), agent("c")]);
        assert_eq!((transcript.offset, transcript.items[0].clone()), (1, agent("b")));
        // Earlier items mean the agent has replied: a new message can't start over.
        transcript.push_user("more".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert!(matches!(transcript.items.last(), Some(Item::User { rewind: None, .. })));
    }

    #[test]
    fn takes_a_message_back_to_the_agents_reply_before_it() {
        let mut chat = Transcript::default();
        chat.push_user("first".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(Event::Started { id: "s1".into(), model: None, folder: None });
        chat.apply(Event::TextStarted);
        chat.apply(Event::TextDelta("OK".into()));
        chat.apply(Event::Checkpoint { id: "a1".into() });
        chat.apply(Event::TurnFinished { error: None });
        chat.push_user("second".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(Event::Checkpoint { id: "a2".into() });
        assert_eq!(chat.rewind(2), Some(Rewind::After("a1".into())));
        assert_eq!(chat.items.len(), 2);
        assert_eq!(chat.checkpoint.as_deref(), Some("a1"));
        // The first message goes back to the start, without a session.
        assert_eq!(chat.rewind(0), Some(Rewind::Start));
        assert!(chat.items.is_empty() && chat.session_id.is_none() && chat.checkpoint.is_none());
        // Not to a message that isn't the user's.
        let mut chat = Transcript::restore(vec![Item::Agent { text: "hi".into(), at: None, ends_turn: false }]);
        assert_eq!(chat.rewind(0), None);
    }

    #[test]
    fn a_message_from_before_a_fresh_session_stays() {
        let mut chat = Transcript::default();
        chat.push_user("first".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(Event::TextDelta("OK".into()));
        chat.apply(Event::TurnFinished { error: None });
        assert_eq!(chat.last_reply(), Some("OK"));
        assert!(!chat.began_with_handoff());
        chat.items.push(Item::FreshSession {
            bot: "Hubie".into(),
            handoff: Some("Carry on.".into()),
            at: None,
            continued: None,
        });
        assert!(chat.began_with_handoff());
        // The fresh session never saw it: there's nowhere to go back to.
        assert_eq!(chat.rewind(0), None);
        assert_eq!(chat.items.len(), 3);
        // A session that started from memory alone didn't begin with a handoff.
        chat.items.push(Item::FreshSession { bot: String::new(), handoff: None, at: None, continued: None });
        assert!(!chat.began_with_handoff());
        // Saved with only what it has.
        assert_eq!(serde_json::to_string(&chat.items[3]).unwrap(), r#"{"type":"fresh_session"}"#);
        let saved = r#"{"type":"fresh_session","bot":"Hubie","handoff":"Carry on."}"#;
        assert_eq!(serde_json::to_string(&chat.items[2]).unwrap(), saved);
        assert_eq!(serde_json::from_str::<Item>(saved).unwrap(), chat.items[2]);
        // Another agent taking the thread over marks it the same way, saying who and why.
        let continued = Continued {
            with: "Claude Opus 5.5".into(),
            from: "Codex".into(),
            reason: Some("Codex reached its usage limit".into()),
            previous: None,
        };
        assert_eq!(continued.label(), "Continued with Claude Opus 5.5 · Codex reached its usage limit");
        assert_eq!(Continued { reason: None, ..continued.clone() }.label(), "Continued with Claude Opus 5.5");
        let previous = PreviousSession { agent: AgentKind::Codex, session_id: Some("old".into()), model: None };
        let moved = Continued { reason: None, previous: Some(previous), ..continued.clone() };
        assert_eq!(moved.label(), "Continued with Claude Opus 5.5 · ran on Codex before");
        assert!(serde_json::to_string(&moved).unwrap().contains(r#""previous":{"agent":"codex","session_id":"old"}"#));
        chat.session_id = Some("old".into());
        chat.model = Some("gpt".into());
        chat.forget_session();
        assert!(chat.session_id.is_none() && chat.model.is_none() && chat.models.is_empty());
        chat.items.push(Item::FreshSession {
            bot: String::new(),
            handoff: Some("Go on.".into()),
            at: None,
            continued: Some(continued),
        });
        // A bot that moved still starts knowing its own last handoff.
        assert!(!chat.began_with_handoff());
        let saved = serde_json::to_string(&chat.items[4]).unwrap();
        assert!(saved.contains(
            r#""continued":{"with":"Claude Opus 5.5","from":"Codex","reason":"Codex reached its usage limit"}"#
        ));
        assert_eq!(serde_json::from_str::<Item>(&saved).unwrap(), chat.items[4]);
    }

    #[test]
    fn an_agent_that_goes_on_by_itself_is_busy_until_its_turn_ends() {
        let mut chat = Transcript::default();
        chat.push_user("check it".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(Event::BackgroundWork { running: 1 });
        chat.apply(Event::TurnFinished { error: None });
        assert!(!chat.busy);
        // What it left running ended: it takes up its work again, with no message.
        chat.apply(Event::BackgroundWork { running: 0 });
        assert!(!chat.busy, "nothing from the agent yet");
        chat.apply(Event::TextStarted);
        chat.apply(Event::TextDelta("The check passed".into()));
        assert!(chat.busy);
        chat.apply(Event::TurnFinished { error: None });
        assert!(!chat.busy);
        // A subagent's progress alone isn't the agent at work.
        chat.apply(Event::SubagentProgress { tool_call_id: "call".into(), description: "Counting".into() });
        assert!(!chat.busy);
    }

    #[test]
    fn streams_text_into_one_reply_per_block() {
        let mut chat = Transcript::default();
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert!(chat.busy);
        chat.apply(Event::TextStarted);
        chat.apply(Event::TextDelta("Hel".into()));
        assert_eq!(chat.apply(Event::TextDelta("lo".into())), Some(1));
        chat.apply(Event::TextStarted);
        chat.apply(Event::TextDelta("Again".into()));
        chat.apply(Event::TurnFinished { error: None });
        assert!(!chat.busy);
        // The message keeps when it was sent.
        let Some(Item::User { at: Some(at), .. }) = chat.items.first() else { panic!("a message with its time") };
        assert!(*at > 1_700_000_000, "{at}");
        // And the agent's messages when they came, which ends the work before them.
        let replied = |index: usize| match &chat.items[index] {
            Item::Agent { at: Some(replied), .. } => *replied,
            item => panic!("a message with its time, not {item:?}"),
        };
        assert!(replied(1) >= *at && replied(2) >= replied(1));
        assert_eq!(
            chat.items,
            [
                Item::User {
                    text: "hi".into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    rewind: Some(Rewind::Start),
                    origin: Origin::User,
                    cards: Vec::new(),
                    at: Some(*at),
                },
                Item::Agent { text: "Hello".into(), at: Some(replied(1)), ends_turn: false },
                Item::Agent { text: "Again".into(), at: Some(replied(2)), ends_turn: true }
            ]
        );
    }

    #[test]
    fn the_last_message_is_the_users_even_with_updates_sent_along() {
        let mut chat = Transcript::default();
        assert_eq!(chat.last_message_index(), None);
        chat.push_user("hello".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert_eq!(chat.last_message_index(), Some(0));
        chat.push_steered("Updates".into(), Vec::new(), Vec::new(), Origin::Task, Vec::new());
        assert_eq!(chat.last_message_index(), Some(0));
        // Updates that came after the agent replied are not part of the message.
        chat.apply(Event::TextStarted);
        chat.apply(Event::TextDelta("Hi".into()));
        chat.push_steered("Updates".into(), Vec::new(), Vec::new(), Origin::Task, Vec::new());
        assert_eq!(chat.last_message_index(), Some(3));
        chat.push_user("again".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert_eq!(chat.last_message_index(), Some(4));
    }

    #[test]
    fn shows_nothing_for_empty_text_blocks() {
        let mut chat = Transcript::default();
        assert_eq!(chat.apply(Event::TextStarted), None);
        chat.apply(tool_call());
        assert_eq!(chat.items.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn makes_paths_relative_to_the_repo() {
        let folder = std::path::Path::new("/home/me/app");
        assert_eq!(relative_paths("/home/me/app/src/main.rs", folder), "src/main.rs");
        assert_eq!(relative_paths("cat /home/me/app/a /home/me/apple", folder), "cat a /home/me/apple");
    }

    #[test]
    fn asks_permission_on_the_tool_call_and_records_the_answer() {
        for id in [Some("t1"), None] {
            let mut chat = Transcript::default();
            chat.apply(tool_call());
            assert_eq!(chat.apply(Event::PermissionRequest(request(id))), Some(0));
            assert_eq!(chat.answer(0, &Reply::Permission(false)), Some(request(id)));
            assert_eq!(chat.answer(0, &Reply::Permission(false)), None);
            chat.apply(Event::ToolResult { id: "t1".into(), output: "denied".into(), is_error: true });
            let Item::Tool(tool) = &chat.items[0] else { panic!() };
            assert_eq!(tool.status, ToolStatus::Denied);
            assert_eq!(tool.output.as_deref(), Some("denied"));
            assert_eq!(tool.asked, None);
        }
    }

    #[test]
    fn questions_stay_on_record_with_their_answers() {
        let question = Question {
            question: "Which color?".into(),
            header: "Color".into(),
            options: vec![crate::Choice { label: "Red".into(), description: String::new() }],
            multiple: false,
        };
        let asking = PermissionRequest {
            tool: "AskUserQuestion".into(),
            prompt: Some(Prompt::Questions { questions: vec![question.clone()] }),
            ..request(Some("t1"))
        };
        let asked = |reply: &Reply| {
            let mut chat = Transcript::default();
            chat.apply(tool_call());
            chat.apply(Event::PermissionRequest(asking.clone()));
            chat.answer(0, reply);
            let Item::Tool(tool) = &chat.items[0] else { panic!() };
            tool.asked.clone()
        };
        let teal = vec![Answer::typed("Teal")];
        assert_eq!(
            asked(&Reply::Prompt(PromptAnswer::Answers(teal.clone()))),
            Some(Asked { questions: vec![question.clone()], answers: Some(teal) })
        );
        // Skipped, or cut short by the turn's end: the questions alone.
        assert_eq!(asked(&Reply::Permission(false)), Some(Asked { questions: vec![question.clone()], answers: None }));
        let mut chat = Transcript::default();
        chat.apply(tool_call());
        chat.apply(Event::PermissionRequest(asking));
        chat.interrupt(false);
        let Item::Tool(tool) = &chat.items[0] else { panic!() };
        assert_eq!(tool.asked, Some(Asked { questions: vec![question], answers: None }));
    }

    #[test]
    fn questions_held_through_a_restart_wait_for_the_user_and_are_decided_for_the_resume() {
        let question = Question {
            question: "Which color?".into(),
            header: "Color".into(),
            options: vec![crate::Choice { label: "Red".into(), description: String::new() }],
            multiple: false,
        };
        let asking = PermissionRequest {
            id: "ask".into(),
            tool: "AskUserQuestion".into(),
            prompt: Some(Prompt::Questions { questions: vec![question.clone()] }),
            ..request(Some("t1"))
        };
        let mut chat = Transcript::default();
        chat.apply(tool_call());
        chat.apply(Event::PermissionRequest(asking));
        chat.apply(Event::PermissionRequest(request(Some("t2"))));
        let saved = chat.items.clone();
        let statuses = |items: &[Item]| {
            items
                .iter()
                .filter_map(|item| match item {
                    Item::Tool(tool) => Some(tool.status.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // Not held: both are cut short.
        let plain = Transcript::restore_holding(0, saved.clone(), false);
        assert_eq!(statuses(&plain.items), [ToolStatus::Interrupted, ToolStatus::Interrupted]);
        // Held: the question waits, and no live request does; the approval is cut short.
        let mut held = Transcript::restore_holding(0, saved, true);
        assert!(matches!(statuses(&held.items)[0], ToolStatus::Held(_)));
        assert_eq!(statuses(&held.items)[1], ToolStatus::Interrupted);
        assert_eq!((held.requests().count(), held.asking("ask").is_none()), (0, true));
        assert!(held.holds_questions() && held.held_at("ask").is_some());
        // It stays held through another restart.
        let again = Transcript::restore_holding(0, held.items.clone(), true);
        assert!(again.holds_questions());
        // The live path can't answer it; decided, nothing waits, and the decision is taken once.
        assert_eq!(held.answer(0, &Reply::Permission(true)), None);
        let teal = vec![Answer::typed("Teal")];
        assert!(held.decide_held(0, &Reply::Prompt(PromptAnswer::Answers(teal.clone()))).is_some());
        assert!(!held.holds_questions());
        assert!(held.decide_held(0, &Reply::Permission(false)).is_none());
        assert_eq!(held.take_held_decisions(), [Asked { questions: vec![question.clone()], answers: Some(teal) }]);
        assert_eq!(statuses(&held.items)[0], ToolStatus::Done);
        // Skipped: denied. Given up: cut short, unanswered.
        let mut skipped = Transcript::restore_holding(0, again.items.clone(), true);
        skipped.decide_held(0, &Reply::Permission(false));
        skipped.take_held_decisions();
        assert_eq!(statuses(&skipped.items)[0], ToolStatus::Denied);
        let mut dropped = again;
        dropped.drop_held();
        assert_eq!(statuses(&dropped.items)[0], ToolStatus::Interrupted);
        let Item::Tool(tool) = &dropped.items[0] else { panic!() };
        assert_eq!(tool.asked, Some(Asked { questions: vec![question], answers: None }));
    }

    #[test]
    fn shows_permission_requests_without_a_tool_call() {
        let mut chat = Transcript::default();
        assert_eq!(chat.apply(Event::PermissionRequest(request(Some("t9")))), Some(0));
        assert!(matches!(&chat.items[0], Item::Tool(tool) if matches!(tool.status, ToolStatus::Asking(_))));
    }

    #[test]
    fn ends_with_the_reason_the_agent_stopped() {
        let mut chat = Transcript::default();
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(Event::Exited { error: Some("Not logged in".into()) });
        assert!(!chat.busy);
        assert_eq!(chat.items.last(), Some(&Item::Error { text: "Not logged in".into(), hint: None, detail: None }));
    }

    #[test]
    fn a_bots_unanswered_replies_split_into_segments_until_the_operator_writes() {
        let user = |origin| Item::User {
            text: String::new(),
            attachments: Vec::new(),
            images: Vec::new(),
            rewind: None,
            origin,
            cards: Vec::new(),
            at: None,
        };
        let agent = |text: &str| Item::Agent { text: text.into(), at: Some(5), ends_turn: false };
        let items = vec![
            user(Origin::User),                // 0
            agent("hi"),                       // 1
            user(Origin::App),                 // 2
            agent("thinking aloud"),           // 3: not a reply, the turn goes on
            Item::Notice { text: "n".into() }, // 4
            agent("nothing to do"),            // 5
            user(Origin::Quiet),               // 6: doesn't reset the run
            user(Origin::App),                 // 7
            agent("still nothing"),            // 8
            user(Origin::App),                 // 9
        ];
        // The reply at 1 answers the operator, so it isn't among the updates.
        assert_eq!(updates_in(&items, 1..10, false), vec![2..6, 6..9]);
        // The turn from 9 is still running: it has no reply yet.
        assert_eq!(updates_in(&items, 1..10, true), vec![2..6, 6..9]);
        // Without an operator's message before them, all of them are.
        assert_eq!(updates_in(&items[1..], 0..9, false), vec![0..1, 1..5, 5..8]);
        assert_eq!(unanswered_reply(&items), Some(("still nothing", Some(5))));
        let mut more = items.clone();
        more.push(user(Origin::User));
        assert_eq!(updates_in(&more, 11..11, false), Vec::<Range<usize>>::new());
        assert_eq!(unanswered_reply(&more), None);
        assert_eq!(unanswered_reply(&items[..2]), None);
        assert_eq!(unanswered_run(&items, 4), Some(1..10));
        assert_eq!(unanswered_run(&more, 4), Some(1..10));
        assert_eq!(unanswered_run(&more, 10), None);
        // A running turn's own words aren't a reply.
        let running = vec![user(Origin::App), agent("working on it")];
        assert_eq!(updates_in(&running, 0..2, true), Vec::<Range<usize>>::new());
        // A fresh session's first turn has no message in the chat: its reply is one of its own.
        let fresh = Item::FreshSession { bot: "Ada".into(), handoff: Some("Go on".into()), at: None, continued: None };
        let handed_over = vec![user(Origin::App), agent("two reviews wait"), fresh, agent("three reviews wait")];
        assert_eq!(updates_in(&handed_over, 0..4, false), vec![0..2, 2..4]);
        assert_eq!(unanswered_reply(&handed_over[..3]), Some(("two reviews wait", Some(5))));
    }

    /// A chat where the user asked something and the agent called a tool after a word on the way.
    fn asked() -> Transcript {
        let mut chat = Transcript::default();
        chat.push_user("Does it pass?".into(), vec![], vec![], Origin::User, vec![]);
        chat.apply(Event::TextDelta("Running it again.".into()));
        chat.apply(tool_call());
        chat
    }

    /// A turn on a message of the app's, or one of its words sent into the running turn.
    fn told(chat: &mut Transcript, reply: &str) {
        if chat.busy {
            chat.push_steered("Check in".into(), vec![], vec![], Origin::App, vec![]);
        } else {
            chat.push_user("Check in".into(), vec![], vec![], Origin::App, vec![]);
        }
        chat.apply(Event::TextDelta(reply.into()));
        chat.apply(Event::TurnFinished { error: None });
    }

    #[test]
    fn a_notice_mid_turn_leaves_the_turns_last_words_the_answer() {
        let mut chat = asked();
        chat.push_steered("Check in".into(), vec![], vec![], Origin::App, vec![]);
        assert_eq!(updates_in(&chat.items, 1..4, true), vec![]);
        chat.apply(Event::TextDelta("It passes.".into()));
        chat.apply(Event::TurnFinished { error: None });
        assert_eq!(reply_segments(&chat.items[..1], false), vec![]);
        assert_eq!(updates_in(&chat.items, 1..5, false), vec![]);
        assert_eq!((unanswered_reply(&chat.items), answer_alone(&chat.items).is_some()), (None, true));
        // What comes after are updates.
        told(&mut chat, "One review waits.");
        told(&mut chat, "Two reviews wait.");
        assert_eq!(updates_in(&chat.items, 1..9, false), vec![5..7, 7..9]);
        // A pull request comment has a turn and a row of its own.
        chat.push_user("Why?".into(), vec![], vec![], Origin::ReviewComment { review: 5, folded: Some(1) }, vec![]);
        assert_eq!(updates_in(&chat.items, 1..10, true), vec![5..7, 7..9]);
        // Cut short by an error and gone on with, the answer is what the next turn ends with.
        let mut chat = asked();
        chat.apply(Event::TurnFinished { error: Some("Limit".into()) });
        told(&mut chat, "It passes.");
        told(&mut chat, "One review waits.");
        assert_eq!(updates_in(&chat.items, 1..8, false), vec![6..8]);
    }

    #[test]
    fn the_operator_is_owed_an_answer_until_a_turn_that_said_something_goes_through() {
        let mut chat = asked();
        assert!(owes_answer(&chat.items) && answered_operator(&chat.items));
        chat.apply(Event::TurnFinished { error: Some("Limit".into()) });
        assert!(owes_answer(&chat.items));
        told(&mut chat, "It passes.");
        assert!(!owes_answer(&chat.items));
        // An update refused after the answer owes nothing.
        chat.push_user("Check in".into(), vec![], vec![], Origin::App, vec![]);
        chat.apply(Event::TurnFinished { error: Some("Limit".into()) });
        assert!(!owes_answer(&chat.items));

        let mut chat = Transcript::default();
        told(&mut chat, "News.");
        assert!(!owes_answer(&chat.items));
        chat.push_user("hi".into(), vec![], vec![], Origin::User, vec![]);
        chat.apply(Event::TextDelta(NO_REPLY.into()));
        chat.apply(Event::TurnFinished { error: None });
        assert!(owes_answer(&chat.items) && !answered_operator(&chat.items));
        let mut stopped = asked();
        stopped.stopped();
        assert!(!owes_answer(&stopped.items));
    }

    #[test]
    fn a_message_started_over_takes_its_words_and_thoughts_back() {
        let mut chat = asked();
        assert_eq!(chat.apply(Event::Dropped), None);
        chat.apply(Event::ThinkingStarted);
        chat.apply(Event::TextStarted);
        chat.apply(Event::TextDelta("It pas".into()));
        assert_eq!(chat.apply(Event::Dropped), Some(3));
        assert!(chat.busy && chat.items.len() == 3);
        chat.apply(Event::TextDelta("It passes.".into()));
        chat.apply(Event::TurnFinished { error: None });
        assert!(matches!(&chat.items[3..], [Item::Agent { text, .. }] if text == "It passes."));
        // Nothing of an earlier turn's.
        chat.apply(Event::ThinkingStarted);
        assert_eq!(chat.apply(Event::Dropped), Some(4));
    }

    fn review_turn() -> Transcript {
        let mut chat = Transcript::default();
        chat.push_user("Why?".into(), vec![], vec![], Origin::ReviewComment { review: 58, folded: None }, vec![]);
        chat.apply(Event::TextDelta("Checking now.".into()));
        chat.apply(tool_call());
        chat
    }

    #[test]
    fn a_review_comment_folds_from_its_start_and_does_not_replace_the_latest_reply() {
        let mut chat = review_turn();
        chat.items.insert(0, Item::Agent { text: "Earlier update".into(), at: None, ends_turn: true });
        chat.turn = Some(1);
        for index in 1..4 {
            let row = chat.elsewhere_turn_at(index).unwrap();
            assert_eq!((row.about, row.range, row.live), (Elsewhere::PullRequest(58), 1..4, true));
        }
        assert_eq!(unanswered_run(&chat.items, 2), Some(0..4));
        assert_eq!(reply_segments(&chat.items, true).as_slice(), std::slice::from_ref(&(0..1)));
        // It posted on the review; even a chatty sign-off is not a reply.
        chat.apply(Event::TextDelta("I posted it.".into()));
        assert_eq!(chat.settle_review_turn(true, true), Some(1));
        chat.apply(Event::TurnFinished { error: None });
        assert!(ends_silently(&chat.items[1..]));
        assert_eq!(unanswered_reply(&chat.items), Some(("Earlier update", None)));
        // The fold survives reopening; an autonomous turn after it stays outside it.
        let mut saved =
            Transcript::restore(serde_json::from_str(&serde_json::to_string(&chat.items).unwrap()).unwrap());
        saved.apply(Event::TextDelta("Later.".into()));
        let row = saved.elsewhere_turn_at(4).unwrap();
        assert_eq!((row.range, row.live), (1..5, false));
        assert!(saved.elsewhere_turn_at(5).is_none());
    }

    #[test]
    fn a_review_turn_without_a_comment_keeps_its_final_words_except_no_reply() {
        for (text, silent) in [("I couldn't post it.", false), (NO_REPLY, true)] {
            let mut chat = review_turn();
            chat.apply(Event::TextDelta(text.into()));
            chat.settle_review_turn(false, true);
            chat.apply(Event::TurnFinished { error: None });
            assert_eq!(ends_silently(&chat.items), silent);
            assert_eq!(chat.elsewhere_turn_at(3).is_some(), silent);
            assert_eq!(unanswered_reply(&chat.items).map(|(text, _)| text), (!silent).then_some(text));
        }
    }

    #[test]
    fn a_review_turn_is_normal_after_a_chat_message_and_errors_stay_outside_the_fold() {
        let mut chat = review_turn();
        chat.push_steered("One more thing".into(), vec![], vec![], Origin::User, vec![]);
        chat.apply(Event::TextDelta("Here's the answer in chat.".into()));
        let row = chat.elsewhere_turn_at(2).unwrap();
        assert_eq!((row.range, row.live), (0..3, false));
        assert!(chat.elsewhere_turn_at(4).is_none());
        assert_eq!(reply_segments(&chat.items, true), Vec::<Range<usize>>::new());
        chat.settle_review_turn(true, true);
        chat.apply(Event::TurnFinished { error: None });
        assert!(!ends_silently(&chat.items));
        assert_eq!(reply_segments(&chat.items, false).as_slice(), std::slice::from_ref(&(3..5)));

        for stopped in [false, true] {
            let mut chat = review_turn();
            chat.settle_review_turn(false, false);
            let at = if stopped {
                chat.stopped()
            } else {
                chat.apply(Event::TurnFinished { error: Some("Failed".into()) });
                chat.items.len() - 1
            };
            assert!(chat.elsewhere_turn_at(at).is_none());
            assert!(matches!(chat.items[at], Item::Error { .. } | Item::Notice { .. }));
        }
    }

    #[test]
    fn a_running_turn_starts_with_its_message_or_its_first_work() {
        let mut chat = Transcript::default();
        assert_eq!(chat.turn_start(), None);
        chat.push_user("hi".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(Event::TextDelta("Looking.".into()));
        chat.push_steered("also".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert_eq!(chat.turn_start(), Some(0));
        chat.apply(Event::TurnFinished { error: None });
        assert_eq!(chat.turn_start(), None);
        // The agent going on by itself starts a turn with no message.
        chat.apply(Event::TextDelta("The job passed.".into()));
        assert_eq!(chat.turn_start(), Some(3));
        // Places at hand move as earlier items come.
        chat.offset = 2;
        chat.apply(Event::TurnFinished { error: None });
        chat.push_user("again".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        assert_eq!(chat.turn_start(), Some(4));
    }

    #[test]
    fn a_turns_last_message_is_marked_and_stored() {
        let ended = |chat: &Transcript| {
            chat.items.iter().map(|item| matches!(item, Item::Agent { ends_turn: true, .. })).collect::<Vec<_>>()
        };
        let mut chat = Transcript::default();
        chat.push_user("run it".into(), Vec::new(), Vec::new(), Origin::User, Vec::new());
        chat.apply(Event::TextDelta("Started.".into()));
        assert_eq!(chat.apply(Event::TurnFinished { error: None }), Some(1));
        // Going on by itself, even with no new text block, it doesn't write into the ended turn's message.
        chat.apply(Event::TextDelta("It passed.".into()));
        chat.apply(Event::TurnFinished { error: None });
        assert_eq!(ended(&chat), [false, true, true]);
        // A turn with nothing said marks nothing of an earlier one.
        assert_eq!(chat.apply(Event::TurnFinished { error: None }), None);
        let stored = serde_json::to_string(&chat.items[1]).unwrap();
        assert!(stored.contains("\"ends_turn\":true"), "{stored}");
        assert_eq!(serde_json::from_str::<Item>(&stored).unwrap(), chat.items[1]);
        // As saved before it was kept.
        let old: Item = serde_json::from_str(r#"{"type":"agent","text":"Hi"}"#).unwrap();
        assert!(matches!(old, Item::Agent { ends_turn: false, .. }));
        assert!(!serde_json::to_string(&old).unwrap().contains("ends_turn"));
    }

    #[test]
    fn a_turn_that_ends_with_no_reply_has_none() {
        let user = |origin| Item::User {
            text: String::new(),
            attachments: Vec::new(),
            images: Vec::new(),
            rewind: None,
            origin,
            cards: Vec::new(),
            at: None,
        };
        let agent = |text: &str, ends_turn| Item::Agent { text: text.into(), at: Some(5), ends_turn };
        let thought = || Item::Thinking { text: String::new(), seconds: None };
        let start = [user(Origin::User), agent("Done.", true)];
        // After an answer, and after an update, with words on the way.
        let mut items = start.to_vec();
        items.extend([user(Origin::Task), agent("Let me check.", false), thought(), agent(" NO_REPLY\n", true)]);
        assert_eq!(reply_segments(&items, false), std::slice::from_ref(&(0..2)));
        assert_eq!(answer_alone(&items), Some(Some(5)));
        assert_eq!(unanswered_reply(&items), None);
        assert!(in_silent_turn(&items, 3) && !in_silent_turn(&items, 1));
        assert!(ends_silently(&items[3..]) && ends_silently(&[thought()]) && !ends_silently(&items[..2]));
        items.extend([user(Origin::Task), agent("One review waits.", true), user(Origin::App), agent(NO_REPLY, true)]);
        assert_eq!(unanswered_reply(&items), Some(("One review waits.", Some(5))));
        assert_eq!(answer_alone(&items), None);
        // A turn the agent started by itself leaves the answer before it alone.
        let mut itself = start.to_vec();
        itself.extend([thought(), agent("Checking.", false), thought(), agent(NO_REPLY, true)]);
        assert_eq!(reply_segments(&itself, false), std::slice::from_ref(&(0..2)));
        // In the operator's own turn the word is only left out, and their answer stays.
        let mut own = vec![user(Origin::User), user(Origin::Task), agent("Yes.", false), thought()];
        own.push(agent(NO_REPLY, true));
        assert_eq!(reply_segments(&own, false), std::slice::from_ref(&(0..3)));
        // A fresh session's handoff turn can be silent too.
        let fresh = [
            user(Origin::User),
            agent("Done.", true),
            Item::FreshSession { bot: "Keeper".into(), handoff: None, at: None, continued: None },
            agent(NO_REPLY, true),
        ];
        assert_eq!(reply_segments(&fresh, false), std::slice::from_ref(&(0..2)));
    }

    fn inbox(chat: &mut Transcript, post: u64, reply: u32) {
        let origin = Origin::InboxReply { post, reply, folded: None };
        chat.push_user("When?".into(), vec![], vec![], origin, vec![]);
    }

    #[test]
    fn a_reply_in_the_inbox_is_one_row_with_what_went_on_with_it() {
        let mut chat = asked();
        chat.apply(Event::TextDelta("It passes.".into()));
        chat.apply(Event::TurnFinished { error: None });
        inbox(&mut chat, 3, 1);
        chat.apply(tool_call());
        assert_eq!(cut_off_addressee(&chat.items), Some(Addressee::Inbox { post: 3, reply: 1 }));
        // Cut short, and gone on with after it.
        chat.settle_review_turn(false, false);
        chat.apply(Event::TurnFinished { error: Some("Limit".into()) });
        let error = chat.items.len() - 1;
        assert!(chat.elsewhere_turn_at(error).is_none(), "it shows while nothing goes on");
        assert_eq!(cut_off_addressee(&chat.items), Some(Addressee::Inbox { post: 3, reply: 1 }));
        inbox(&mut chat, 3, 1);
        chat.apply(Event::TextDelta("On Friday".into()));
        assert_eq!(chat.final_words().as_deref(), Some("On Friday"));
        let end = chat.items.len();
        for at in 4..end {
            let row = chat.elsewhere_turn_at(at).unwrap();
            assert_eq!((row.about, row.range, row.live), (Elsewhere::Reply(3), 4..end, true), "{at}");
        }
        chat.settle_review_turn(true, true);
        chat.apply(Event::TurnFinished { error: None });
        assert_eq!(cut_off_addressee(&chat.items), None);
        // Another conversation has a row of its own.
        inbox(&mut chat, 4, 1);
        chat.apply(Event::TextDelta("Yes".into()));
        chat.settle_review_turn(true, true);
        chat.apply(Event::TurnFinished { error: None });
        let row = |at| chat.elsewhere_turn_at(at).map(|row| (row.about, row.range, row.live));
        assert_eq!(row(end - 1), Some((Elsewhere::Reply(3), 4..end, false)));
        assert_eq!(row(end), Some((Elsewhere::Reply(4), end..end + 2, false)));
        assert_eq!(row(3), None);
        // None of it is said in the chat.
        assert_eq!(updates_in(&chat.items, 1..chat.items.len(), false), vec![]);
        assert_eq!(chat.last_reply(), None);
    }

    #[test]
    fn words_in_the_inbox_dont_answer_the_chat() {
        let mut chat = asked();
        chat.apply(Event::TurnFinished { error: Some("Limit".into()) });
        chat.items.retain(|item| !matches!(item, Item::Agent { .. }));
        inbox(&mut chat, 3, 1);
        chat.apply(Event::TextDelta("On Friday".into()));
        chat.settle_review_turn(true, true);
        chat.apply(Event::TurnFinished { error: None });
        assert!(owes_answer(&chat.items) && !answered_operator(&chat.items));
        // What the operator says into such a turn brings it back to the chat.
        inbox(&mut chat, 3, 2);
        chat.push_steered("And?".into(), vec![], vec![], Origin::User, vec![]);
        assert_eq!(cut_off_addressee(&chat.items), None);
        chat.apply(Event::TextDelta("It passes.".into()));
        chat.settle_review_turn(true, true);
        chat.apply(Event::TurnFinished { error: None });
        assert!(!owes_answer(&chat.items) && answered_operator(&chat.items));
        assert!(chat.elsewhere_turn_at(chat.items.len() - 1).is_none());
    }

    #[test]
    fn an_automations_turn_folds_once_its_words_are_a_post() {
        let mut chat = Transcript::default();
        let origin = Origin::Automation { automation: 2, after: Some(4), post: None, folded: None };
        chat.push_user("Hours".into(), vec![], vec![], origin, vec![]);
        chat.apply(Event::TextDelta("Counting.".into()));
        chat.apply(tool_call());
        assert_eq!(chat.final_words(), None);
        chat.apply(Event::TextDelta("38 of 40.".into()));
        assert_eq!(chat.final_words().as_deref(), Some("38 of 40."));
        assert!(chat.elsewhere_turn_at(0).is_none());
        assert_eq!(chat.settle_report(5), Some(0));
        chat.apply(Event::TurnFinished { error: None });
        let row = chat.elsewhere_turn_at(3).unwrap();
        assert_eq!((row.about, row.range), (Elsewhere::Report(5), 0..4));
        assert_eq!(unanswered_reply(&chat.items), None);
        // As they're stored.
        let stored = serde_json::to_string(&chat.items[0]).unwrap();
        assert!(
            stored.contains(r#""origin":{"automation":{"automation":2,"after":4,"post":5,"folded":4}}"#),
            "{stored}"
        );
        assert_eq!(serde_json::from_str::<Item>(&stored).unwrap(), chat.items[0]);
    }
}
