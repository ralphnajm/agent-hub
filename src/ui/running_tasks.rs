//! The sessions a bot has at work, from its thread: a pill centered above the
//! message box that counts them by what they do ("2 working · 1 paused") and
//! opens a panel of them. Each row shows the session's ticket (its thread's
//! title when it has none), its agent, what it's doing and for how long, the
//! working ones first. Clicking a row or pressing Enter on the highlighted row
//! opens its ticket, or its thread to read.

use gpui::{
    AnyElement, Context, FocusHandle, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::Button;
use gpui_component::popover::Popover;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, tooltip::Tooltip, v_flex};

use super::bot_work::agents_working;
use super::conversations::state_mark;
use super::hover_card::{HoverCardExt as _, Target as Link};
use super::trail;
use super::work_state::{Standing, WorkState};
use super::workspace::WorkspaceView;
use crate::clock::now;
use crate::ui::icons::{IconName, icon};
use crate::ui::orb::orb;
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_orbs::{OrbSize, OrbState};
use ar_store::threads::ThreadState;
use ar_store::ui_state::PageStep;
use ar_tasks::{TaskId, ThreadRef};

/// The panel of a bot's sessions at work: whether it's open, the row the keys
/// are on, and where they go while it's open.
pub(super) struct RunningPanel {
    open: bool,
    highlighted: usize,
    focus: FocusHandle,
}

impl RunningPanel {
    pub(super) fn new(cx: &mut gpui::App) -> Self {
        Self { open: false, highlighted: 0, focus: cx.focus_handle() }
    }
}

/// One session at work as its row shows it.
struct Row {
    thread: ThreadRef,
    /// The ticket it's on, or was last: its id and what shows of it, its key on its host if
    /// it's hosted, else `AH-N`.
    ticket: Option<(TaskId, String)>,
    /// Its ticket's title, or its own without one.
    title: String,
    /// The logo and name of what it runs on.
    face: (gpui_component::Icon, String),
    doing: WorkState,
    /// When its thread started, in Unix seconds.
    since: i64,
}

/// What the pill counts, in its order, and the word for each.
const COUNTED: [(Standing, &str); 3] =
    [(Standing::Running, "working"), (Standing::Waiting, "waiting"), (Standing::Paused, "paused")];

/// The pill's label for sessions standing as `standings` (in any order): how
/// many agents work, then how many wait or are paused; "All paused" when they
/// all stand alike and none works.
fn summary(standings: &[Standing]) -> String {
    let counts: Vec<(Standing, &str, usize)> = COUNTED
        .into_iter()
        .map(|(kind, word)| (kind, word, standings.iter().filter(|standing| **standing == kind).count()))
        .filter(|(.., count)| *count > 0)
        .collect();
    match counts.as_slice() {
        [] => String::new(),
        [(Standing::Running, _, count)] => agents_working(*count),
        [(_, word, 1)] => format!("1 agent {word}"),
        [(_, word, _)] => format!("All {word}"),
        parts => parts.iter().map(|(_, word, count)| format!("{count} {word}")).collect::<Vec<_>>().join(" · "),
    }
}

impl WorkspaceView {
    /// The sessions bot `bot` has at work, as the panel's rows show them:
    /// working first, then waiting on someone, then paused.
    fn running_rows(&self, bot: &str, cx: &gpui::App) -> Vec<Row> {
        let mut rows: Vec<Row> = self
            .bot_sessions(bot, cx)
            .into_iter()
            .filter_map(|(thread, doing)| {
                let meta = self.workspace.thread(&thread.repo, &thread.id);
                let runner = self.runners.get(&thread.id).map(|runner| runner.read(cx));
                let agent = runner.and_then(crate::runner::ThreadRunner::agent_kind).or(meta.map(|meta| meta.agent))?;
                let model = meta.and_then(|meta| meta.model.as_deref());
                let face = self.thread_face(&thread.id, agent, model, cx);
                let task = self.tasks.tasks().ticket_of(&thread);
                let title = task.map(|task| &task.title).or(meta.map(|meta| &meta.title)).cloned().unwrap_or_default();
                let since = meta.map_or_else(now, |meta| meta.created);
                Some(Row { ticket: task.map(|task| (task.id, task.key())), thread, title, face, doing, since })
            })
            .collect();
        // Those without a ticket last, and always in the same order.
        rows.sort_by(|a, b| {
            let order =
                |row: &Row| (row.doing.standing(), row.ticket.is_none(), row.ticket.as_ref().map(|(id, _)| *id));
            order(a).cmp(&order(b)).then_with(|| a.thread.id.cmp(&b.thread.id))
        });
        rows
    }

    /// The pill above the message box of bot `bot`'s thread while it has
    /// sessions at work, counting them by what they do and opening the panel
    /// of them.
    pub(super) fn render_running_tasks(&mut self, bot: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        // The same sessions the bot's row counts ([`Self::bot_work`]).
        let standings: Vec<Standing> = self.bot_sessions(bot, cx).iter().map(|(_, state)| state.standing()).collect();
        let Some(&first) = standings.iter().min() else {
            self.running.open = false;
            return None;
        };
        let theme = cx.theme().clone();
        let label = summary(&standings);
        // The running animation while any works, else the mark of the most pressing state.
        let mark = match first {
            Standing::Running => {
                orb("running-tasks-orb", OrbState::Working, OrbSize::Small).tint(theme.primary).into_any_element()
            }
            Standing::Waiting => icon(IconName::CircleAlert, IconSize::Sm).text_color(theme.warning).into_any_element(),
            // An idle one isn't counted.
            Standing::Paused | Standing::Idle => {
                let (glyph, color, _) = state_mark(ThreadState::Paused, cx);
                icon(glyph, IconSize::Sm).text_color(color).into_any_element()
            }
        };
        let trigger = Button::new("running-tasks")
            .small()
            .outline()
            .rounded_full()
            .bg(theme.popover)
            .shadow_md()
            .accessibility_label(label.clone())
            .child(
                h_flex().gap_1p5().text(Text::Sm, cx).child(mark).child(SharedString::from(label)).child(
                    icon(if self.running.open { IconName::ChevronDown } else { IconName::ChevronUp }, IconSize::Sm)
                        .text_color(theme.muted_foreground),
                ),
            );
        let (view, changed) = (cx.entity(), cx.entity());
        let bot = bot.to_owned();
        Some(
            Popover::new("running-tasks-panel")
                .anchor(gpui::Anchor::BottomCenter)
                .p_1()
                .open(self.running.open)
                .track_focus(&self.running.focus)
                .on_open_change(move |open, _, cx| {
                    changed.update(cx, |this, cx| {
                        this.running.open = *open;
                        this.running.highlighted = 0;
                        cx.notify();
                    });
                })
                .trigger(trigger)
                .content(move |_, _, cx| view.update(cx, |this, cx| this.render_running_panel(&bot, cx)))
                .into_any_element(),
        )
    }

    /// The panel of bot `bot`'s sessions at work, a row each.
    fn render_running_panel(&mut self, bot: &str, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.running_rows(bot, cx);
        self.running.highlighted = self.running.highlighted.min(rows.len().saturating_sub(1));
        let elements: Vec<AnyElement> =
            rows.into_iter().enumerate().map(|(index, row)| self.render_running_row(index, row, cx)).collect();
        let bot = bot.to_owned();
        v_flex()
            .id("running-tasks-list")
            .track_focus(&self.running.focus)
            .w(px(420.))
            .max_h(px(360.))
            .overflow_y_scroll()
            .gap_0p5()
            .text(Text::Sm, cx)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if this.running_key(&bot, event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .children(elements)
            .into_any_element()
    }

    /// Up and Down move between the rows, Enter opens what the highlighted one leads to.
    fn running_key(&mut self, bot: &str, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if event.keystroke.modifiers != gpui::Modifiers::default() {
            return false;
        }
        let count = self.running_rows(bot, cx).len();
        match event.keystroke.key.as_str() {
            "up" => self.running.highlighted = self.running.highlighted.saturating_sub(1),
            "down" => self.running.highlighted = (self.running.highlighted + 1).min(count.saturating_sub(1)),
            "enter" => {
                if let Some(row) = self.running_rows(bot, cx).get(self.running.highlighted) {
                    self.open_session(&row.thread, row.ticket.as_ref().map(|(id, _)| *id), window, cx);
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Opens the session in `thread`: its ticket, else the thread itself, to read.
    fn open_session(
        &mut self,
        thread: &ThreadRef,
        ticket: Option<TaskId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.running.open = false;
        match ticket {
            Some(id) => self.open_page(trail::ticket(id), window, cx),
            None => self.open_page(PageStep::Thread(trail::chat_ref(thread)), window, cx),
        }
        cx.notify();
    }

    fn render_running_row(&self, index: usize, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (mark, color) = self.work_mark(format!("running-orb-{}", row.thread.id), &row.doing, IconSize::Sm, cx);
        // Who paused it and why, which its page has in a tooltip.
        let word = match &row.doing {
            WorkState::Paused(Some(pause)) => pause.label().into(),
            state => state.word(now()),
        };
        let (ticket, key) = row.ticket.unzip();
        let (name, link, tip) = match (ticket, &key) {
            (Some(id), Some(key)) => (format!("Open {key} · {}", row.title), Link::Ticket(id), "Open ticket"),
            _ => (format!("Open {}", row.title), Link::Thread(row.thread.clone()), "Open thread"),
        };
        let thread = row.thread;
        let highlighted = index == self.running.highlighted;
        h_flex()
            .id(("running-task", index))
            .role(gpui::Role::Button)
            .aria_label(name)
            .hover_card(link)
            .px_2()
            .py_1p5()
            .gap_2()
            .rounded_md()
            .cursor_pointer()
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .when(highlighted, |row| row.bg(theme.accent))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.running.highlighted != index {
                    this.running.highlighted = index;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_session(&thread, ticket, window, cx);
            }))
            .child(div().flex_none().w(IconSize::Md.px()).flex().justify_center().child(mark))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .children(key.map(|key| {
                                div()
                                    .flex_none()
                                    .text(Text::Xs, cx)
                                    .text_color(theme.muted_foreground)
                                    .child(SharedString::from(key))
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(SharedString::from(row.title)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text(Text::Xs, cx)
                                    .text_color(theme.muted_foreground)
                                    .child(SharedString::from(running_for(now() - row.since))),
                            ),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_1()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(row.face.0.size(IconSize::Sm.px()).flex_none())
                            .child(div().min_w_0().truncate().child(SharedString::from(row.face.1)))
                            .child(div().flex_none().child("·"))
                            .child(div().flex_none().text_color(color).child(word)),
                    ),
            )
            .into_any_element()
    }
}

/// How long something has been running, `seconds` of it, the short way:
/// under a minute, minutes, then hours and days with the next unit down.
fn running_for(seconds: i64) -> String {
    let minutes = seconds.max(0) / 60;
    match minutes {
        0 => "<1m".to_owned(),
        1..60 => format!("{minutes}m"),
        60..1_440 if minutes % 60 == 0 => format!("{}h", minutes / 60),
        60..1_440 => format!("{}h {}m", minutes / 60, minutes % 60),
        _ if minutes / 60 % 24 == 0 => format!("{}d", minutes / 1_440),
        _ => format!("{}d {}h", minutes / 1_440, minutes / 60 % 24),
    }
}

#[cfg(test)]
mod tests {
    use super::{Standing, running_for, summary};

    #[test]
    fn the_summary_counts_what_the_agents_do() {
        use Standing::{Paused, Running, Waiting};
        assert_eq!(summary(&[]), "");
        assert_eq!(summary(&[Running]), "1 agent working");
        assert_eq!(summary(&[Running, Running]), "2 agents working");
        assert_eq!(summary(&[Paused, Running, Running]), "2 working · 1 paused");
        assert_eq!(summary(&[Paused, Waiting, Running]), "1 working · 1 waiting · 1 paused");
        assert_eq!(summary(&[Paused, Paused, Paused]), "All paused");
        assert_eq!(summary(&[Waiting, Waiting]), "All waiting");
        assert_eq!(summary(&[Paused]), "1 agent paused");
        assert_eq!(summary(&[Waiting]), "1 agent waiting");
    }

    #[test]
    fn running_time_reads_short() {
        assert_eq!(running_for(-5), "<1m");
        assert_eq!(running_for(59), "<1m");
        assert_eq!(running_for(60), "1m");
        assert_eq!(running_for(59 * 60 + 59), "59m");
        assert_eq!(running_for(3_600), "1h");
        assert_eq!(running_for(3_600 + 5 * 60), "1h 5m");
        assert_eq!(running_for(86_400), "1d");
        assert_eq!(running_for(2 * 86_400 + 3 * 3_600 + 59), "2d 3h");
    }
}
