//! A turn's work: each run of thoughts and tool calls folds into its own row
//! ("Worked for 40s · 3 tools") that opens to them in order. What the agent
//! says shows between those rows, as it would on its own, and its reply after
//! the last. While the turn runs, its last row says so and shows the latest
//! step under it.
//!
//! In a bot's own chat, a turn that has ended folds what the bot said on the
//! way too, so only its final message shows: the one the turn ended with, the
//! last one before each message to it, and before anything else that ends a
//! turn. Cards in a message keep it shown. Every other conversation keeps what the agent said.

use std::ops::Range;
use std::path::Path;

use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, accesskit::Role, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::marks::{duration, render_compacted, render_thinking};
use super::tool::{Place, place, render_tool};
use super::{COLUMN, ChatView};
use crate::ui::icons::{IconName, icon};
use crate::ui::pages::open_page;
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use crate::ui::trail;
use ar_agents::transcript::{Activity, Item, ReviewTurn, ToolStatus, in_silent_turn, is_no_reply};

/// The space between the steps of an open row.
const STEP_GAP: f32 = 12.;

/// What an item is to the turn's work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Thought,
    Call,
    /// A call that shows nowhere, such as setting the plan.
    Hidden,
    /// In a bot's own chat, what it said on the way to its final message.
    Note,
    /// Where such a turn's conversation was compacted.
    Compaction,
}

/// Whether `item` ends what came before it: a message to the agent, a turn
/// stopped or failed, or a fresh session.
pub(super) fn ends_turn(item: &Item) -> bool {
    matches!(item, Item::User { .. } | Item::Notice { .. } | Item::Error { .. } | Item::FreshSession { .. })
}

/// Whether the item at `index` is something the agent said before its final
/// message, in a turn that ended: one of the first `ended` items.
fn is_note(items: &[Item], index: usize, ended: usize) -> bool {
    let Some(Item::Agent { text, ends_turn: last, .. }) = items.get(index) else { return false };
    if index >= ended || is_no_reply(text) || text.contains(ar_tasks::widgets::LANGUAGE) {
        return false;
    }
    // All a turn said before ending without a reply was on the way.
    if in_silent_turn(items, index) {
        return true;
    }
    if *last {
        return false;
    }
    let rest = &items[index + 1..ended.min(items.len())];
    let rest = &rest[..rest.iter().position(ends_turn).unwrap_or(rest.len())];
    // Nothing past the message this turn ended with is this turn's.
    let last = rest.iter().position(|item| matches!(item, Item::Agent { ends_turn: true, .. }));
    let rest = &rest[..last.map_or(rest.len(), |at| at + 1)];
    // Words that follow one another are one message, so the final one is more than what's right after.
    let apart = rest.iter().position(|item| !matches!(item, Item::Agent { .. }));
    apart.is_some_and(|at| {
        let said = |text: &str| !text.trim().is_empty() && !is_no_reply(text);
        rest[at..].iter().any(|item| matches!(item, Item::Agent { text, .. } if said(text)))
    })
}

/// Whether the row `worked` holds something the agent said, which showed until
/// its turn ended: if the user is reading there, the row opens.
fn folds_notes(items: &[Item], worked: &Worked, ended: usize) -> bool {
    worked.range.clone().any(|at| is_note(items, at, ended))
}

/// What the item at `index` is to the turn's work; `None` for what shows on
/// its own, which ends the run of steps before it. `ended`, in a bot's own
/// chat, is how many of the items are of turns that ended; elsewhere `None`,
/// and what the agent says always shows.
fn step(items: &[Item], index: usize, ended: Option<usize>) -> Option<Step> {
    let folded = ended.is_some_and(|ended| index < ended);
    match items.get(index)? {
        Item::Agent { text, .. } if ended.is_some() && is_no_reply(text) => Some(Step::Hidden),
        Item::Agent { .. } => ended.filter(|&ended| is_note(items, index, ended)).map(|_| Step::Note),
        Item::Compacted { .. } if folded => Some(Step::Compaction),
        // Questions held from before a restart wait for an answer.
        Item::Tool(tool) if ended.is_some() && matches!(tool.status, ToolStatus::Held(_)) => None,
        Item::Thinking { .. } => Some(Step::Thought),
        Item::Tool(tool) => match place(tool) {
            Place::Work => Some(Step::Call),
            Place::Hidden => Some(Step::Hidden),
            Place::Own => None,
        },
        _ => None,
    }
}

/// A run of a turn's work, folded into one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Worked {
    /// Its items, from its first step to its last. Its first item's place in
    /// the conversation is what keeps it open, as it stays while the run grows.
    pub range: Range<usize>,
    /// The pull request being answered, for a quiet turn.
    review: Option<ar_tasks::PullRequestId>,
    /// How many tools it called.
    pub tools: usize,
    /// Whether the turn still runs and nothing came after the run yet: its
    /// latest step shows under the row.
    pub live: bool,
    /// The step shown while it runs.
    pub latest: usize,
    /// How long the agent worked, from the user's message or the agent's
    /// words before the run to its words after it, when known.
    pub seconds: Option<u64>,
}

impl Worked {
    pub fn review(turn: ReviewTurn) -> Self {
        let ReviewTurn { range, review, live } = turn;
        Self {
            latest: range.start,
            range,
            review: Some(ar_tasks::PullRequestId(review)),
            live,
            tools: 0,
            seconds: None,
        }
    }

    /// The row's words: "Worked for 40s · 3 tools", "Working… · 3 tools".
    pub fn label(&self) -> String {
        let tools = match self.tools {
            1 => "1 tool".to_owned(),
            n => format!("{n} tools"),
        };
        let worked = match self.seconds {
            _ if self.live => "Working…".to_owned(),
            None => "Worked".to_owned(),
            Some(0) => "Worked briefly".to_owned(),
            Some(seconds) => format!("Worked for {}", duration(seconds)),
        };
        // A bot's notes alone called no tools.
        if self.tools == 0 { worked } else { format!("{worked} · {tools}") }
    }
}

/// The run of work the item at `index` is in, if it folds: one with at least
/// a tool call or a bot's note. A run of thoughts alone shows as its "Thought
/// for 3s" lines, which take less room than a row. `busy`: whether the agent is
/// working on a turn; `ended` as for [`step`].
pub(super) fn worked_at(items: &[Item], index: usize, busy: bool, ended: Option<usize>) -> Option<Worked> {
    let step = |at| step(items, at, ended);
    step(index)?;
    let start = (0..index).rev().find(|&at| step(at).is_none()).map_or(0, |at| at + 1);
    let end = (index..items.len()).find(|&at| step(at).is_none()).unwrap_or(items.len());
    let range = start..end;
    let tools = range.clone().filter(|&at| step(at) == Some(Step::Call)).count();
    if tools == 0 && !range.clone().any(|at| step(at) == Some(Step::Note)) {
        return None;
    }
    let latest =
        range.clone().rev().find(|&at| matches!(step(at), Some(Step::Call | Step::Thought))).unwrap_or(end - 1);
    // From the user's message or the agent's words before it to its words after it.
    let before = match start.checked_sub(1).map(|at| &items[at]) {
        Some(Item::User { at, .. } | Item::Agent { at, .. }) => *at,
        _ => None,
    };
    let after = match items.get(end) {
        Some(Item::Agent { at, .. }) => *at,
        _ => None,
    };
    let seconds = before.zip(after).and_then(|(before, after)| u64::try_from(after - before).ok());
    Some(Worked { range, review: None, tools, live: busy && end == items.len(), latest, seconds })
}

/// Whether the work or thought at `index` comes right before the agent's
/// words, which then sit close under it, a paragraph's gap away.
pub(super) fn leads_to_words(items: &[Item], index: usize) -> bool {
    matches!(items.get(index + 1), Some(Item::Agent { .. }))
}

/// Whether the agent's words at `index` come right before more of its turn's
/// work (a run of it, or a thought), which then sits a little further below
/// them than they sit below the work before. Turns stay further apart.
pub(super) fn leads_to_work(items: &[Item], index: usize, busy: bool, ended: Option<usize>) -> bool {
    matches!(items.get(index + 1), Some(Item::Thinking { .. })) || worked_at(items, index + 1, busy, ended).is_some()
}

/// Whether the item at `index` is the first a turn shows, below which all of
/// it comes: what a turn starts with may show nothing, such as a lone call
/// that sets the plan. Past the last item, whether the running turn shows
/// nothing yet. `offset` is how many items came before those at hand.
fn opens_turn(items: &[Item], index: usize, offset: usize, busy: bool, ended: Option<usize>) -> bool {
    let shows = |at: usize| match &items[at] {
        _ if worked_at(items, at, busy, ended).is_some() => true,
        Item::Agent { text, .. } => !super::items::unsaid(text, busy && at + 1 == items.len()),
        Item::Tool(tool) => place(tool) != Place::Hidden,
        Item::Thinking { .. } | Item::Compacted { .. } => true,
        _ => false,
    };
    let closes = |item: &Item| ends_turn(item) || matches!(item, Item::Agent { ends_turn: true, .. });
    let before = items[..index].iter().rposition(closes);
    // A turn that began before what's at hand opened there.
    (before.is_some() || offset == 0)
        && if index == items.len() { busy } else { shows(index) }
        && !(before.map_or(0, |at| at + 1)..index).any(shows)
}

impl ChatView {
    /// The bot whose name goes above the item at `index`: in a bot's own chat,
    /// where a turn of it starts, whatever the turn goes on to do.
    pub(super) fn byline_at(&self, index: usize, cx: &App) -> Option<String> {
        let bot = self.thread(cx).bot_id()?;
        let transcript = self.transcript(cx);
        opens_turn(&transcript.items, index, transcript.offset, transcript.busy, self.ended(cx)).then(|| bot.to_owned())
    }

    /// The bot whose name goes above what the agent is doing, below the last
    /// item: from the start of its turn until something of it shows, whose
    /// place the name then keeps. Handing over to a fresh session isn't a turn.
    pub(super) fn activity_byline(&self, cx: &App) -> Option<String> {
        if self.thread(cx).activity() == Some(Activity::HandingOver) {
            return None;
        }
        self.byline_at(self.transcript(cx).items.len(), cx)
    }

    /// In a bot's own chat, how many of the items at hand are of turns that
    /// ended, whose notes fold; `None` elsewhere.
    pub(super) fn ended(&self, cx: &App) -> Option<usize> {
        if !self.thread(cx).is_bot_home() {
            return None;
        }
        let transcript = self.transcript(cx);
        let running = transcript.turn_start().filter(|_| transcript.busy);
        Some(running.map_or(transcript.items.len(), |start| start.min(transcript.items.len())))
    }

    /// The run of work the item at `index` is in here ([`worked_at`]).
    pub(super) fn worked_at(&self, index: usize, cx: &App) -> Option<Worked> {
        let transcript = self.transcript(cx);
        transcript
            .review_turn_at(index)
            .map(Worked::review)
            .or_else(|| worked_at(&transcript.items, index, transcript.busy, self.ended(cx)))
    }

    /// The places in the conversation of the items in `range` the user opened
    /// work at: more than one once a turn's rows became one.
    fn opened_in(&self, range: &Range<usize>, cx: &App) -> Vec<usize> {
        let offset = self.transcript(cx).offset;
        self.worked_open.range(offset + range.start..offset + range.end).copied().collect()
    }

    /// Whether the user opened the run of work, or find shows a match in it.
    pub(super) fn worked_is_open(&self, worked: &Worked, cx: &App) -> bool {
        let waiting = worked.review.is_some() && self.transcript(cx).items[worked.range.clone()].iter()
            .any(|item| matches!(item, Item::Tool(tool) if matches!(tool.status, ToolStatus::Asking(_) | ToolStatus::Held(_))));
        waiting
            || !self.opened_in(&worked.range, cx).is_empty()
            || self.find_item().is_some_and(|item| worked.range.contains(&item))
    }

    /// A turn that ended folds what a bot said in it. What the user is reading
    /// further up stays open, so they keep their place.
    pub(super) fn turns_moved(&mut self, cx: &mut Context<Self>) {
        let offset = self.transcript(cx).offset;
        let Some(ended) = self.ended(cx).map(|ended| offset + ended) else { return };
        let before = std::mem::replace(&mut self.ended_before, ended);
        if ended <= before {
            return;
        }
        let items = &self.transcript(cx).items;
        let before = before.saturating_sub(offset).min(items.len());
        let from = items[..before].iter().rposition(ends_turn).unwrap_or(0);
        let count = items.len();
        let scroller = self.scroller.read(cx);
        let top = scroller.logical_scroll_top().item_ix;
        let reading = !scroller.is_following_tail() && (from..count).contains(&top);
        if let Some(worked) = self.worked_at(top, cx).filter(|worked| reading && worked.review.is_none())
            && !self.worked_is_open(&worked, cx)
            && folds_notes(&self.transcript(cx).items, &worked, ended - offset)
        {
            self.worked_open.insert(offset + worked.range.start);
            self.save_worked_open();
        }
        self.scroller.update(cx, |scroller, cx| {
            let known = scroller.item_count();
            scroller.remeasure_items(from.min(known)..count.min(known), cx);
        });
    }

    /// Opens or closes the run of work in `range`, as the thread keeps it: by
    /// its first item's place in the conversation.
    fn toggle_worked(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let opened = self.opened_in(&range, cx);
        if opened.is_empty() {
            self.worked_open.insert(self.transcript(cx).offset + range.start);
        }
        for start in opened {
            self.worked_open.remove(&start);
        }
        self.save_worked_open();
        self.scroller.update(cx, |scroller, cx| scroller.remeasure_items(range, cx));
        cx.notify();
    }

    /// Keeps which runs of work are open with the app's UI state.
    pub(super) fn save_worked_open(&self) {
        let (id, open) = (self.id.clone(), self.worked_open.clone());
        crate::ui::places::store().update_debounced(|state| {
            if open.is_empty() {
                state.worked_open.remove(&id);
            } else {
                state.worked_open.insert(id, open);
            }
        });
    }
}

/// The row a run of work folds into; the whole row opens or closes it.
fn render_header(worked: &Worked, open: bool, view: &Entity<ChatView>, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (view, range) = (view.clone(), worked.range.clone());
    let (label, title, link) = if let Some(id) = worked.review {
        let title = if worked.live { "Answering your comment on" } else { "Answered your comment on" };
        let key = view
            .read(cx)
            .thread(cx)
            .reviews
            .read(cx)
            .get(id)
            .map_or_else(|| id.to_string(), ar_tasks::PullRequest::key);
        let label = format!("{title} {key}");
        let link = div()
            .id("pull-request")
            .role(Role::Link)
            .aria_label(SharedString::from(key.clone()))
            .cursor_pointer()
            .text_color(theme.link)
            .hover(gpui::Styled::underline)
            .child(key)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                open_page(trail::pull_request(id), window, cx);
            });
        (label, title.to_owned(), Some(link))
    } else {
        let label = worked.label();
        (label.clone(), label, None)
    };
    h_flex()
        .id(("worked", worked.range.start))
        .role(Role::Button)
        .aria_label(SharedString::from(label))
        .gap_1p5()
        .min_h(px(28.))
        .cursor_pointer()
        .text(Text::Sm, cx)
        .text_color(theme.muted_foreground)
        .hover(|style| style.text_color(theme.foreground))
        .child(icon(IconName::ListTree, IconSize::Sm))
        .child(SharedString::from(title))
        .children(link)
        .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm))
        .on_click(move |_, _, cx| view.update(cx, |this, cx| this.toggle_worked(range.clone(), cx)))
}

/// The item at `index`, in the run of work `worked`: the row on its first
/// item; the steps under it, with a line beside them, while it's open; and
/// only the latest step while it's closed and the turn runs.
pub(super) fn render(
    item: &Item,
    index: usize,
    worked: &Worked,
    cwd: &Path,
    cx: &App,
    view: &Entity<ChatView>,
) -> gpui::AnyElement {
    let open = view.read(cx).worked_is_open(worked, cx);
    let first = index == worked.range.start;
    let shows_latest = !open && worked.review.is_none() && worked.live && index == worked.latest;
    if !open && !first && !shows_latest {
        return div().into_any_element();
    }
    // What the item shows, under the row: open, as it would on its own (with
    // runs of reads folded); the latest step in full.
    let content = if open {
        match item {
            // A call that shows nowhere takes no space among the steps, unless find shows it.
            Item::Tool(tool) if place(tool) == Place::Hidden && view.read(cx).find_item() != Some(index) => None,
            Item::Tool(tool) => super::items::render_call(tool, index, cwd, cx, view),
            Item::Thinking { text, seconds } => Some(render_thinking(text, *seconds, index, cx, view)),
            Item::Agent { text, .. } if !super::items::unsaid(text, worked.live) => {
                Some(super::items::render_agent(text, index, true, view, cx))
            }
            Item::Compacted { manual, tokens_before, tokens_after } => {
                Some(render_compacted(*manual, *tokens_before, *tokens_after, cx))
            }
            _ => None,
        }
    } else if shows_latest {
        match item {
            Item::Tool(tool) => Some(render_tool(tool, index, cwd, cx, view)),
            Item::Thinking { text, seconds } => Some(render_thinking(text, *seconds, index, cx, view)),
            _ => None,
        }
    } else {
        None
    };
    let last = if open {
        index + 1 == worked.range.end
    } else {
        worked.review.is_some() || !worked.live || index == worked.latest
    };
    if content.is_none() && !first && !last {
        return div().into_any_element();
    }
    let theme = cx.theme();
    // The agent's words after the run sit close under it; what ends a turn, further.
    let to_words = leads_to_words(&view.read(cx).transcript(cx).items, worked.range.end - 1);
    let after = if crate::ui::settings::prefs(cx).compact() { 20. } else { 38. };
    // The steps hang off a line under the row's icon, unbroken from one to the next.
    let steps = content.map(|content| {
        div()
            .ml(IconSize::Sm.px() / 2.)
            .pl_4()
            .border_l_1()
            .border_color(theme.border)
            // The step shown while it runs keeps its place, whichever it is.
            .when(first || shows_latest, gpui::Styled::mt_1)
            .when(!last, |this| this.pb(px(STEP_GAP)))
            .child(content)
    });
    v_flex()
        .w_full()
        .max_w(px(COLUMN))
        .mx_auto()
        .px_4()
        .when(first, |this| this.pt_1p5().child(render_header(worked, open, view, cx)))
        .children(steps)
        .when(last && to_words, gpui::Styled::pb_1)
        .when(last && !to_words, |this| this.pb(px(after)))
        .text(Text::Base, cx)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_agents::ToolKind;
    use ar_agents::transcript::Tool;

    fn tool(kind: ToolKind) -> Item {
        Item::Tool(Box::new(Tool {
            id: String::new(),
            name: "Bash".into(),
            kind,
            summary: String::new(),
            status: ToolStatus::Done,
            output: None,
            label: String::new(),
            server: None,
            input: String::new(),
            subagent: None,
            asked: None,
        }))
    }

    fn user(at: i64) -> Item {
        Item::User {
            text: "Fix it".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            rewind: None,
            origin: ar_agents::delivery::Origin::User,
            cards: Vec::new(),
            at: Some(at),
        }
    }

    fn said(text: &str, at: i64) -> Item {
        Item::Agent { text: text.into(), at: Some(at), ends_turn: false }
    }

    fn thought() -> Item {
        Item::Thinking { text: "Hmm".into(), seconds: Some(3) }
    }

    #[test]
    fn runs_of_steps_fold_between_what_the_agent_says() {
        let items = vec![
            user(100),
            thought(),
            tool(ToolKind::Read),
            tool(ToolKind::Search),
            said("The build is running", 140),
            tool(ToolKind::Run),
            said("It hit my limit", 150),
            thought(),
            tool(ToolKind::Edit),
            said("Fixed it.", 172),
            user(200),
            said("Sure.", 201),
        ];
        // Each run counts its own tools and time, from the words before it to those after it.
        let first = worked_at(&items, 2, false, None).unwrap();
        assert_eq!((first.range.clone(), first.tools, first.latest, first.live), (1..4, 2, 3, false));
        assert_eq!(first.label(), "Worked for 40s · 2 tools");
        assert_eq!(worked_at(&items, 1, false, None), Some(first));
        let second = worked_at(&items, 5, false, None).unwrap();
        assert_eq!((second.range.clone(), second.label()), (5..6, "Worked for 10s · 1 tool".to_owned()));
        let third = worked_at(&items, 7, false, None).unwrap();
        assert_eq!((third.range.clone(), third.label()), (7..9, "Worked for 22s · 1 tool".to_owned()));
        // What the agent says shows on its own, between the runs and after the last.
        for at in [0, 4, 6, 9, 10, 11] {
            assert_eq!(worked_at(&items, at, false, None), None, "item {at}");
        }
    }

    #[test]
    fn thoughts_alone_show_as_they_are() {
        let items = vec![user(100), thought(), said("Here's the plan", 110), thought(), tool(ToolKind::Read)];
        assert_eq!(worked_at(&items, 1, false, None), None);
        assert_eq!(worked_at(&items, 3, false, None).unwrap().range, 3..5);
    }

    #[test]
    fn a_running_turn_shows_it_works() {
        let mut items = vec![user(100), thought(), tool(ToolKind::Search), tool(ToolKind::Read)];
        let worked = worked_at(&items, 1, true, None).unwrap();
        assert_eq!((worked.range.clone(), worked.latest, worked.live), (1..4, 3, true));
        assert_eq!(worked.label(), "Working… · 2 tools");
        // Once the agent says something, that run is done, though the turn runs on.
        items.push(said("Still going", 130));
        let done = worked_at(&items, 1, true, None).unwrap();
        assert!(!done.live);
        assert_eq!(done.label(), "Worked for 30s · 2 tools");
        // The run after its words is the live one, starting where it did as it grows.
        items.push(tool(ToolKind::Run));
        let live = worked_at(&items, 5, true, None).unwrap();
        assert_eq!((live.range.clone(), live.live, live.label()), (5..6, true, "Working… · 1 tool".to_owned()));
        items.push(tool(ToolKind::Edit));
        assert_eq!(worked_at(&items, 6, true, None).unwrap().range, 5..7);
        // An older turn doesn't run.
        items.extend([said("Done", 160), user(170), tool(ToolKind::Run)]);
        assert!(!worked_at(&items, 5, true, None).unwrap().live);
        assert!(worked_at(&items, 9, true, None).unwrap().live);
        // Without the times, as in older threads, it just says it worked.
        items[4] = Item::Agent { text: "Still going".into(), at: None, ends_turn: false };
        assert_eq!(worked_at(&items, 1, false, None).unwrap().label(), "Worked · 2 tools");
        assert_eq!(worked_at(&items, 5, false, None).unwrap().label(), "Worked · 2 tools");
    }

    #[test]
    fn what_waits_on_the_user_shows_on_its_own() {
        let mut asking = tool(ToolKind::Run);
        if let Item::Tool(tool) = &mut asking {
            tool.status = ToolStatus::Asking(ar_agents::PermissionRequest {
                id: "p".into(),
                tool: "Bash".into(),
                kind: ToolKind::Run,
                summary: String::new(),
                input: String::new(),
                tool_call_id: None,
                always: None,
                prompt: None,
            });
        }
        let items = vec![user(100), tool(ToolKind::Read), asking, tool(ToolKind::Edit)];
        assert_eq!(worked_at(&items, 1, true, None).unwrap().range, 1..2);
        assert_eq!(worked_at(&items, 2, true, None), None);
        assert_eq!(worked_at(&items, 3, true, None).unwrap().range, 3..4);
        // Without the user's message just before it, how long isn't known.
        assert_eq!(worked_at(&items, 3, false, None).unwrap().seconds, None);
    }

    /// Where the row of each item starts, `None` for what shows on its own.
    fn rows(items: &[Item], ended: usize) -> Vec<Option<usize>> {
        (0..items.len()).map(|at| worked_at(items, at, false, Some(ended)).map(|worked| worked.range.start)).collect()
    }

    #[test]
    fn a_bots_notes_fold_once_its_turn_ended() {
        let items = vec![
            user(100),                // 0
            said("Looking.", 101),    // 1
            tool(ToolKind::Read),     // 2
            said("Found it.", 110),   // 3
            tool(ToolKind::Edit),     // 4
            said("Fixed", 140),       // 5
            said("and pushed.", 141), // 6
        ];
        let all = items.len();
        assert_eq!(rows(&items, all), [None, Some(1), Some(1), Some(1), Some(1), None, None]);
        assert_eq!(worked_at(&items, 1, false, Some(all)).unwrap().label(), "Worked for 40s · 2 tools");
        // While it runs, and in other chats, what it says shows.
        let running = [None, None, Some(2), None, Some(4), None, None];
        assert_eq!(rows(&items, 0), running);
        assert_eq!(
            (0..all).map(|at| worked_at(&items, at, false, None).map(|w| w.range.start)).collect::<Vec<_>>(),
            running
        );
        // Notes alone call no tools.
        let talk = vec![user(100), said("One moment.", 101), thought(), said("Done.", 130)];
        assert_eq!(worked_at(&talk, 1, false, Some(4)).unwrap().label(), "Worked for 30s");
    }

    #[test]
    fn a_reply_to_each_message_stays_and_so_does_what_needs_the_user() {
        let cards = "```agent-hub-cards\n{}\n```";
        let items = vec![
            user(100),                  // 0
            said("Checking.", 101),     // 1
            tool(ToolKind::Run),        // 2
            said("It passes.", 110),    // 3
            user(111),                  // 4: sent mid-turn
            tool(ToolKind::Run),        // 5
            said(cards, 112),           // 6
            tool(ToolKind::Run),        // 7
            said("Both pass.", 120),    // 8
            user(130),                  // 9
            said("Trying.", 131),       // 10
            tool(ToolKind::Run),        // 11
            said("Still trying.", 140), // 12
            tool(ToolKind::Run),        // 13
            Item::Notice { text: "Stopped".into() },
        ];
        let got = rows(&items, items.len());
        // The last words before the user's next message stay, as do cards.
        assert_eq!(got[..9], [None, Some(1), Some(1), None, None, Some(5), None, Some(7), None]);
        // A stopped turn keeps its last message.
        assert_eq!(got[9..], [None, Some(10), Some(10), None, Some(13), None]);
    }

    #[test]
    fn the_reply_a_turn_ended_with_stays_when_the_agent_goes_on_by_itself() {
        let reply = Item::Agent { text: "Started the job.".into(), at: Some(110), ends_turn: true };
        let items = vec![
            user(100),               // 0
            said("On it.", 101),     // 1
            tool(ToolKind::Run),     // 2
            reply,                   // 3
            tool(ToolKind::Read),    // 4: no message started this turn
            said("Checking.", 130),  // 5
            tool(ToolKind::Run),     // 6
            said("It passed.", 140), // 7
        ];
        assert_eq!(rows(&items, 8), [None, Some(1), Some(1), None, Some(4), Some(4), Some(4), None]);
    }

    #[test]
    fn a_bots_name_goes_once_where_its_turn_starts() {
        let mut plan = tool(ToolKind::Other);
        if let Item::Tool(tool) = &mut plan {
            tool.server = Some(ar_tools::mcp::SERVER_NAME.into());
            tool.name = "set_plan".into();
            tool.label = "set_plan".into();
        }
        let reply = Item::Agent { text: "Started the job.".into(), at: Some(110), ends_turn: true };
        let items = vec![
            user(100),            // 0
            said("On it.", 101),  // 1
            tool(ToolKind::Run),  // 2
            reply,                // 3
            tool(ToolKind::Read), // 4: a turn it took by itself
            said("Done.", 140),   // 5
            user(150),            // 6
            plan,                 // 7
            said("Planned", 160), // 8
        ];
        let at = |items: &[Item], offset, busy, ended| {
            (0..=items.len()).filter(|&at| opens_turn(items, at, offset, busy, Some(ended))).collect::<Vec<_>>()
        };
        assert_eq!(at(&items, 0, false, 9), [1, 4, 8]);
        // From the start of its turn, before it shows anything, and by itself after a reply.
        assert_eq!(at(&items[..1], 0, true, 1), [1]);
        assert_eq!(at(&items[..4], 0, true, 4), [1, 4]);
        assert_eq!(at(&items[..8], 0, true, 7), [1, 4, 8]);
        // It stays as the turn goes on, from its first word to its fold.
        for end in 2..=3 {
            assert_eq!(at(&items[..end], 0, true, 1), [1], "{end} items");
        }
        // A turn that began before what's at hand has it there.
        assert_eq!(at(&items[1..], 1, false, 8), [3, 7]);
        // Words that may be its way of saying nothing don't show: it's above what the bot is doing.
        assert_eq!(at(&[user(100), said("NO_RE", 101)], 0, true, 1), [2]);
    }

    #[test]
    fn a_row_with_notes_is_one_to_keep_open_for_whoever_reads_there() {
        let items = vec![user(100), said("On it.", 101), tool(ToolKind::Run), said("Done.", 110)];
        let folded = worked_at(&items, 2, false, Some(4)).unwrap();
        assert!(folds_notes(&items, &folded, 4));
        // A row of calls alone folded already, so nothing moves under the reader.
        let calls = vec![user(100), tool(ToolKind::Run), said("Done.", 110)];
        assert!(!folds_notes(&calls, &worked_at(&calls, 1, false, Some(3)).unwrap(), 3));
    }
}
