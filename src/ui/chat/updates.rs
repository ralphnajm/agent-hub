//! What the app and other agents tell a thread's agent: one line each that says
//! what it is ("Automation · Check in"), and opens to what the agent was told.

use std::borrow::Cow;
use std::sync::LazyLock;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, accesskit::Role, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::text::{SelectionFormat, TextView};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use regex::Regex;

use super::ChatView;
use super::items::line;
use super::links::{chat_links, link_markdown};
use super::marks::opened;
use crate::ui::avatar::BotAvatar;
use crate::ui::hover_card::hover_link;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, RowHeight, space};
use ar_agents::delivery::{MessageCard, Origin};
use ar_tasks::{TaskId, ThreadRef};

pub(super) fn is_update(origin: Origin) -> bool {
    matches!(
        origin,
        Origin::Thread
            | Origin::Task
            | Origin::App
            | Origin::Automation { .. }
            | Origin::Command
            | Origin::Worker
            | Origin::ReviewRound
    )
}

// IDs have a hexadecimal millisecond timestamp, process and counter. Match
// old envelopes as well as IDs quoted in new agent-facing bodies.
static THREAD_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[0-9a-f]{9,}-[0-9a-f]+-[0-9a-f]+\b").expect("thread id regex"));

/// Older transcript entries predate display cards. Recover the source from
/// the envelope when it still exists and omit the agent's routing preamble.
fn legacy_card(text: &str, origin: Origin, view: &Entity<ChatView>, cx: &App) -> MessageCard {
    let workspace = view.read(cx).workspace.as_ref().and_then(gpui::WeakEntity::upgrade);
    let workspace = workspace.as_ref().map(|workspace| workspace.read(cx));
    if matches!(origin, Origin::Thread | Origin::Worker) {
        let (header, body) = text.split_once("\n\n").unwrap_or((text, ""));
        let display = match header.split_whitespace().next() {
            Some("Message" | "Reply") if !body.is_empty() => body,
            _ => text,
        };
        let display = display
            .split_once("\n\nYour reply (what you say when this turn ends)")
            .or_else(|| display.split_once("\n\nIt doesn't wait for a reply; use thread_send"))
            .map_or(display, |(body, _)| body)
            .to_owned();
        if let Some(workspace) = workspace
            && let Some(thread) = THREAD_ID.find(header).and_then(|id| workspace.message_thread(id.as_str()))
        {
            return workspace.thread_card(&thread, display);
        }
        return MessageCard { title: "Chat update".into(), text: display, source: None };
    }
    if origin == Origin::Task {
        let id = text.split_whitespace().take(4).find_map(|word| TaskId::named(word.trim_end_matches(':')));
        if let (Some(workspace), Some(id)) = (workspace, id) {
            return workspace.task_card(id, text.to_owned());
        }
    }
    MessageCard { title: "Agent Hub".into(), text: text.to_owned(), source: None }
}

/// "2 updates: AH-315, AH-313": how many a batch has, and what each is from,
/// a ticket by its key.
fn batch_label(cards: &[MessageCard]) -> String {
    let mut names: Vec<String> = Vec::new();
    for card in cards {
        let name = card.title.split_once(" · ").map_or(card.title.as_str(), |(key, _)| key);
        let name = THREAD_ID.replace_all(name, "Chat").into_owned();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let count = if cards.len() == 1 { "1 update".to_owned() } else { format!("{} updates", cards.len()) };
    format!("{count}: {}", names.join(", "))
}

/// What a run of an automation is called in the conversation, by what it told
/// its bot: "Automation · Check in".
fn automation_label(text: &str) -> Option<String> {
    static RUN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^Automation \S+ \((.+?)\)(?:: | made task )").expect("automation regex"));
    Some(format!("Automation · {}", RUN.captures(text)?.get(1)?.as_str()))
}

/// What the line of one update says: an automation by its name, else the
/// card's title, with what came of it when the card says that apart from what
/// the agent was told (a command: "npm test ended · Exited (0)").
fn label(card: &MessageCard, text: &str) -> String {
    let title = THREAD_ID.replace_all(&card.title, "Chat");
    if card.source.is_some() {
        return title.into_owned();
    }
    if let Some(label) = automation_label(text) {
        return label;
    }
    let outcome = card.text.trim();
    if outcome.is_empty() || outcome.contains('\n') || outcome == text.trim() {
        title.into_owned()
    } else {
        format!("{title} · {outcome}")
    }
}

/// The first line of what another agent wrote, beside its name, without its Markdown.
fn first_words(text: &str) -> Option<String> {
    let first = text.trim().split("\n\n").next().unwrap_or_default();
    Some(crate::ui::pull_request::comment_preview(first)).filter(|words| !words.is_empty())
}

impl ChatView {
    /// Whether the user opened the updates at `index`, or find has a match in them.
    fn update_is_open(&self, index: usize, cx: &App) -> bool {
        self.updates_open.contains(&(self.transcript(cx).offset + index)) || self.find_item() == Some(index)
    }

    /// Opens or closes the updates at `index`, as the thread keeps it: by its
    /// place in the conversation.
    fn toggle_update(&mut self, index: usize, cx: &mut Context<Self>) {
        let item = self.transcript(cx).offset + index;
        if !self.updates_open.remove(&item) {
            self.updates_open.insert(item);
        }
        self.save_updates_open();
        self.remeasure(index, cx);
    }

    /// Keeps which updates are open with the app's UI state.
    pub(super) fn save_updates_open(&self) {
        let (id, open) = (self.id.clone(), self.updates_open.clone());
        crate::ui::places::store().update_debounced(|state| {
            if open.is_empty() {
                state.updates_open.remove(&id);
            } else {
                state.updates_open.insert(id, open);
            }
        });
    }
}

/// The mark of who or what an update is from: a bot writing from its own chat
/// as itself, a worker as its agent, the rest by what it is.
fn mark(card: &MessageCard, text: &str, origin: Origin, chat: &ChatView, cx: &App) -> AnyElement {
    let size = IconSize::Md;
    if let Some(source) = &card.source {
        if let Some(bot) = crate::ui::avatar::bot_of_chat(&source.thread, cx) {
            return BotAvatar::new(bot, size.px()).into_any_element();
        }
        let (mark, _) = chat.catalog.read(cx).face(source.agent, source.model.as_deref());
        return mark.size(size.px()).flex_none().into_any_element();
    }
    let glyph = match origin {
        _ if automation_label(text).is_some() => IconName::Clock,
        Origin::Command => IconName::Terminal,
        Origin::Task => IconName::Kanban,
        Origin::ReviewRound => IconName::GitPullRequest,
        // A command's end, as a thread that isn't a bot's is told of it.
        _ if text.starts_with("Your ") && card.title.ends_with(" ended") => IconName::Terminal,
        _ => IconName::Inbox,
    };
    icon(glyph, size).flex_none().into_any_element()
}

/// The cards of a message to the agent, and whether it's a batch in a bot's own chat.
fn cards_of<'a>(
    cards: &'a [MessageCard],
    text: &str,
    origin: Origin,
    view: &Entity<ChatView>,
    cx: &App,
) -> (Cow<'a, [MessageCard]>, bool) {
    if cards.is_empty() {
        return (Cow::Owned(vec![legacy_card(text, origin, view, cx)]), false);
    }
    (Cow::Borrowed(cards), ar_agents::delivery::is_batch(text, cards) && view.read(cx).thread(cx).is_bot_home())
}

/// What the line of a message to the agent shows: its mark, what it's called, and the first words of one another
/// agent wrote, while it's closed.
pub(super) struct Line {
    pub mark: AnyElement,
    pub label: SharedString,
    pub preview: Option<SharedString>,
}

impl Line {
    pub fn of(
        cards: &[MessageCard],
        text: &str,
        origin: Origin,
        open: bool,
        view: &Entity<ChatView>,
        cx: &App,
    ) -> Self {
        let (cards, batch) = cards_of(cards, text, origin, view, cx);
        let (label, mark, preview) = match &cards[..] {
            [card] if !batch => {
                let written = matches!(origin, Origin::Thread | Origin::Worker) && !open;
                let preview = first_words(&card.text).filter(|_| written);
                (label(card, text), mark(card, text, origin, view.read(cx), cx), preview)
            }
            cards => (batch_label(cards), icon(IconName::Inbox, IconSize::Md).into_any_element(), None),
        };
        Self { mark, label: label.into(), preview: preview.map(SharedString::from) }
    }

    /// Its parts, in a row as wide as it may be.
    pub fn children(self) -> impl Iterator<Item = AnyElement> {
        let named = div().min_w_0().truncate().when(self.preview.is_some(), gpui::Styled::flex_none).child(self.label);
        let preview = self.preview.map(|preview| div().min_w_0().truncate().child(preview).into_any_element());
        [self.mark, named.into_any_element()].into_iter().chain(preview)
    }
}

/// What the agent was told by a message, all of it, unless its parts say where they're from.
pub(super) fn told(cards: &[MessageCard], text: &str, origin: Origin, view: &Entity<ChatView>, cx: &App) -> AnyElement {
    let (cards, batch) = cards_of(cards, text, origin, view, cx);
    let parts: Vec<AnyElement> = if !batch && cards.iter().all(|card| card.source.is_none()) {
        vec![body(text, 0, view, cx)]
    } else {
        cards.iter().enumerate().map(|(number, card)| render_part(card, number, text, origin, view, cx)).collect()
    };
    v_flex().w_full().gap(space::M).children(parts).into_any_element()
}

/// The updates of one message to the agent: one line, which the whole of it
/// opens to what the agent was told.
pub(super) fn render(
    cards: &[MessageCard],
    text: &str,
    origin: Origin,
    index: usize,
    view: &Entity<ChatView>,
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let open = view.read(cx).update_is_open(index, cx);
    let shown = Line::of(cards, text, origin, open, view, cx);
    let toggle = view.clone();
    let header = line(cx)
        .id(("update", index))
        .role(Role::Button)
        .aria_label(shown.label.clone())
        .cursor_pointer()
        .hover(|style| style.text_color(theme.foreground))
        .children(shown.children())
        .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm).flex_none())
        .on_click(move |_, _, cx| toggle.update(cx, |chat, cx| chat.toggle_update(index, cx)));
    v_flex().w_full().child(header).when(open, |this| {
        this.child(opened(cx).text_color(theme.foreground).child(told(cards, text, origin, view, cx)))
    })
}

/// One of the updates that came together: where it's from, which opens that, and what it says.
fn render_part(
    card: &MessageCard,
    number: usize,
    text: &str,
    origin: Origin,
    view: &Entity<ChatView>,
    cx: &App,
) -> AnyElement {
    let chat = view.read(cx);
    let title = SharedString::from(THREAD_ID.replace_all(&card.title, "Chat").into_owned());
    let label = h_flex()
        .min_w_0()
        .gap(space::S)
        .child(mark(card, text, origin, chat, cx))
        .child(div().min_w_0().truncate().child(title.clone()));
    // Where its source leads: a bot's worker to its ticket; plain text when nowhere.
    let link = card.source.as_ref().zip(chat.workspace.clone()).and_then(|(source, workspace)| {
        let source = ThreadRef { repo: source.repo.clone(), id: source.thread.clone() };
        let target = workspace.upgrade()?.read(cx).thread_target(&source, cx)?;
        Some((source, target, workspace))
    });
    let header = if let Some((source, target, workspace)) = link {
        let button = Button::new(("update-source", number))
            .link()
            .small()
            .h(RowHeight::Preview.px(cx))
            .px_0()
            .max_w_full()
            .accessibility_label(title)
            .child(label)
            .on_click(move |_, window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.open_linked_thread(&source, window, cx));
            });
        hover_link(("update-source-card", number), target, button).max_w_full().into_any_element()
    } else {
        label.max_w_full().min_h(RowHeight::Preview.px(cx)).text_color(cx.theme().muted_foreground).into_any_element()
    };
    v_flex().w_full().items_start().child(header).child(body(&card.text, number, view, cx)).into_any_element()
}

/// What an update says, with its links.
fn body(text: &str, number: usize, view: &Entity<ChatView>, cx: &App) -> AnyElement {
    let text = THREAD_ID.replace_all(text.trim(), "the chat");
    let folder = view.read(cx).folder.read(cx);
    let text = link_markdown(&text, folder.path(), |_| false, &crate::tasks::hosted_keys(cx));
    let text = TextView::markdown(("update-body", number), SharedString::from(text));
    let markdown = chat_links(text.markdown_extensions(super::links::extensions()), view)
        .selectable(true)
        .selection_format(SelectionFormat::Plain);
    div().w_full().child(markdown).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_says_what_it_is_from_and_what_came_of_it() {
        let card = |title: &str, text: &str| MessageCard { title: title.into(), text: text.into(), source: None };
        let told = "Automation a1 (Check in (daily)): Time to check in\n\nIt was set for 09:00.";
        assert_eq!(label(&card("Agent Hub", told), told), "Automation · Check in (daily)");
        let made = "Automation a2 (Triage) made task AH-3: Sort the bugs";
        assert_eq!(label(&card("Agent Hub", made), made), "Automation · Triage");
        // What a command wrote is in what the agent was told.
        let ended = "Your command p1 ended: Exited (0), after 3s.\n\n```\nmake\n```";
        assert_eq!(label(&card("make ended", "Exited (0)"), ended), "make ended · Exited (0)");
        assert_eq!(label(&card("AH-1 · Fix it", "Start on it."), "Start on it."), "AH-1 · Fix it");
        // It isn't an automation's because it speaks of one.
        assert_eq!(automation_label("Automation a1 (Check in) ran 20 times in an hour"), None);
    }

    #[test]
    fn what_another_agent_wrote_starts_with_its_first_words() {
        let text = "Open [the review](agent-hub://review/r1), **please**.\n\n- It waits.";
        assert_eq!(first_words(text), Some("Open the review, please.".into()));
        assert_eq!(first_words("  \n"), None);
    }

    #[test]
    fn a_batch_names_what_its_updates_are_from_once() {
        let card = |title: &str| MessageCard { title: title.into(), text: String::new(), source: None };
        let cards = [card("AH-315 · Quiet rows"), card("AH-313 · Names"), card("AH-315 · Quiet rows")];
        assert_eq!(batch_label(&cards), "3 updates: AH-315, AH-313");
        assert_eq!(batch_label(&[card("Fix the login · again")]), "1 update: Fix the login");
        // Another bot's message goes in the same row, by its name.
        assert_eq!(batch_label(&[card("AH-313 · Names"), card("Hubie")]), "2 updates: AH-313, Hubie");
    }
}
