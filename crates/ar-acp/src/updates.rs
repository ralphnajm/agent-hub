//! What the agent says as it works: its text and thinking, when it works and
//! when it's idle, what runs in the background, what its context and its
//! requests take. Tool calls are in [`crate::calls`].

use std::collections::{BTreeSet, HashMap, HashSet};

use agent_client_protocol_schema::MaybeUndefined;
use agent_client_protocol_schema::v2::{
    AvailableCommand, AvailableCommandInput, CompactionStatus, CompactionUpdate, ContentBlock, Error, ErrorCode,
    PermissionOption, PermissionOptionKind, PlanEntryStatus, PlanUpdateContent, SessionId, SessionUpdate, StateUpdate,
    StopReason, SubagentUpdate, UsageUpdate,
};
use ar_agents::policy::AllowRule;
use ar_agents::{
    Capabilities, Compaction, ContextUsage, Event, PlanStep, SlashCommand, Source, StepStatus, ToolCall, ToolKind,
    WorkUsage,
};
use serde_json::json;

use crate::calls::{BASH, Calls, Named, first_line, text};
use crate::{CHECKPOINT, error_text, quota};

/// The conversation as it goes.
#[derive(Debug, Default)]
pub struct Conversation {
    working: bool,
    /// The app asked to stop the turn.
    stopped: bool,
    /// The user refused a call in it, at which Codex stops.
    refused: bool,
    /// Whether it goes on by itself when what it left running ends.
    wakes: bool,
    background: usize,
    /// What's being written: Claude Code gives a message and the thought before it the same id.
    writing: Option<Writing>,
    /// Those written since the last tool call, with their text.
    written: Vec<(String, String)>,
    /// The messages that have come, for one that comes whole after its pieces.
    messages: HashSet<String>,
    /// The user's last message the agent took in.
    message: Option<String>,
    /// Whether the last message sent asked to compact the conversation.
    compacts: bool,
    compacted: HashSet<String>,
    context: (Option<u64>, Option<u64>),
    /// What the session has cost so far; unknown for one resumed, whose cost goes on from before.
    cost: Option<f64>,
    models: BTreeSet<String>,
    subagents: HashMap<SessionId, Subagent>,
}

#[derive(Debug, PartialEq, Eq)]
enum Writing {
    Message(String),
    Thought(String),
}

/// A subagent, which works in a session of its own.
#[derive(Debug, Default)]
struct Subagent {
    title: String,
    kind: Option<String>,
    /// The call that started it, once it's known.
    call: Option<String>,
    /// The last message it wrote, by its id: what it answers with.
    said: (String, String),
}

/// How a turn ended: with `error`, by being stopped, or as it should.
pub fn ended(error: Option<&Error>, stopped: bool) -> Vec<Event> {
    let mut events = Vec::new();
    if let Some(error) = error.filter(|error| error.code == ErrorCode::QuotaExceeded) {
        events.push(Event::Usage(quota::from_error(error)));
    }
    let error = error.map(error_text).or_else(|| stopped.then(|| "Interrupted".to_owned()));
    events.push(Event::TurnFinished { error });
    events
}

/// What the session offers to start a message with.
pub fn capabilities(commands: Vec<AvailableCommand>) -> Event {
    let command = |name, description, argument_hint, skill| SlashCommand {
        name,
        description,
        argument_hint,
        skill,
        source: Source::Unknown,
    };
    let commands = commands.into_iter().filter_map(|offered| match offered {
        AvailableCommand::Command(offered) => {
            let hint = match offered.input {
                Some(AvailableCommandInput::Text(input)) => Some(input.hint),
                _ => None,
            };
            Some(command(offered.name, offered.description, hint, false))
        }
        AvailableCommand::Other(offered) if offered.type_ == "skill" => {
            Some(command(offered.name, offered.description, None, true))
        }
        _ => None,
    });
    Event::Capabilities(Capabilities { commands: commands.collect(), subagents: Vec::new() })
}

/// The rule for "Always allow" on a command: the start of it the agent
/// suggests, which it gives only in its option's words: between backticks
/// (Codex), or as Claude Code's rule before the last word (`… and echo hi * commands`).
pub fn command_rule(named: &Named, options: &[PermissionOption]) -> Option<AllowRule> {
    let command = named.input.get("command")?.as_str()?.trim();
    // Only what the command does start with, to never allow more than was read.
    let covers = |rule: &str| {
        let start = rule.strip_suffix(" *").unwrap_or(rule).trim();
        let rest = command.strip_prefix(start).filter(|_| !start.is_empty());
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    };
    let always = options.iter().filter(|option| option.kind == PermissionOptionKind::AllowAlways);
    let suggested = always.into_iter().find_map(|option| {
        if let (Some(start), Some(end)) = (option.name.find('`'), option.name.rfind('`')) {
            return option.name.get(start + 1..end).filter(|rule| covers(rule));
        }
        // The longest of the words before it that is a rule for this command.
        let words = option.name.strip_suffix(" commands")?;
        words.match_indices(' ').map(|(at, _)| &words[at + 1..]).find(|rule| covers(rule))
    })?;
    let suggested = suggested.trim();
    // Claude Code's rule `git status:*` is told as `git status`.
    let start = named.name == BASH && !suggested.ends_with('*') && suggested != command;
    let content = if start { format!("{suggested}:*") } else { suggested.to_owned() };
    Some(AllowRule { tool: named.name.clone(), content: Some(content) })
}

impl Conversation {
    pub fn new(resumed: bool, wakes: bool) -> Self {
        Self { cost: (!resumed).then_some(0.0), wakes, ..Self::default() }
    }

    /// Whether a turn runs.
    pub fn working(&self) -> bool {
        self.working
    }

    /// The app sent the message `text`.
    pub fn sent(&mut self, text: &str) {
        self.compacts = text.trim_start().starts_with("/compact");
    }

    pub fn stopped(&mut self) {
        self.stopped = true;
    }

    pub fn refused(&mut self) {
        self.refused = true;
    }

    /// The events of `update`, of the subagent's session `child` if it isn't the agent's own.
    pub fn follow(&mut self, update: SessionUpdate, child: Option<&SessionId>, calls: &mut Calls) -> Vec<Event> {
        match (update, child) {
            (SessionUpdate::ToolCallUpdate(update), _) => {
                let shown = calls.update(update, child);
                shown.into_iter().filter_map(|event| self.placed(event, child)).collect()
            }
            (SessionUpdate::TerminalUpdate(update), _) => {
                calls.terminal(update);
                Vec::new()
            }
            (SessionUpdate::TerminalOutputChunk(chunk), _) => {
                calls.terminal_output(&chunk);
                Vec::new()
            }
            (SessionUpdate::TokenUsage(said), _) => {
                self.models.extend(said.model);
                vec![Event::WorkUsage(WorkUsage { tokens: Some(said.usage.total_tokens), cost_usd_nanos: None })]
            }
            (SessionUpdate::AgentMessageChunk(chunk), Some(child)) => {
                // Its text shows only as what it answers with.
                if let (Some(subagent), Some(more)) = (self.subagents.get_mut(child), text(&chunk.content)) {
                    if *subagent.said.0 != *chunk.message_id.0 {
                        subagent.said = (chunk.message_id.0.to_string(), String::new());
                    }
                    subagent.said.1.push_str(more);
                }
                Vec::new()
            }
            (_, Some(_)) => Vec::new(),
            (update, None) => self.follow_own(update, calls),
        }
    }

    fn follow_own(&mut self, update: SessionUpdate, calls: &mut Calls) -> Vec<Event> {
        match update {
            SessionUpdate::UserMessage(message) => self.took(&message.message_id.0),
            SessionUpdate::UserMessageChunk(chunk) => self.took(&chunk.message_id.0),
            SessionUpdate::AgentMessageChunk(chunk) => self.write(&chunk.message_id.0, &chunk.content),
            SessionUpdate::AgentMessage(message) => {
                if self.messages.contains(&*message.message_id.0) {
                    return Vec::new();
                }
                let content = message.content.take().unwrap_or_default();
                content.iter().flat_map(|block| self.write(&message.message_id.0, block)).collect()
            }
            SessionUpdate::AgentThoughtChunk(chunk) => self.think(&chunk.message_id.0, &chunk.content),
            SessionUpdate::StateUpdate(state) => self.state(state, calls),
            SessionUpdate::PlanUpdate(update) => match update.plan {
                PlanUpdateContent::Items(plan) => {
                    let step = |entry: agent_client_protocol_schema::v2::PlanEntry| PlanStep {
                        text: entry.content,
                        status: match entry.status {
                            PlanEntryStatus::InProgress => StepStatus::InProgress,
                            PlanEntryStatus::Completed | PlanEntryStatus::Cancelled => StepStatus::Done,
                            _ => StepStatus::Pending,
                        },
                    };
                    vec![Event::Plan(plan.entries.into_iter().map(step).collect())]
                }
                _ => Vec::new(),
            },
            SessionUpdate::PlanRemoved(_) => vec![Event::Plan(Vec::new())],
            SessionUpdate::AvailableCommandsUpdate(update) => vec![capabilities(update.available_commands)],
            SessionUpdate::UsageUpdate(update) => self.usage(update),
            SessionUpdate::CompactionUpdate(update) => self.compaction(&update).into_iter().collect(),
            SessionUpdate::SubagentUpdate(update) => self.subagent(update, calls),
            // What the agent hands a subagent names the call that started it.
            SessionUpdate::SessionMessage(message) => {
                let Some(child) = message.recipient_session_id.value() else { return Vec::new() };
                let task = message.content.value().map(|blocks| blocks.iter().filter_map(text).collect::<String>());
                self.delegated(child, &message.message_id.0, &task.unwrap_or_default(), calls)
            }
            SessionUpdate::Notice(notice) => {
                tracing::info!(description = notice.description, "The agent says: {}", notice.title);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The agent took in the user's message `id`: what comes until the next one is its turn's.
    fn took(&mut self, id: &str) -> Vec<Event> {
        if self.message.as_deref() == Some(id) {
            return Vec::new();
        }
        self.message = Some(id.to_owned());
        vec![Event::Checkpoint { id: format!("{CHECKPOINT}{id}") }]
    }

    fn write(&mut self, id: &str, content: &ContentBlock) -> Vec<Event> {
        let Some(more) = text(content).filter(|text| !text.is_empty()) else { return Vec::new() };
        let mut events = Vec::new();
        let message = Writing::Message(id.to_owned());
        if self.writing.as_ref() != Some(&message) {
            self.writing = Some(message);
            self.messages.insert(id.to_owned());
            self.written.push((id.to_owned(), String::new()));
            events.push(Event::TextStarted);
        }
        if let Some((_, written)) = self.written.last_mut() {
            written.push_str(more);
        }
        events.push(Event::TextDelta(more.to_owned()));
        events
    }

    fn think(&mut self, id: &str, content: &ContentBlock) -> Vec<Event> {
        let thought = Writing::Thought(id.to_owned());
        let started = self.writing.as_ref() == Some(&thought);
        // Codex begins one with a blank line.
        let more = text(content).unwrap_or_default();
        let more = if started { more } else { more.trim_start() };
        if more.is_empty() {
            return Vec::new();
        }
        let start = (!started).then_some(Event::ThinkingStarted);
        self.writing = Some(thought);
        start.into_iter().chain([Event::ThinkingDelta(more.to_owned())]).collect()
    }

    /// `event` of a call as the app is given it: under the call that started the subagent `child`,
    /// when one made it. None for one whose call isn't known.
    pub fn placed(&mut self, event: Event, child: Option<&SessionId>) -> Option<Event> {
        let Some(child) = child else {
            if matches!(event, Event::ToolCall(_)) {
                self.writing = None;
                self.written.clear();
            }
            return Some(event);
        };
        let tool_call_id = self.subagents.get(child)?.call.clone()?;
        Some(Event::Subagent { tool_call_id, event: Box::new(event) })
    }

    fn state(&mut self, state: StateUpdate, calls: &mut Calls) -> Vec<Event> {
        let (working, background, reason) = match state {
            StateUpdate::Running(state) => (true, state.background, None),
            StateUpdate::RequiresAction(state) => (true, state.background, None),
            StateUpdate::Idle(state) => (false, state.background, state.stop_reason),
            _ => return Vec::new(),
        };
        let mut events = Vec::new();
        // Work an agent doesn't go on after isn't waited for: the turn's end is the end.
        if let Some(background) = background.filter(|_| self.wakes)
            && background.len() != self.background
        {
            self.background = background.len();
            events.push(Event::BackgroundWork { running: self.background });
        }
        // An idle can come again, as when a command in the background ends: only the first ends a turn.
        if std::mem::replace(&mut self.working, working) && !working {
            events.extend(self.turn_ended(reason));
            calls.settle();
        }
        events
    }

    fn turn_ended(&mut self, reason: Option<StopReason>) -> Vec<Event> {
        let mut events = Vec::new();
        let models: Vec<String> = std::mem::take(&mut self.models).into_iter().collect();
        if !models.is_empty() {
            events.push(Event::ModelsUsed(models));
        }
        let (stopped, refused) = (std::mem::take(&mut self.stopped), std::mem::take(&mut self.refused));
        let written = std::mem::take(&mut self.written);
        self.writing = None;
        let error = match reason {
            Some(StopReason::Error(failed)) => {
                failed.error.map_or_else(|| Error::new(-32603, "The turn failed"), |error| *error)
            }
            Some(StopReason::Refusal) => Error::new(-32603, "The model refused to answer"),
            Some(StopReason::MaxTokens) => Error::new(-32603, "The reply was cut off at the model's limit"),
            Some(StopReason::MaxTurnRequests) => Error::new(-32603, "The turn reached its limit of requests"),
            // Codex stops at a call the user refuses, to be told what to do instead: that's no interruption.
            Some(StopReason::Cancelled) => return with(events, ended(None, stopped || !refused)),
            _ => return with(events, ended(None, false)),
        };
        // Codex writes the error as a message too, which the app would show twice.
        if let [(_, text)] = written.as_slice()
            && text.trim() == error.message.trim()
        {
            events.push(Event::Dropped);
        }
        with(events, ended(Some(&error), false))
    }

    fn usage(&mut self, update: UsageUpdate) -> Vec<Event> {
        let mut events = Vec::new();
        let before = self.context;
        for (field, said) in [(&mut self.context.0, update.used), (&mut self.context.1, update.size)] {
            if !said.is_undefined() {
                *field = said.take();
            }
        }
        if self.context != before
            && let (Some(used), Some(max)) = self.context
        {
            events.push(Event::ContextUsage(ContextUsage { used, max, categories: Vec::new() }));
        }
        // The cost is the whole session's: what's new is what the app adds up.
        if let MaybeUndefined::Value(cost) = update.cost
            && cost.currency == "USD"
        {
            let more = self.cost.map(|before| (cost.amount - before).max(0.0) * 1_000_000_000.0);
            self.cost = Some(cost.amount);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let nanos = more.map(|more| more.round() as u64).filter(|nanos| *nanos > 0);
            events.extend(nanos.map(|nanos| Event::WorkUsage(WorkUsage { tokens: None, cost_usd_nanos: Some(nanos) })));
        }
        events
    }

    fn compaction(&mut self, update: &CompactionUpdate) -> Option<Event> {
        match update.status.value()? {
            CompactionStatus::Completed => {}
            CompactionStatus::Failed => {
                tracing::warn!(error = update.error.value(), "The conversation couldn't be compacted");
                return None;
            }
            _ => return None,
        }
        // It's said to be complete more than once.
        self.compacted.insert(update.compaction_id.0.to_string()).then_some(Event::Compacted(Compaction {
            manual: self.compacts,
            tokens_before: self.context.0,
            tokens_after: None,
        }))
    }

    /// A subagent started, or ended.
    fn subagent(&mut self, update: SubagentUpdate, calls: &mut Calls) -> Vec<Event> {
        let subagent = self.subagents.entry(update.session_id).or_default();
        if let Some(title) = update.title.take() {
            subagent.title = title;
        }
        if !update.description.is_undefined() {
            subagent.kind = update.description.take();
        }
        let Some(StateUpdate::Idle(idle)) = update.state.take() else { return Vec::new() };
        // It can be handed more work later, by another call.
        let Some(call) = subagent.call.take() else { return Vec::new() };
        calls.ended(&call);
        let output = std::mem::take(&mut subagent.said).1;
        let error = match idle.stop_reason {
            Some(StopReason::Error(failed)) => {
                Some(failed.error.map_or_else(|| "It failed".to_owned(), |error| error_text(&error)))
            }
            Some(StopReason::Cancelled) => Some("Stopped".to_owned()),
            _ => None,
        };
        let result =
            Event::ToolResult { id: call.clone(), output: error.clone().unwrap_or(output), is_error: error.is_some() };
        vec![Event::SubagentFinished { tool_call_id: call, error }, result]
    }

    /// The agent gave the subagent `child` its `task` with the call `id`, which has no other word.
    fn delegated(&mut self, child: &SessionId, id: &str, task: &str, calls: &mut Calls) -> Vec<Event> {
        let Some(subagent) = self.subagents.get_mut(child).filter(|subagent| subagent.call.is_none()) else {
            return Vec::new();
        };
        subagent.call = Some(id.to_owned());
        let (title, kind) = (subagent.title.clone(), subagent.kind.clone());
        // Asked about first, it has its card.
        let card = (!calls.is_shown(id)).then(|| {
            Event::ToolCall(ToolCall {
                id: id.to_owned(),
                name: "Agent".to_owned(),
                label: "Agent".to_owned(),
                server: None,
                kind: ToolKind::Delegate,
                summary: first_line(&title),
                input: json!({"description": title, "prompt": task, "subagent_type": kind}).to_string(),
            })
        });
        let started = Event::SubagentStarted { tool_call_id: id.to_owned(), subagent: kind, description: title };
        card.and_then(|card| self.placed(card, None)).into_iter().chain([started]).collect()
    }
}

fn with(mut events: Vec<Event>, more: Vec<Event>) -> Vec<Event> {
    events.extend(more);
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commands_rule_is_read_from_the_options_words() {
        let rule = |command: &str, option: &str| {
            let input = json!({ "command": command });
            let call = json!({"toolCallId": "1", "name": "Bash", "kind": "execute", "rawInput": input});
            let named = Calls::new(true).asked(serde_json::from_value(call).unwrap(), None).0;
            let option = json!({"optionId": "always", "name": option, "kind": "allow_always"});
            command_rule(&named, &[serde_json::from_value(option).unwrap()]).and_then(|rule| rule.content)
        };
        let both = "Yes, and allow access to tmp/ and echo hi * commands";
        assert_eq!(rule("echo hi > /tmp/a", both).as_deref(), Some("echo hi *"));
        assert_eq!(rule("ls", "Yes, and don't ask again for ls commands").as_deref(), Some("ls"));
        assert_eq!(
            rule("git status -s", "Yes, and don't ask again for git status commands").as_deref(),
            Some("git status:*")
        );
        // Not what the command starts with, or only with part of a word.
        assert_eq!(rule("git push", "Yes, and don't ask again for git status * commands"), None);
        assert_eq!(rule("gitk", "Yes, and don't ask again for git * commands"), None);
        assert_eq!(rule("ls", "Yes, allow all edits in demo/ during this session"), None);
    }
}
