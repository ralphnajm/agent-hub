//! The space between the conversation's items: decided once for each pair that follow each other,
//! and kept above the later one. What already shows never moves as something comes after it, and
//! the end of the conversation is as tall while the agent works as once it's done.

use gpui::{App, Pixels, px};

use super::ChatView;
use super::items::{hidden, unsaid};
use super::marks::old_task_status;
use super::tool::{Place, place};
use super::updates::is_update;
use crate::runner::{AppPrompt, LIMIT_REACHED};
use crate::ui::sizes::{RowHeight, space};
use ar_agents::delivery::Origin;
use ar_agents::transcript::{Item, ToolStatus};

/// What an item is to the space around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Block {
    /// The user's message.
    Message,
    /// One line that opens: what the app or another agent told this one, or earlier updates.
    Notice,
    /// The agent's words; `ends` once its turn ended with them.
    Words { ends: bool },
    /// The turn's work, folded into its row, or a thought.
    Work,
    /// What stands on its own in a turn: a question's record, a request, a pull request, an error.
    Aside,
    /// A line across the conversation.
    Mark,
}

/// The space above `block`, below what shows `before` it. `turn`: the space between speakers.
pub(super) fn gap(before: Option<Block>, block: Block, turn: Pixels) -> Pixels {
    use Block::{Mark, Message, Notice, Words, Work};
    match (before, block) {
        (None, _) => space::L,
        // Several in a row read as a list.
        (Some(Notice), Notice) => px(0.),
        (Some(Message | Mark | Words { ends: true }), _) | (_, Message | Mark | Notice) => turn,
        // A row and what came of it.
        (Some(Notice), _) | (Some(Work), Words { .. }) => space::S,
        _ => space::M,
    }
}

/// The space above what the agent is doing, at the end: where its next work or words come. The same
/// once it's done, so the end of a turn moves nothing.
fn gap_at_end(last: Option<Block>, turn: Pixels) -> Pixels {
    let last = match last {
        Some(Block::Words { .. }) => Some(Block::Words { ends: false }),
        last => last,
    };
    gap(last, Block::Work, turn)
}

/// How tall a bar over the message box is, such as Paused, with the space below it. The end of the
/// conversation gives it up while one shows.
pub(super) const BAR: Pixels = px(36.);

/// Whether `item` is the question `answering`, the request answered in the message box's place,
/// where alone it shows meanwhile.
fn asked_below(item: &Item, answering: Option<&str>) -> bool {
    let Item::Tool(tool) = item else { return false };
    match &tool.status {
        ToolStatus::Asking(request) | ToolStatus::Held(request) => answering == Some(request.id.as_str()),
        _ => false,
    }
}

/// Whether the item at `index` is the error of a usage limit that something else says: the bar
/// while the limit holds the thread (`paused`), or the line after it once it went on, by itself or
/// with another agent.
fn limit_said_elsewhere(items: &[Item], index: usize, paused: bool) -> bool {
    if !matches!(items.get(index), Some(Item::Error { .. })) {
        return false;
    }
    match items.get(index + 1) {
        None => paused,
        Some(Item::User { text, origin, .. }) => AppPrompt::of(text, *origin) == Some(AppPrompt::LimitReset),
        Some(Item::FreshSession { continued: Some(continued), .. }) => {
            continued.reason.as_ref().is_some_and(|reason| reason.ends_with(LIMIT_REACHED))
        }
        Some(_) => false,
    }
}

impl ChatView {
    /// Whether the bars over the message box show here: a done thread of the user's has none.
    fn shows_bars(&self, cx: &App) -> bool {
        self.read_only(cx) || !self.thread(cx).is_done()
    }

    /// What the item at `index` is, and the first of the items that show as one with it; `None`
    /// when it shows nothing.
    pub(super) fn block_at(&self, index: usize, cx: &App) -> Option<(Block, usize)> {
        let transcript = self.transcript(cx);
        let item = transcript.items.get(index)?;
        if let Some(turn) = transcript.elsewhere_turn_at(index) {
            return Some((Block::Work, turn.range.start));
        }
        if let Some(earlier) = self.earlier_at(index, cx).filter(|earlier| !self.earlier_is_open(earlier)) {
            return Some((Block::Notice, earlier.range.start));
        }
        if old_task_status(item).is_some() && self.is_user_chat(cx) {
            return Some((Block::Mark, index));
        }
        if let Some(worked) = self.worked_at(index, cx) {
            return Some((Block::Work, worked.range.start));
        }
        let found = self.find_item() == Some(index);
        let block = match item {
            // An answer to the agent's questions, which their record shows.
            Item::User { .. } if hidden(item) => return None,
            // What the user wrote elsewhere, such as a comment on a review: the agent has it, the chat doesn't show it.
            Item::User { origin: Origin::Quiet | Origin::ReviewComment { .. } | Origin::InboxReply { .. }, .. } => {
                return None;
            }
            Item::User { text, origin, .. } if AppPrompt::of(text, *origin).is_some() => Block::Mark,
            Item::User { origin, .. } if is_update(*origin) => Block::Notice,
            Item::User { .. } => Block::Message,
            // What a bot ends a turn without a reply with never shows, not even as it comes in.
            Item::Agent { text, .. }
                if self.ended(cx).is_some() && unsaid(text, transcript.busy && index + 1 == transcript.items.len()) =>
            {
                return None;
            }
            Item::Agent { text, .. } if text.trim().is_empty() => return None,
            Item::Agent { ends_turn, .. } => Block::Words { ends: *ends_turn },
            Item::Tool(tool) if place(tool) == Place::Hidden && !found => return None,
            Item::Tool(_) if asked_below(item, self.answering_request()) => return None,
            Item::Tool(_) => Block::Aside,
            Item::Thinking { .. } => Block::Work,
            Item::Compacted { .. } => Block::Mark,
            // A bot's fresh session is how it keeps its own context: nothing to see, not even a gap.
            item if hidden(item) => return None,
            Item::FreshSession { .. } => Block::Notice,
            Item::Error { .. }
                if !found
                    && limit_said_elsewhere(
                        &transcript.items,
                        index,
                        self.shows_bars(cx) && self.thread(cx).pause().is_some_and(ar_store::threads::Pause::is_limit),
                    ) =>
            {
                return None;
            }
            Item::Notice { .. } | Item::Error { .. } => Block::Aside,
        };
        Some((block, index))
    }

    /// What shows right above the item at `index`. The row of the earlier updates it's the first of
    /// counts, unless it's `for_row`, that row itself.
    fn block_before(&self, index: usize, for_row: bool, cx: &App) -> Option<Block> {
        let mut at = index;
        loop {
            let opens = |earlier: super::latest::Earlier| earlier.range.start == at && self.earlier_is_open(&earlier);
            if !(for_row && at == index) && self.earlier_at(at, cx).is_some_and(opens) {
                return Some(Block::Notice);
            }
            at = at.checked_sub(1)?;
            if let Some((block, _)) = self.block_at(at, cx) {
                return Some(block);
            }
        }
    }

    /// The space between speakers, less of it when compact.
    fn turn_gap(cx: &App) -> Pixels {
        if crate::ui::settings::prefs(cx).compact() { space::L } else { space::XL }
    }

    /// The space above the item at `index`, which is `block`.
    pub(super) fn gap_above(&self, index: usize, block: Block, cx: &App) -> Pixels {
        gap(self.block_before(index, false, cx), block, Self::turn_gap(cx))
    }

    /// The space above the row the earlier updates fold into, whose first is at `index`.
    pub(super) fn gap_above_earlier(&self, index: usize, cx: &App) -> Pixels {
        gap(self.block_before(index, true, cx), Block::Notice, Self::turn_gap(cx))
    }

    /// The space above what the agent is doing, and how tall the end of the conversation is with it:
    /// the same whether or not it works, less what a bar over the message box takes.
    pub(super) fn end_space(&self, cx: &App) -> (Pixels, Pixels) {
        let last = self.block_before(self.transcript(cx).items.len(), false, cx);
        let above = gap_at_end(last, Self::turn_gap(cx));
        let thread = self.thread(cx);
        let bars = if self.shows_bars(cx) {
            let shown = [thread.pause().is_some(), thread.retry_pending().is_some(), thread.sdk_state(cx).is_some()];
            shown.into_iter().filter(|shown| *shown).count()
        } else {
            0
        };
        let whole = above + RowHeight::Heading.px(cx) + space::S;
        let taken = if bars > 0 { (BAR + space::S) * bars } else { px(0.) };
        (above, (whole - taken).max(px(0.)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_agents::transcript::Tool;
    use ar_agents::{PermissionRequest, ToolKind};

    const TURN: Pixels = space::XL;

    #[test]
    fn each_pair_has_one_space() {
        use Block::{Aside, Mark, Message, Notice, Words, Work};
        let words = Words { ends: false };
        for (before, block, space) in [
            (None, Message, 16.),
            (Some(Message), Work, 24.),
            (Some(Message), words, 24.),
            (Some(Work), words, 8.),
            (Some(words), Work, 12.),
            (Some(words), words, 12.),
            (Some(words), Message, 24.),
            (Some(Work), Aside, 12.),
            (Some(Aside), words, 12.),
            (Some(words), Notice, 24.),
            (Some(Notice), Notice, 0.),
            (Some(Notice), words, 8.),
            (Some(Mark), Work, 24.),
            // A turn the agent starts by itself is apart from the one before.
            (Some(Words { ends: true }), Work, 24.),
        ] {
            assert_eq!(gap(before, block, TURN), px(space), "{before:?}, {block:?}");
        }
    }

    #[test]
    fn the_end_stays_as_tall_as_a_turn_ends_and_as_words_take_the_place_of_a_step() {
        let end = |block| gap_at_end(Some(block), TURN);
        assert_eq!(end(Block::Words { ends: false }), end(Block::Words { ends: true }));
        assert_eq!(end(Block::Work), end(Block::Words { ends: false }));
        // What the agent does shows where its first step then comes.
        for before in [Block::Message, Block::Notice, Block::Words { ends: false }] {
            assert_eq!(end(before), gap(Some(before), Block::Work, TURN));
        }
        // The first line of a reply is as tall, with the space above it, as the step it takes the place of.
        assert_eq!(gap(Some(Block::Work), Block::Words { ends: false }, TURN) + px(24.), px(32.));
    }

    fn asking(id: &str, held: bool) -> Item {
        let request = PermissionRequest {
            id: id.into(),
            tool: "ask_user".into(),
            kind: ToolKind::Other,
            summary: String::new(),
            input: String::new(),
            tool_call_id: None,
            always: None,
            prompt: None,
        };
        tool(if held { ToolStatus::Held(request) } else { ToolStatus::Asking(request) })
    }

    fn tool(status: ToolStatus) -> Item {
        Item::Tool(Box::new(Tool {
            id: String::new(),
            name: "ask_user".into(),
            kind: ToolKind::Other,
            summary: String::new(),
            status,
            output: None,
            label: String::new(),
            server: None,
            input: String::new(),
            subagent: None,
            asked: None,
        }))
    }

    #[test]
    fn a_question_shows_only_where_its_answered_until_it_is() {
        assert!(asked_below(&asking("q", false), Some("q")));
        assert!(asked_below(&asking("q", true), Some("q")), "held from before a restart");
        // Put away with Escape, a bot's to answer, or another one's box.
        assert!(!asked_below(&asking("q", true), None));
        assert!(!asked_below(&asking("q", false), Some("other")));
        // Answered, or skipped.
        assert!(!asked_below(&tool(ToolStatus::Done), Some("q")));
        assert!(!asked_below(&tool(ToolStatus::Denied), None));
    }

    #[test]
    fn a_usage_limit_shows_once() {
        let error = || Item::Error { text: "You've hit your usage limit".into(), hint: None, detail: None };
        let sent = |text: &str, origin| Item::User {
            text: text.into(),
            attachments: Vec::new(),
            images: Vec::new(),
            rewind: None,
            origin,
            cards: Vec::new(),
            at: None,
        };
        // The bar says it while it holds the thread; without the bar, the conversation does.
        assert!(limit_said_elsewhere(&[error()], 0, true));
        assert!(!limit_said_elsewhere(&[error()], 0, false));
        // The user went on without waiting for it: it says what stopped the turn before.
        let went_past = [error(), sent("never mind", Origin::User)];
        assert!(!limit_said_elsewhere(&went_past, 0, false));
        // Another limit since doesn't hide the first.
        assert!(!limit_said_elsewhere(&[error(), sent("again", Origin::User), error()], 0, true));
        // Once it went on by itself, the line saying so is enough.
        let reset = sent(crate::runner::LIMIT_CONTINUE_MESSAGE, Origin::App);
        assert!(limit_said_elsewhere(&[error(), reset], 0, false));
        assert!(!limit_said_elsewhere(&went_past, 1, true), "only an error");
        let with_another = |reason: &str| Item::FreshSession {
            bot: String::new(),
            handoff: None,
            at: None,
            continued: Some(ar_agents::transcript::Continued {
                with: "Claude Opus 5.6".into(),
                from: "GPT-6.2 Sol".into(),
                reason: Some(reason.into()),
                previous: None,
            }),
        };
        assert!(limit_said_elsewhere(&[error(), with_another("ChatGPT reached its usage limit")], 0, false));
        assert!(!limit_said_elsewhere(&[error(), with_another("The user picked it")], 0, false));
    }
}
