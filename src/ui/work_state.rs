//! What a thread is at, in one shape: a ticket's (its worker's, or its planner's while the plan
//! is being made) on its card and its page, and a bot's sessions in the pill above its message
//! box. And the page's Work row, which holds Pause and Resume.

use gpui::{
    AnyElement, App, Context, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, tooltip::Tooltip};

use super::conversations::state_mark;
use super::task_detail::property_row;
use super::workspace::WorkspaceView;
use crate::clock::now;
use crate::runner::{RETRY_ATTEMPTS, ThreadRunner};
use crate::ui::chat::activity_orb;
use crate::ui::icons::{IconName, icon};
use crate::ui::orb::orb;
use crate::ui::sizes::IconSize;
use crate::usage::clock_time;
use ar_agents::delivery::{BotNotice, NoticeKind, Origin};
use ar_agents::transcript::{Activity, Item};
use ar_orbs::{OrbSize, OrbState};
use ar_store::threads::{Pause, PausedBy, ThreadMeta, ThreadState};
use ar_tasks::{Assignee, Task, TaskId, ThreadRef};

/// What a thread is doing now.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum WorkState {
    /// The agent works: the orb and the word for what it's at.
    Working(OrbState, &'static str),
    /// Its turn ended with work running in the background.
    Background,
    /// It waits on the bot, named, to answer what it asked.
    OnBot(String),
    /// It waits on the operator to answer what it asked.
    OnYou,
    /// Someone paused it, or its agent's usage limit did.
    Paused(Option<Pause>),
    /// Its turn failed on a passing error: the app tries again by itself.
    Retrying,
    /// Its turn ended with an error.
    Failed,
    /// Its turn was cut off.
    Stopped,
    /// Its agent is stopped and waits on nobody.
    Idle,
}

/// Where a ticket's work stands, for the pill's summary and its panel's order: the ones that
/// matter most first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Standing {
    /// Its agent works.
    Running,
    /// It waits on someone: the user or a bot.
    Waiting,
    /// A usage limit or someone paused it.
    Paused,
    /// Its agent is stopped and waits on nobody.
    Idle,
}

/// A thread as [`WorkState::of`] reads it: its runner's word, or its saved record's.
#[derive(Debug, Default)]
struct Seen {
    state: ThreadState,
    pause: Option<Pause>,
    activity: Option<Activity>,
    background: bool,
    /// Whom what it asks waits on, while it asks something.
    asks: Option<Asked>,
}

#[derive(Debug)]
enum Asked {
    Bot(String),
    Operator,
}

/// What the Work row's button does.
#[derive(Debug, PartialEq, Eq)]
enum Control {
    Pause,
    Resume,
    /// Neither applies, and why.
    Off(&'static str),
}

impl WorkState {
    fn of(seen: Seen) -> Self {
        // Someone's pause holds from the moment they ask, while the turn it stops still ends.
        if seen.state == ThreadState::Paused || seen.pause.as_ref().is_some_and(|pause| !pause.is_limit()) {
            return Self::Paused(seen.pause);
        }
        match (seen.asks, seen.state) {
            (Some(Asked::Bot(name)), _) => Self::OnBot(name),
            (Some(Asked::Operator), _) => Self::OnYou,
            (None, ThreadState::Running) => {
                let (orb, word) = seen.activity.map_or((OrbState::Working, "Working"), activity_orb);
                Self::Working(orb, word)
            }
            (None, ThreadState::Retrying) => Self::Retrying,
            (None, ThreadState::Failed) => Self::Failed,
            (None, ThreadState::Interrupted) => Self::Stopped,
            (None, _) if seen.background => Self::Background,
            (None, _) => Self::Idle,
        }
    }

    pub(super) fn standing(&self) -> Standing {
        match self {
            Self::Working(..) | Self::Background | Self::Retrying => Standing::Running,
            Self::OnBot(_) | Self::OnYou | Self::Failed | Self::Stopped => Standing::Waiting,
            Self::Paused(_) => Standing::Paused,
            Self::Idle => Standing::Idle,
        }
    }

    /// Whether its agent is in the middle of something, also while that waits for an answer or
    /// is paused.
    pub(super) fn at_work(&self) -> bool {
        match self {
            Self::Working(..) | Self::Background | Self::Retrying | Self::OnBot(_) | Self::OnYou | Self::Paused(_) => {
                true
            }
            Self::Failed | Self::Stopped | Self::Idle => false,
        }
    }

    /// The state in a word or two, at `now`.
    pub(super) fn word(&self, now: i64) -> SharedString {
        match self {
            Self::Working(_, word) => (*word).into(),
            Self::Background => "Running in background".into(),
            Self::OnBot(name) => format!("Waiting on {name}").into(),
            Self::OnYou => "Waiting on you".into(),
            Self::Paused(pause) => pause
                .as_ref()
                .and_then(|pause| pause.until)
                .filter(|until| *until > now)
                .map_or_else(|| "Paused".into(), |until| format!("Paused until {}", clock_time(until, now)).into()),
            Self::Retrying => "Retrying".into(),
            Self::Failed => "Failed".into(),
            Self::Stopped => "Stopped".into(),
            Self::Idle => "Idle".into(),
        }
    }

    fn control(&self) -> Control {
        match self {
            Self::Paused(_) => Control::Resume,
            Self::Working(..) | Self::Background | Self::OnBot(_) | Self::OnYou | Self::Retrying => Control::Pause,
            Self::Failed => Control::Off("Nothing to pause: the agent failed"),
            Self::Stopped => Control::Off("Nothing to pause: the agent was stopped"),
            Self::Idle => Control::Off("Nothing to pause: the agent is idle"),
        }
    }
}

impl WorkspaceView {
    /// What the work on `task` is at, while it's open and a thread works on it or plans it.
    pub(super) fn work_state(&self, task: &Task, cx: &App) -> Option<WorkState> {
        let thread = task.work_thread().filter(|_| task.is_open())?;
        Some(match self.runners.get(&thread.id) {
            Some(runner) => Self::loaded_work_state(runner.read(cx), cx),
            None => self
                .workspace
                .thread(&thread.repo, &thread.id)
                .map_or(WorkState::Idle, |meta| self.saved_work_state(meta, cx)),
        })
    }

    /// What the thread saved as `meta`, which isn't loaded, is at.
    pub(super) fn saved_work_state(&self, meta: &ThreadMeta, cx: &App) -> WorkState {
        let state = self.thread_state(meta, cx);
        // A saved pause may be past: the state says whether it still holds.
        let pause = meta.paused.clone().filter(|_| state == ThreadState::Paused);
        WorkState::of(Seen { state, pause, ..Seen::default() })
    }

    /// What the thread `runner` runs is at.
    pub(super) fn loaded_work_state(runner: &ThreadRunner, cx: &App) -> WorkState {
        let asks = if runner.asks_operator() {
            Some(Asked::Operator)
        } else {
            // What a bot's thread asks is its bot's to answer, also while the bot can't take it.
            runner.works_for().filter(|_| runner.asks_bot()).map(|bot| Asked::Bot(crate::ui::avatar::bot_name(bot, cx)))
        };
        WorkState::of(Seen {
            state: runner.state(),
            pause: runner.pause().cloned(),
            activity: runner.activity(),
            background: runner.in_background(),
            asks,
        })
    }

    /// The bot `task` works for, if it's one's.
    fn ticket_bot(&self, task: &Task) -> Option<&ar_store::bots::Bot> {
        let Assignee::Bot { id } = task.works_for() else { return None };
        self.bots.iter().find(|bot| bot.id == id)
    }

    /// The mark of `state`, and its color.
    pub(super) fn work_mark(
        &self,
        id: impl Into<SharedString>,
        state: &WorkState,
        size: IconSize,
        cx: &App,
    ) -> (AnyElement, Hsla) {
        let theme = cx.theme();
        let running = |shape| orb(id.into(), shape, OrbSize::Small).tint(theme.primary).into_any_element();
        let saved = |state| {
            let (glyph, color, _) = state_mark(state, cx);
            (icon(glyph, size).text_color(color).into_any_element(), color)
        };
        match state {
            WorkState::Working(shape, _) => (running(*shape), theme.muted_foreground),
            WorkState::Background => (running(OrbState::Working), theme.muted_foreground),
            WorkState::OnBot(name) => {
                // The thread names the bot it waits on.
                let bot =
                    self.bots.iter().find(|bot| bot.name == *name).map_or_else(|| name.clone(), |bot| bot.id.clone());
                let avatar = crate::ui::avatar::BotAvatar::new(bot, IconSize::Md.px());
                (avatar.into_any_element(), theme.muted_foreground)
            }
            WorkState::OnYou => {
                (icon(IconName::CircleAlert, size).text_color(theme.warning).into_any_element(), theme.warning)
            }
            WorkState::Paused(_) => saved(ThreadState::Paused),
            WorkState::Retrying => saved(ThreadState::Retrying),
            WorkState::Failed => saved(ThreadState::Failed),
            WorkState::Stopped => saved(ThreadState::Interrupted),
            WorkState::Idle => saved(ThreadState::Idle),
        }
    }

    /// What `state` of `thread` leaves out: who paused it and why, or why its agent is out;
    /// what it failed on; when it's tried again.
    fn work_detail(&self, thread: &ThreadRef, state: &WorkState, cx: &App) -> Option<SharedString> {
        let runner = self.runners.get(&thread.id).map(|runner| runner.read(cx));
        match state {
            WorkState::Paused(Some(pause)) => Some(match self.limit_pause(thread, cx) {
                Some(limit) => format!("{}.", limit.reason).into(),
                None => pause.label().into(),
            }),
            WorkState::Failed => {
                let error = |item: Option<&Item>| match item {
                    Some(Item::Error { text, .. }) => Some(SharedString::from(super::thread_links::shortened(text))),
                    _ => None,
                };
                if let Some(runner) = runner {
                    return error(runner.transcript.items.last());
                }
                let saved = crate::data::database()
                    .read(|read| ar_store::thread_data::transcript_tail(read, &thread.id, 1))
                    .inspect_err(|err| tracing::error!("Could not read the thread {}: {err}", thread.id));
                error(saved.ok()?.1.last())
            }
            WorkState::Retrying => {
                let retry = runner?.retry_pending()?;
                Some(
                    format!(
                        "Sign-in renewal failed · next try {} ({} of {RETRY_ATTEMPTS})",
                        clock_time(retry.at, now()),
                        retry.attempt
                    )
                    .into(),
                )
            }
            _ => None,
        }
    }

    /// The Work row of `task`'s properties: what its thread is doing, with Pause or Resume at its
    /// end. It's there as long as the ticket is open and has a thread, so a change of state swaps
    /// its mark and word in place.
    pub(super) fn render_work_row(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.work_state(task, cx)?;
        let thread = task.work_thread()?;
        let id = task.id;
        let (mark, _) = self.work_mark(format!("work-orb-{id}"), &state, IconSize::Md, cx);
        let word = state.word(now());
        let detail = self.work_detail(thread, &state, cx);
        let name = detail.as_ref().map_or_else(|| format!("Work: {word}"), |detail| format!("Work: {word} · {detail}"));
        let muted = state == WorkState::Idle;
        let control = state.control();
        let (glyph, label) = match control {
            Control::Resume => (IconName::Play, "Resume work"),
            Control::Pause | Control::Off(_) => (IconName::Pause, "Pause work"),
        };
        let resumes = control == Control::Resume;
        let button = Button::new("work-control")
            .icon(icon(glyph, IconSize::Sm))
            .ghost()
            .small()
            .size(px(28.))
            .accessibility_label(label)
            .tooltip(match control {
                Control::Off(why) => why,
                _ => label,
            })
            .disabled(matches!(control, Control::Off(_)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if resumes {
                    this.resume_work(id, cx);
                } else {
                    this.pause_work(id, cx);
                }
            }));
        Some(
            property_row(mark, cx)
                .pr_0()
                .child(
                    div()
                        .id("work-state")
                        .role(gpui::Role::Status)
                        .aria_label(name)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(muted, |word| word.text_color(cx.theme().muted_foreground))
                        .child(word)
                        .when_some(detail, |word, detail| {
                            word.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                        }),
                )
                .child(div().flex_none().size(px(28.)).child(button))
                .into_any_element(),
        )
    }

    /// Pauses the work on ticket `id` for the operator, who asked on its page.
    fn pause_work(&mut self, id: TaskId, cx: &mut Context<Self>) {
        let Some((thread, runner)) = self.work_runner(id, cx) else { return };
        Self::hold_work(id, &runner, PausedBy::operator(), None, cx);
        self.tell_bot_of_operator(
            id,
            &thread,
            "paused",
            " It and what's sent to it wait until it's resumed. Leave it paused (no task_resume) unless they ask you \
             to go on with it.",
            cx,
        );
    }

    /// Resumes the work on ticket `id` for the operator: someone's pause, or a usage limit's as
    /// Resume now does.
    fn resume_work(&mut self, id: TaskId, cx: &mut Context<Self>) {
        let Some((thread, runner)) = self.work_runner(id, cx) else { return };
        if runner.read(cx).pause().is_none() {
            // It went on meanwhile.
            return;
        }
        if !Self::release_work(id, &runner, "the operator", cx) {
            runner.update(cx, ThreadRunner::resume);
        }
        self.tell_bot_of_operator(id, &thread, "resumed", "", cx);
    }

    /// The thread the work on ticket `id` goes on in, loaded.
    fn work_runner(&mut self, id: TaskId, cx: &mut Context<Self>) -> Option<(ThreadRef, Entity<ThreadRunner>)> {
        let thread = self.tasks.tasks().get(id)?.work_thread()?.clone();
        let runner = self.load_runner(&thread.repo, &thread.id, cx);
        if runner.is_none() {
            tracing::warn!("Couldn't reach thread {} of {id}: it isn't there", thread.id);
        }
        Some((thread, runner?))
    }

    /// Pauses the work on ticket `id`, in `runner`'s thread: its turn stops, and it holds until
    /// it's resumed or `until` comes.
    pub(super) fn hold_work(
        id: TaskId,
        runner: &Entity<ThreadRunner>,
        by: PausedBy,
        until: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        tracing::info!(task = %id, by = %by.name, ?until, "Pausing a ticket's work");
        runner.update(cx, |runner, cx| runner.pause_for(by, until, cx));
    }

    /// Ends someone's pause of the work on ticket `id`, for `by`. Whether one held it.
    pub(super) fn release_work(id: TaskId, runner: &Entity<ThreadRunner>, by: &str, cx: &mut Context<Self>) -> bool {
        let held = runner.update(cx, ThreadRunner::resume_pause);
        if held {
            tracing::info!(task = %id, by, "Resumed a ticket's work");
        }
        held
    }

    /// Tells the bot ticket `id` works for what the operator `did` to its work, so it doesn't undo
    /// it unknowingly. Not when the work is in the bot's own chat, where it sees it.
    fn tell_bot_of_operator(&mut self, id: TaskId, thread: &ThreadRef, did: &str, then: &str, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.tasks().get(id) else { return };
        let Some(bot) = self.ticket_bot(task).filter(|bot| bot.thread != thread.id).map(|bot| bot.id.clone()) else {
            return;
        };
        let group = task.known_key();
        let text = format!("The operator {did} the work on {group} ({}).{then}", task.title);
        let card = self.task_card(id, format!("You {did} its work"));
        self.queue_bot_notice(
            &bot,
            BotNotice { group, origin: Origin::Task, card, kind: NoticeKind::Message(text) },
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_agents::ToolKind;

    fn saved(state: ThreadState) -> WorkState {
        WorkState::of(Seen { state, ..Seen::default() })
    }

    fn asking(asks: Asked) -> WorkState {
        WorkState::of(Seen { state: ThreadState::Running, asks: Some(asks), ..Seen::default() })
    }

    #[test]
    fn a_thread_at_work_says_what_it_is_at_and_can_be_paused() {
        let editing = WorkState::of(Seen {
            state: ThreadState::Running,
            activity: Some(Activity::Tool(ToolKind::Edit)),
            ..Seen::default()
        });
        assert_eq!(editing, WorkState::Working(OrbState::Shaping, "Editing"));
        assert_eq!(saved(ThreadState::Running).word(0), "Working");
        let background = WorkState::of(Seen { background: true, ..Seen::default() });
        assert_eq!(background, WorkState::Background);
        assert_eq!(saved(ThreadState::Retrying), WorkState::Retrying);
        for state in [editing, background, WorkState::Retrying] {
            assert_eq!((state.standing(), state.control()), (Standing::Running, Control::Pause), "{state:?}");
            assert!(state.at_work(), "{state:?}");
        }
    }

    #[test]
    fn a_thread_that_asks_waits_on_whom_it_asks() {
        let (bot, you) = (asking(Asked::Bot("Hubie".into())), asking(Asked::Operator));
        assert_eq!(bot.word(0), "Waiting on Hubie");
        assert_eq!(you.word(0), "Waiting on you");
        for state in [bot, you] {
            assert_eq!((state.standing(), state.control()), (Standing::Waiting, Control::Pause), "{state:?}");
            assert!(state.at_work(), "{state:?}");
        }
    }

    #[test]
    fn a_pause_wins_and_can_be_resumed() {
        let now = now();
        let limit = WorkState::of(Seen {
            state: ThreadState::Paused,
            pause: Some(Pause::limit(now, Some(now + 60), true)),
            ..Seen::default()
        });
        assert_eq!(limit.word(now), format!("Paused until {}", clock_time(now + 60, now)));
        assert_eq!(limit.word(now + 61), "Paused");
        // The operator's shows at once, while the turn it stops still runs or asks.
        let yours = WorkState::of(Seen {
            state: ThreadState::Running,
            pause: Some(Pause { by: Some(PausedBy::operator()), ..Pause::limit(now, None, true) }),
            asks: Some(Asked::Operator),
            ..Seen::default()
        });
        assert_eq!(yours.word(now), "Paused");
        for state in [limit, yours, saved(ThreadState::Paused)] {
            assert_eq!((state.standing(), state.control()), (Standing::Paused, Control::Resume), "{state:?}");
            assert!(state.at_work(), "{state:?}");
        }
    }

    #[test]
    fn a_thread_that_stopped_has_nothing_to_pause() {
        for (state, word, standing) in [
            (ThreadState::Failed, "Failed", Standing::Waiting),
            (ThreadState::Interrupted, "Stopped", Standing::Waiting),
            (ThreadState::Idle, "Idle", Standing::Idle),
            (ThreadState::Done, "Idle", Standing::Idle),
        ] {
            let state = saved(state);
            assert_eq!((state.word(0).as_ref(), state.standing()), (word, standing));
            assert!(!state.at_work(), "{state:?}");
            assert!(matches!(state.control(), Control::Off(why) if why.starts_with("Nothing to pause")), "{state:?}");
        }
    }
}
