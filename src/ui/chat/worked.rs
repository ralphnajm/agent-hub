//! A turn's work: each run of thoughts and tool calls folds into its own row
//! ("Worked for 40s · 3 tools") that opens to them in order. What the agent
//! says shows between those rows, as it would on its own, and its reply after
//! the last. While the turn runs, its last row says so and shows the latest
//! step under it.
//!
//! In a bot's own chat, a turn that has ended folds what the bot said on the
//! way too, so only its final message shows: the one the turn ended with, the
//! last one before each message to it, and before anything else that ends a
//! turn. Cards in a message keep it shown. A turn there that answers nobody in the chat (`transcript::Turns`),
//! such as on a notice, is one row from its start: the notice's own, which says how long the work took and opens to
//! the notice's text, then all the bot did, said and showed. Every other conversation keeps what the agent said.

use std::ops::Range;
use std::path::Path;

use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, accesskit::Role, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::ChatView;
use super::items::{column, line};
use super::marks::{app_prompt_line, duration, old_task_status, render_compacted, render_thinking};
use super::tool::{Place, place, render_tool};
use super::updates::{Line, is_update, told};
use crate::runner::AppPrompt;
use crate::ui::icons::{IconName, icon};
use crate::ui::pages::open_page;
use crate::ui::sizes::{IconSize, SizeExt as _, Text, space};
use crate::ui::trail;
use ar_agents::transcript::{Answers, Elsewhere, ElsewhereTurn, Item, ToolStatus, Turns, in_silent_turn, is_no_reply};
use ar_store::ui_state::PageStep;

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
    /// In a turn there that answers nobody, what the app or another agent told the bot.
    Notice,
}

/// What folds in a bot's own chat besides a turn's steps.
#[derive(Debug, Clone, Copy)]
pub(super) struct Home<'a> {
    /// How many of the items are of turns that ended, whose notes fold.
    ended: usize,
    turns: &'a Turns,
}

impl Home<'_> {
    /// Whether the item at `index` is in a turn that doesn't answer the chat, all of which folds.
    fn folds(self, index: usize) -> bool {
        self.turns.at(index) != Answers::Chat
    }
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
fn folds_notes(items: &[Item], worked: &Worked, home: Home) -> bool {
    worked.range.clone().any(|at| !home.folds(at) && is_note(items, at, home.ended))
}

/// What the item at `index` is to the turn's work; `None` for what shows on
/// its own, which ends the run of steps before it. `home` is there in a bot's
/// own chat; elsewhere what the agent says always shows.
fn step(items: &[Item], index: usize, home: Option<Home>) -> Option<Step> {
    let folds = home.is_some_and(|home| home.folds(index));
    match items.get(index)? {
        Item::Agent { text, .. } if home.is_some() && is_no_reply(text) => Some(Step::Hidden),
        Item::Agent { .. } => {
            (folds || home.is_some_and(|home| is_note(items, index, home.ended))).then_some(Step::Note)
        }
        Item::Compacted { .. } if folds || home.is_some_and(|home| index < home.ended) => Some(Step::Compaction),
        // Questions no call waits on wait for an answer.
        Item::Tool(tool) if home.is_some() && matches!(tool.status, ToolStatus::Held(_)) => None,
        // Lines of older threads show as they are.
        item @ Item::User { text, origin, .. }
            if folds
                && (is_update(*origin) || AppPrompt::of(text, *origin).is_some())
                && old_task_status(item).is_none() =>
        {
            Some(Step::Notice)
        }
        Item::Thinking { .. } => Some(Step::Thought),
        Item::Tool(tool) => match place(tool) {
            Place::Work => Some(Step::Call),
            Place::Hidden => Some(Step::Hidden),
            // What waits for the user, and what they answered, shows in any turn.
            Place::Own if folds && tool.asked.is_none() && !matches!(tool.status, ToolStatus::Asking(_)) => {
                Some(Step::Call)
            }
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
    /// Whether it starts with what the bot was told, whose row it is.
    pub notice: bool,
    /// Where it's answered, for a turn that isn't in the chat.
    elsewhere: Option<Elsewhere>,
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
    pub fn elsewhere(turn: ElsewhereTurn) -> Self {
        let ElsewhereTurn { range, about, live } = turn;
        Self { latest: range.start, range, elsewhere: Some(about), live, notice: false, tools: 0, seconds: None }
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
/// for 3s" lines, which take less room than a row, but where it's a notice's:
/// that has a row already. `busy`: whether the agent is
/// working on a turn; `home` as for [`step`].
pub(super) fn worked_at(items: &[Item], index: usize, busy: bool, home: Option<Home>) -> Option<Worked> {
    let folds = |at| home.is_some_and(|home| home.folds(at));
    let folded = folds(index);
    // A turn that answers the chat has rows of its own.
    let step = |at| step(items, at, home).filter(|_| folds(at) == folded);
    step(index)?;
    // And each that answers nobody has one.
    let begins = |at| folded && home.is_some_and(|home| home.turns.starts_at(at));
    let start = (1..=index).rev().find(|&at| begins(at) || step(at - 1).is_none()).unwrap_or(0);
    let end = (index + 1..items.len()).find(|&at| begins(at) || step(at).is_none()).unwrap_or(items.len());
    let range = start..end;
    let (live, notice) = (busy && end == items.len(), step(start) == Some(Step::Notice));
    let tools = range.clone().filter(|&at| step(at) == Some(Step::Call)).count();
    let worked =
        tools > 0 || range.clone().any(|at| step(at) == Some(Step::Note) || notice && step(at) == Some(Step::Thought));
    // A notice's row says so from the start, and is the notice's alone if nothing came of it.
    if !(worked || notice && live) {
        return None;
    }
    let latest =
        range.clone().rev().find(|&at| matches!(step(at), Some(Step::Call | Step::Thought))).unwrap_or(end - 1);
    // From the user's message or the agent's words before it to its words after it.
    let before = match (&items[start], start.checked_sub(1).map(|at| &items[at])) {
        (Item::User { at, .. }, _) => *at,
        // When the bot went on by itself isn't known.
        _ if begins(start) => None,
        (_, Some(Item::User { at, .. } | Item::Agent { at, .. })) => *at,
        _ => None,
    };
    // Or to its last ones, which are among the steps where it answers nobody, or the message that joined it.
    let after = match (&items[end - 1], items.get(end)) {
        (Item::Agent { at, .. }, _) if folded => *at,
        (_, Some(Item::User { at, .. })) if folded && !begins(end) => *at,
        (_, Some(Item::Agent { at, .. })) => *at,
        _ => None,
    };
    let seconds = before.zip(after).and_then(|(before, after)| u64::try_from(after - before).ok());
    Some(Worked { range, notice, elsewhere: None, tools, live, latest, seconds })
}

impl ChatView {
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

    /// What folds here besides a turn's steps, in a bot's own chat.
    fn home(&self, cx: &App) -> Option<Home<'_>> {
        Some(Home { ended: self.ended(cx)?, turns: &self.turns })
    }

    /// Whether the item at `index` is in a turn of a bot's own chat that doesn't answer it.
    pub(super) fn folds(&self, index: usize, cx: &App) -> bool {
        self.home(cx).is_some_and(|home| home.folds(index))
    }

    /// The run of work the item at `index` is in here ([`worked_at`]).
    pub(super) fn worked_at(&self, index: usize, cx: &App) -> Option<Worked> {
        let transcript = self.transcript(cx);
        transcript
            .elsewhere_turn_at(index)
            .map(Worked::elsewhere)
            .or_else(|| worked_at(&transcript.items, index, transcript.busy, self.home(cx)))
    }

    /// The places in the conversation of the items in `range` the user opened
    /// work at: more than one once a turn's rows became one.
    fn opened_in(&self, range: &Range<usize>, cx: &App) -> Vec<usize> {
        let offset = self.transcript(cx).offset;
        self.worked_open.range(offset + range.start..offset + range.end).copied().collect()
    }

    /// The places of the notices in `range` the user opened while they were rows of their own, before work came of them.
    fn notices_opened_in(&self, range: &Range<usize>, cx: &App) -> impl Iterator<Item = usize> + '_ {
        let offset = self.transcript(cx).offset;
        self.updates_open.range(offset + range.start..offset + range.end).copied()
    }

    /// Whether the user opened the run of work, or find shows a match in it.
    pub(super) fn worked_is_open(&self, worked: &Worked, cx: &App) -> bool {
        let waiting = worked.elsewhere.is_some() && self.transcript(cx).items[worked.range.clone()].iter()
            .any(|item| matches!(item, Item::Tool(tool) if matches!(tool.status, ToolStatus::Asking(_) | ToolStatus::Held(_))));
        waiting
            || !self.opened_in(&worked.range, cx).is_empty()
            || self.notices_opened_in(&worked.range, cx).next().is_some()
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
        if let Some(worked) = self.worked_at(top, cx).filter(|worked| reading && worked.elsewhere.is_none())
            && !self.worked_is_open(&worked, cx)
            && self.home(cx).is_some_and(|home| folds_notes(&self.transcript(cx).items, &worked, home))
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
        let notices: Vec<usize> = self.notices_opened_in(&range, cx).collect();
        if opened.is_empty() && notices.is_empty() {
            self.worked_open.insert(self.transcript(cx).offset + range.start);
        }
        for start in opened {
            self.worked_open.remove(&start);
        }
        self.save_worked_open();
        if !notices.is_empty() {
            self.updates_open.retain(|at| !notices.contains(at));
            self.save_updates_open();
        }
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

/// What the row of a turn answered elsewhere says: its words, what it's about by name, and the page of that.
fn answered(about: Elsewhere, worked: &Worked, chat: &ChatView, cx: &App) -> (&'static str, String, PageStep) {
    let live = worked.live;
    let (id, title) = match about {
        Elsewhere::PullRequest(id) => {
            let id = ar_tasks::PullRequestId(id);
            let reviews = chat.thread(cx).reviews.read(cx);
            let key = reviews.get(id).map_or_else(|| id.to_string(), ar_tasks::PullRequest::key);
            let title = if live { "Answering your comment on" } else { "Answered your comment on" };
            return (title, key, trail::pull_request(id));
        }
        Elsewhere::Reply(id) if live => (id, "Answering in the inbox:"),
        Elsewhere::Reply(id) => {
            // One that a message in the chat, a failure or a stop took away from it didn't end there.
            let turn = chat.transcript(cx).items[worked.range.clone()].iter().rev();
            let ended = turn
                .take_while(|item| !matches!(item, Item::User { .. }))
                .any(|item| matches!(item, Item::Agent { ends_turn: true, .. }));
            (id, if ended { "Answered in the inbox:" } else { "Worked on your reply in the inbox:" })
        }
        Elsewhere::Report(id) => (id, "Sent to the inbox:"),
    };
    let id = ar_tasks::BotPostId(id);
    let workspace = chat.workspace.as_ref().and_then(gpui::WeakEntity::upgrade);
    let name = workspace.and_then(|workspace| workspace.read(cx).inbox_title(id, cx));
    (title, name.unwrap_or_else(|| "deleted".to_owned()), trail::post(id))
}

/// The row of a notice with what came of it: "Automation · Check in · Worked for 5s · 2 tools". It's named by the
/// notice, whatever comes of that.
fn render_notice(
    item: &Item,
    worked: &Worked,
    open: bool,
    view: &Entity<ChatView>,
    cx: &App,
) -> Option<impl IntoElement + use<>> {
    let Item::User { text, origin, cards, at, .. } = item else { return None };
    let shown = if let Some(prompt) = AppPrompt::of(text, *origin) {
        let (mark, label) = app_prompt_line(prompt, *at);
        Line { mark: icon(mark, IconSize::Md).flex_none().into_any_element(), label: label.into(), preview: None }
    } else {
        Line::of(cards, text, *origin, open, view, cx)
    };
    let (work, start) = (worked.label(), worked.range.start);
    let (view, range, foreground) = (view.clone(), worked.range.clone(), cx.theme().foreground);
    Some(
        line(cx)
            .id(("worked", start))
            .role(Role::Button)
            .aria_label(shown.label.clone())
            .cursor_pointer()
            .hover(move |style| style.text_color(foreground))
            .child(
                h_flex().min_w_0().child(h_flex().min_w_0().gap(space::S).children(shown.children())).child(
                    div()
                        .id(("notice-work", start))
                        .role(Role::Label)
                        .aria_value(SharedString::from(work.clone()))
                        .flex_none()
                        .child(SharedString::from(format!(" · {work}"))),
                ),
            )
            .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm).flex_none())
            .on_click(move |_, _, cx| view.update(cx, |this, cx| this.toggle_worked(range.clone(), cx))),
    )
}

/// What the bot was told, in the open row of its turn: under the row that names it, or by its own name when it came
/// into the turn.
fn render_told(item: &Item, first: bool, view: &Entity<ChatView>, cx: &App) -> Option<gpui::AnyElement> {
    let Item::User { text, origin, cards, .. } = item else { return None };
    if !is_update(*origin) || AppPrompt::of(text, *origin).is_some() {
        return None;
    }
    let name = (!first).then(|| line(cx).children(Line::of(cards, text, *origin, true, view, cx).children()));
    let told = div()
        .pb(space::S)
        .text(Text::Sm, cx)
        .line_height(Text::Sm.line(cx))
        .child(told(cards, text, *origin, view, cx));
    Some(v_flex().w_full().children(name).child(told).into_any_element())
}

/// The row a run of work folds into; the whole row opens or closes it.
fn render_header(worked: &Worked, open: bool, view: &Entity<ChatView>, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (view, range) = (view.clone(), worked.range.clone());
    let (label, title, link) = if let Some(about) = worked.elsewhere {
        let (title, name, step) = answered(about, worked, view.read(cx), cx);
        let label = format!("{title} {name}");
        let link = div()
            .id("answered-elsewhere")
            .role(Role::Link)
            .aria_label(SharedString::from(match about {
                Elsewhere::PullRequest(_) => name.clone(),
                // Else it'd be called as what it's of: an automation, say, that's listed beside it.
                Elsewhere::Reply(_) | Elsewhere::Report(_) => format!("Open {name}"),
            }))
            .min_w_0()
            .truncate()
            .cursor_pointer()
            .text_color(theme.link)
            .hover(gpui::Styled::underline)
            .child(SharedString::from(name))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                open_page(step.clone(), window, cx);
            });
        (label, title.to_owned(), Some(link))
    } else {
        let label = worked.label();
        (label.clone(), label, None)
    };
    line(cx)
        .id(("worked", worked.range.start))
        .role(Role::Button)
        .aria_label(SharedString::from(label))
        .cursor_pointer()
        .hover(|style| style.text_color(theme.foreground))
        .child(icon(IconName::Tree, IconSize::Md))
        .child(SharedString::from(title))
        .children(link)
        .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm))
        .on_click(move |_, _, cx| view.update(cx, |this, cx| this.toggle_worked(range.clone(), cx)))
}

/// The item at `index`, in the run of work `worked`: the row on its first
/// item, `above` below what comes before; the steps under it, with a line beside them, while it's open; and
/// only the latest step while it's closed and the turn runs.
pub(super) fn render(
    item: &Item,
    index: usize,
    worked: &Worked,
    above: Pixels,
    cwd: &Path,
    cx: &App,
    view: &Entity<ChatView>,
) -> gpui::AnyElement {
    let open = view.read(cx).worked_is_open(worked, cx);
    let first = index == worked.range.start;
    let shows_latest = !open && worked.elsewhere.is_none() && worked.live && index == worked.latest;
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
                Some(super::items::render_agent(text, index, view, cx))
            }
            Item::Compacted { manual, tokens_before, tokens_after } => {
                Some(render_compacted(*manual, *tokens_before, *tokens_after, cx))
            }
            Item::User { .. } => render_told(item, first, view, cx),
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
    let last = shows_latest || index + 1 == worked.range.end;
    // Notices follow each other without a space: what's open has its own.
    let below = worked.notice && last && open;
    if content.is_none() && !first {
        return div().when(below, |this| this.h(space::S)).into_any_element();
    }
    // The steps hang off a line under the row's icon, unbroken from one to the next, and start where its words do.
    let steps = content.map(|content| {
        let guide = IconSize::Md.px() / 2.;
        div()
            .ml(guide)
            .pl(space::XL - guide - px(1.))
            .border_l_1()
            .border_color(cx.theme().border)
            .when(!last, |this| this.pb(space::XS))
            .child(content)
    });
    let notice = if first && worked.notice { render_notice(item, worked, open, view, cx) } else { None };
    column(above, cx)
        .when(first && notice.is_none(), |this| this.child(render_header(worked, open, view, cx)))
        .children(notice)
        .children(steps)
        .when(below, |this| this.pb(space::S))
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

    /// The row of the item at `index` in a bot's chat, where the turns of the first `ended` items are over.
    fn at_home(items: &[Item], index: usize, ended: usize) -> Option<Worked> {
        let running = (ended < items.len()).then_some(ended);
        let turns = Turns::of(items, running);
        worked_at(items, index, running.is_some(), Some(Home { ended, turns: &turns }))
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
        (0..items.len()).map(|at| at_home(items, at, ended).map(|worked| worked.range.start)).collect()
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
        assert_eq!(at_home(&items, 1, all).unwrap().label(), "Worked for 40s · 2 tools");
        // While it runs, and in other chats, what it says shows.
        let running = [None, None, Some(2), None, Some(4), None, None];
        assert_eq!(rows(&items, 0), running);
        assert_eq!(
            (0..all).map(|at| worked_at(&items, at, false, None).map(|w| w.range.start)).collect::<Vec<_>>(),
            running
        );
        // Notes alone call no tools.
        let talk = vec![user(100), said("One moment.", 101), thought(), said("Done.", 130)];
        assert_eq!(at_home(&talk, 1, 4).unwrap().label(), "Worked for 30s");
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
    fn a_row_with_notes_is_one_to_keep_open_for_whoever_reads_there() {
        let items = vec![user(100), said("On it.", 101), tool(ToolKind::Run), said("Done.", 110)];
        let folds = |items: &[Item], at| {
            let (turns, worked) = (Turns::of(items, None), at_home(items, at, items.len()).unwrap());
            folds_notes(items, &worked, Home { ended: items.len(), turns: &turns })
        };
        assert!(folds(&items, 2));
        // A row of calls alone folded already, so nothing moves under the reader.
        let calls = vec![user(100), tool(ToolKind::Run), said("Done.", 110)];
        assert!(!folds(&calls, 1));
    }

    fn told(at: i64) -> Item {
        let origin = ar_agents::delivery::Origin::Task;
        let rewind = Some(ar_agents::transcript::Rewind::After("c".into()));
        let (attachments, images) = (Vec::new(), Vec::new());
        Item::User { text: "It's done".into(), attachments, images, rewind, origin, cards: Vec::new(), at: Some(at) }
    }

    /// [`told`], sent into the running turn.
    fn told_meanwhile(at: i64) -> Item {
        let mut item = told(at);
        if let Item::User { rewind, .. } = &mut item {
            *rewind = None;
        }
        item
    }

    fn last(text: &str, at: i64) -> Item {
        Item::Agent { text: text.into(), at: Some(at), ends_turn: true }
    }

    #[test]
    fn a_turn_that_answers_nobody_is_its_notices_row_with_its_words() {
        let cards = "```agent-hub-cards\n{}\n```";
        let mut items = vec![
            user(100),               // 0
            last("Sure.", 101),      // 1
            told(200),               // 2
            said(cards, 201),        // 3
            tool(ToolKind::Run),     // 4
            told_meanwhile(210),     // 5
            last("It passes.", 230), // 6
            told(300),               // 7: right after, a row of its own
            last("Noted.", 301),     // 8
            thought(),               // 9: by itself
            last("And this.", 400),  // 10
        ];
        let own = |at| Some(at);
        assert_eq!(
            rows(&items, 11),
            [None, None, own(2), own(2), own(2), own(2), own(2), own(7), own(7), own(9), own(9)]
        );
        let row = at_home(&items, 5, 11).unwrap();
        assert_eq!((row.range.clone(), row.notice, row.label()), (2..7, true, "Worked for 30s · 1 tool".to_owned()));
        // How long it worked by itself isn't known.
        let itself = at_home(&items, 10, 11).unwrap();
        assert_eq!((itself.notice, itself.label()), (false, "Worked".to_owned()));
        // An error shows under it.
        items.truncate(8);
        items.extend([said("Noting.", 301), Item::Error { text: "Limit".into(), hint: None, detail: None }]);
        assert_eq!(rows(&items, 10)[7..], [own(7), own(7), None]);
        // The user's message in it has the rest show, in rows of its own.
        items.truncate(5);
        items.extend([user(210), tool(ToolKind::Run), last("Yours passes.", 220)]);
        assert_eq!(rows(&items, 8)[2..], [own(2), own(2), own(2), None, own(6), None]);
        assert_eq!(at_home(&items, 2, 8).unwrap().label(), "Worked for 10s · 1 tool");
        // Other chats show it all.
        assert_eq!((worked_at(&items, 2, false, None), worked_at(&items, 3, false, None)), (None, None));
    }

    #[test]
    fn a_notices_row_is_the_same_from_its_start_to_its_end() {
        let mut items = vec![user(100), last("Sure.", 101), told(200)];
        let row = |items: &[Item]| at_home(items, 2, 2).map(|row| (row.range.clone(), row.notice, row.label()));
        assert_eq!(row(&items), Some((2..3, true, "Working…".to_owned())));
        items.push(thought());
        assert_eq!(row(&items), Some((2..4, true, "Working…".to_owned())));
        items.push(tool(ToolKind::Run));
        assert_eq!(row(&items), Some((2..5, true, "Working… · 1 tool".to_owned())));
        // With nothing to do and nothing to say, it's the notice alone.
        items.truncate(3);
        assert_eq!(at_home(&items, 2, 3), None);
        items.push(last("NO_REPLY", 203));
        assert_eq!((at_home(&items, 2, 4), at_home(&items, 3, 4)), (None, None));
        // A thought is work too, in the row there is.
        items.insert(3, thought());
        assert_eq!(at_home(&items, 3, 5).unwrap().label(), "Worked for 3s");
        // What waits for the user is outside it.
        let mut asking = tool(ToolKind::Run);
        if let Item::Tool(tool) = &mut asking {
            tool.asked = Some(ar_agents::transcript::Asked { questions: Vec::new(), answers: None });
        }
        items.splice(4.., [tool(ToolKind::Run), asking, last("Skipped, then.", 220)]);
        assert_eq!(rows(&items, 7)[2..], [Some(2), Some(2), Some(2), None, Some(6)]);
    }
}
