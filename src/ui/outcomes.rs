//! What an action came to, said in the free left part of the status bar: one line, one at a time,
//! the next waiting its turn. An ordinary outcome goes by itself; an error stays until it's
//! dismissed, letting the others by, with its details one click away. Nothing in the window is
//! covered or moved, and the keyboard stays where it is.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::accesskit::{Live, Node, Role};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, Context, Element, ElementId, Entity, FocusHandle, FontWeight,
    Global, GlobalElementId, InspectorElementId, InteractiveElement as _, IntoElement, LayoutId, ParentElement as _,
    Pixels, Position, Render, SharedString, StatefulInteractiveElement as _, Style, Styled as _, Subscription, Task,
    Window, deferred, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use super::icons::{IconName, icon};
use super::sizes::{IconSize, SizeExt as _, Text};
use super::status_bar::HEIGHT;

/// How long an outcome shows.
const SHOWN: Duration = Duration::from_secs(4);
/// ... when there's something to click, or it warns.
const SHOWN_LONGER: Duration = Duration::from_secs(8);
/// Lines up to this many characters fit in the narrowest window; longer ones have a tooltip.
const FITS: usize = 50;
/// Over a dialog (10 and on) and what dims the window behind it, under menus (100).
const OVER_DIALOGS: usize = 50;

type Run = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone)]
struct Action {
    label: SharedString,
    /// Whether it takes back what was done, which Ctrl+Z does too.
    undoes: bool,
    run: Run,
}

/// What to say.
#[derive(Clone)]
pub(super) struct Outcome {
    kind: Kind,
    /// Said in place of `text`, which is then in the details.
    title: Option<SharedString>,
    text: SharedString,
    /// What it's about: it takes the place of the one before about the same.
    about: Option<SharedString>,
    action: Option<Action>,
    /// Whether it's there until it's dismissed.
    stays: bool,
}

impl Outcome {
    pub fn new(kind: Kind, text: impl Into<SharedString>) -> Self {
        Self { kind, title: None, text: text.into(), about: None, action: None, stays: kind == Kind::Error }
    }

    pub fn info(text: impl Into<SharedString>) -> Self {
        Self::new(Kind::Info, text)
    }

    pub fn success(text: impl Into<SharedString>) -> Self {
        Self::new(Kind::Success, text)
    }

    /// Something to know, or a slip that's put right where it was made.
    pub fn warning(text: impl Into<SharedString>) -> Self {
        Self::new(Kind::Warning, text)
    }

    /// Something that failed: it stays until it's dismissed.
    pub fn error(text: impl Into<SharedString>) -> Self {
        Self::new(Kind::Error, text)
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Takes the place of the outcome before about the same, such as the failure of what now worked.
    pub fn about(mut self, about: impl Into<SharedString>) -> Self {
        self.about = Some(about.into());
        self
    }

    /// Keeps it until it's dismissed.
    pub fn stays(mut self) -> Self {
        self.stays = true;
        self
    }

    /// A button beside it; the outcome goes when it's pressed.
    pub fn action(mut self, label: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.action = Some(Action { label: label.into(), undoes: false, run: Rc::new(run) });
        self
    }

    pub fn undo(mut self, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.action = Some(Action { label: "Undo".into(), undoes: true, run: Rc::new(run) });
        self
    }

    fn time(&self) -> Duration {
        if !self.stays && (self.action.is_some() || self.kind == Kind::Warning) { SHOWN_LONGER } else { SHOWN }
    }

    /// The line shown.
    fn line(&self) -> SharedString {
        let line = self.title.as_ref().unwrap_or(&self.text);
        if line.contains('\n') { line.split_whitespace().collect::<Vec<_>>().join(" ").into() } else { line.clone() }
    }

    /// All it says, for assistive technology.
    fn said(&self) -> SharedString {
        match &self.title {
            Some(title) => format!("{title}. {}", self.text).into(),
            None => self.text.clone(),
        }
    }

    /// Whether it takes the place of `before`: it's about the same, or says the same again.
    fn replaces(&self, before: &Self) -> bool {
        match (&self.about, &before.about) {
            (Some(about), Some(before)) => about == before,
            (None, None) => {
                self.action.is_none()
                    && before.action.is_none()
                    && (self.kind, &self.title, &self.text) == (before.kind, &before.title, &before.text)
            }
            _ => false,
        }
    }
}

struct Entry {
    key: u64,
    outcome: Outcome,
    /// What's left of its turn.
    left: Duration,
    /// One that stays had its turn: it shows while no other waits.
    seen: bool,
}

/// The outcomes to say, in order, and the one shown.
#[derive(Default)]
struct Queue {
    entries: Vec<Entry>,
    shown: Option<u64>,
    /// The one shown is being read or used: nothing takes its place.
    held: bool,
    last: u64,
}

impl Queue {
    fn shown(&self) -> Option<&Entry> {
        self.entries.iter().find(|entry| Some(entry.key) == self.shown)
    }

    fn push(&mut self, outcome: Outcome) {
        self.last += 1;
        let entry = Entry { key: self.last, left: outcome.time(), outcome, seen: false };
        match self.entries.iter_mut().find(|before| entry.outcome.replaces(&before.outcome)) {
            Some(before) => {
                if self.shown == Some(before.key) {
                    self.shown = Some(entry.key);
                }
                *before = entry;
            }
            None => self.entries.push(entry),
        }
        self.settle();
    }

    fn remove(&mut self, key: u64) {
        self.entries.retain(|entry| entry.key != key);
        self.settle();
    }

    fn clear(&mut self, about: &str) {
        self.entries.retain(|entry| entry.outcome.about.as_deref() != Some(about));
        self.settle();
    }

    fn hold(&mut self, held: bool) {
        self.held = held;
        self.settle();
    }

    /// Takes `elapsed` off the turn of the one shown.
    fn pass(&mut self, elapsed: Duration) {
        if self.held {
            return;
        }
        let shown = self.shown;
        if let Some(entry) = self.entries.iter_mut().find(|entry| Some(entry.key) == shown) {
            entry.left = entry.left.saturating_sub(elapsed);
        }
        self.settle();
    }

    /// How long until the turn of the one shown is over, unless it's held or over already.
    fn wait(&self) -> Option<Duration> {
        self.shown().map(|entry| entry.left).filter(|left| !self.held && !left.is_zero())
    }

    /// Ends a turn that's over, and picks what shows: the first that wasn't yet, else the first that stays.
    fn settle(&mut self) {
        let shown = self.shown;
        if let Some(at) = self.entries.iter().position(|entry| Some(entry.key) == shown) {
            let entry = &mut self.entries[at];
            if self.held || !entry.left.is_zero() {
                return;
            }
            if entry.outcome.stays {
                entry.seen = true;
                if self.entries.iter().all(|entry| entry.seen) {
                    return;
                }
            } else {
                self.entries.remove(at);
            }
        }
        let next = self.entries.iter().find(|entry| !entry.seen).or_else(|| self.entries.first());
        self.shown = next.map(|entry| entry.key);
    }
}

/// The outcomes' place in the status bar. There's one for the app, so what's said while setting up
/// goes on in the workspace.
pub(super) struct Outcomes {
    queue: Queue,
    /// When the turn of the one shown went on, while it does.
    since: Option<Instant>,
    timer: Option<Task<()>>,
    hovered: bool,
    details: bool,
    /// Something of the workspace's own lies over the window, dimming it.
    raised: bool,
    focus: FocusHandle,
    focused: bool,
    /// Where the keyboard was before it came here, to go back to.
    came_from: Option<FocusHandle>,
    focus_moves: Option<[Subscription; 2]>,
}

struct TheOutcomes(Entity<Outcomes>);

impl Global for TheOutcomes {}

pub(super) fn init(cx: &mut App) {
    let outcomes = cx.new(|cx| Outcomes {
        queue: Queue::default(),
        since: None,
        timer: None,
        hovered: false,
        details: false,
        raised: false,
        focus: cx.focus_handle(),
        focused: false,
        came_from: None,
        focus_moves: None,
    });
    cx.set_global(TheOutcomes(outcomes));
}

/// The outcomes, to put where they show.
pub(super) fn view(cx: &App) -> Option<Entity<Outcomes>> {
    cx.try_global::<TheOutcomes>().map(|outcomes| outcomes.0.clone())
}

fn update(cx: &mut App, change: impl FnOnce(&mut Queue) + 'static) {
    // Once the update in progress is done, which may be of the outcomes themselves.
    cx.defer(move |cx| {
        if let Some(view) = view(cx) {
            view.update(cx, |this, cx| this.change(change, cx));
        }
    });
}

/// Says `outcome` when its turn comes.
pub(super) fn say(outcome: Outcome, cx: &mut App) {
    update(cx, |queue| queue.push(outcome));
}

/// Takes back what was said about `about`, such as a failure that's being tried again.
pub(super) fn clear(about: impl Into<SharedString>, cx: &mut App) {
    let about = about.into();
    update(cx, move |queue| queue.clear(&about));
}

/// Takes back what the outcome shown says was done, if it has Undo. Whether it did.
pub(super) fn undo(window: &mut Window, cx: &mut App) -> bool {
    let Some(view) = view(cx) else { return false };
    let shown = view.read(cx).queue.shown();
    let Some((key, run)) = shown.and_then(|entry| {
        let action = entry.outcome.action.as_ref().filter(|action| action.undoes)?;
        Some((entry.key, action.run.clone()))
    }) else {
        return false;
    };
    view.update(cx, |this, cx| this.act(key, &run, window, cx));
    true
}

/// Says whether something of the workspace's own dims the window, for the outcomes to show over it:
/// called as the window is drawn, before they are.
pub(super) fn raise(raised: bool, cx: &mut App) {
    if let Some(view) = view(cx) {
        view.update(cx, |this, _| this.raised = raised);
    }
}

impl Outcomes {
    fn change(&mut self, change: impl FnOnce(&mut Queue), cx: &mut Context<Self>) {
        let before = self.queue.shown;
        if let Some(since) = self.since.take() {
            self.queue.pass(since.elapsed());
        }
        change(&mut self.queue);
        self.go_on(before, cx);
    }

    /// Starts the turn of the one shown, or goes on with it, after a change from when `before` was.
    fn go_on(&mut self, before: Option<u64>, cx: &mut Context<Self>) {
        if self.queue.shown != before {
            // The pointer was on the one before; moving over this one holds it again.
            (self.hovered, self.details) = (false, false);
            self.queue.hold(self.focused);
        }
        self.timer = self.queue.wait().map(|left| {
            self.since = Some(Instant::now());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(left).await;
                let _ = this.update(cx, |this, cx| {
                    // The timer's word: the clock may be a hair behind it.
                    this.since = None;
                    this.change(|queue| queue.pass(left), cx);
                });
            })
        });
        cx.notify();
    }

    /// Holds the one shown while the pointer or the keyboard is on it, or its details are open.
    fn hold(&mut self, cx: &mut Context<Self>) {
        let held = self.hovered || self.focused || self.details;
        if held != self.queue.held {
            self.change(|queue| queue.hold(held), cx);
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx);
        if let Some(key) = self.queue.shown {
            self.change(|queue| queue.remove(key), cx);
        }
    }

    fn act(&mut self, key: u64, run: &Run, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx);
        self.change(|queue| queue.remove(key), cx);
        let run = run.clone();
        window.defer(cx, move |window, cx| run(window, cx));
    }

    /// Gives the keyboard back, if it's here.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus.contains_focused(window, cx) {
            self.focused = false;
            match self.came_from.take() {
                Some(from) => from.focus(window, cx),
                None => window.blur(cx),
            }
        }
    }

    fn watch_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.contains_focused(window, cx) {
            self.came_from = window.focused(cx);
        }
        if self.focus_moves.is_none() {
            let focus = self.focus.clone();
            self.focus_moves = Some([
                cx.on_focus_in(&focus, window, |this, _, cx| {
                    this.focused = true;
                    this.hold(cx);
                }),
                cx.on_focus_out(&focus, window, |this, _, _, cx| {
                    this.focused = false;
                    this.hold(cx);
                }),
            ]);
        }
    }

    fn render_line(&self, entry: &Entry, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let outcome = &entry.outcome;
        let (glyph, color) = match outcome.kind {
            Kind::Info => (IconName::Info, theme.info),
            Kind::Success => (IconName::CircleCheck, theme.success),
            Kind::Warning => (IconName::TriangleAlert, theme.warning),
            Kind::Error => (IconName::CircleX, theme.danger),
        };
        let line = outcome.line();
        let words = h_flex()
            .min_w_0()
            .gap_2()
            .text(Text::Sm, cx)
            .font_weight(FontWeight::NORMAL)
            .text_color(theme.foreground)
            .child(icon(glyph, IconSize::Md).flex_none().text_color(color))
            .child(div().min_w_0().truncate().child(line.clone()));
        // It's announced as it comes, not as it comes back.
        let announce = match outcome.kind {
            _ if entry.seen => Live::Off,
            Kind::Error => Live::Assertive,
            _ => Live::Polite,
        };
        let announced =
            Announced { key: entry.key, said: outcome.said(), live: announce, alert: outcome.kind == Kind::Error };
        let line = if outcome.stays {
            self.render_details(outcome, words, cx).into_any_element()
        } else {
            div()
                .id(("outcome-line", entry.key))
                .min_w_0()
                .px_2()
                .when(line.chars().count() > FITS, |this| {
                    this.tooltip(move |window, cx| Tooltip::new(line.clone()).build(window, cx))
                })
                .child(words)
                .into_any_element()
        };
        div().relative().flex().min_w_0().child(line).child(announced).into_any_element()
    }

    /// The line of one that stays, which opens all it says.
    fn render_details(&self, outcome: &Outcome, words: impl IntoElement, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, text) = (outcome.title.clone(), outcome.text.clone());
        let view = cx.weak_entity();
        Popover::new("outcome-details")
            .anchor(Anchor::BottomLeft)
            .trigger_style(div().min_w_0().style().clone())
            .open(self.details)
            .on_open_change(move |open, _, cx| {
                let open = *open;
                let _ = view.update(cx, |this, cx| {
                    this.details = open;
                    this.hold(cx);
                    cx.notify();
                });
            })
            .trigger(
                Button::new("outcome-details-button")
                    .ghost()
                    .with_size(px(HEIGHT))
                    .max_w_full()
                    .px_2()
                    .accessibility_label("Details")
                    .tooltip("Details")
                    .child(words),
            )
            .content(move |_, window, cx| {
                let room = window.viewport_size();
                v_flex()
                    .id("outcome-details-text")
                    .w(px(400.).min(room.width - px(48.)))
                    .max_h(px(320.).min(room.height - px(96.)))
                    .overflow_y_scroll()
                    .gap_1()
                    .text(Text::Sm, cx)
                    .children(title.clone().map(|title| div().font_weight(FontWeight::SEMIBOLD).child(title)))
                    .child(text.clone())
            })
    }

    fn render_action(entry: &Entry, action: &Action, cx: &mut Context<Self>) -> Button {
        let (key, run) = (entry.key, action.run.clone());
        Button::new(("outcome-action", key))
            .ghost()
            .with_size(px(HEIGHT))
            .flex_none()
            .px_2()
            .accessibility_label(action.label.clone())
            .when(action.undoes, |button| {
                button.tooltip(if cfg!(target_os = "macos") { "Undo (⌘Z)" } else { "Undo (Ctrl+Z)" })
            })
            .child(div().text(Text::Sm, cx).font_weight(FontWeight::MEDIUM).child(action.label.clone()))
            .on_click(cx.listener(move |this, _, window, cx| this.act(key, &run, window, cx)))
    }
}

impl Render for Outcomes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_focus(window, cx);
        let shown = self.queue.shown().map(|entry| {
            let action = entry.outcome.action.as_ref().map(|action| Self::render_action(entry, action, cx));
            let dismiss = entry.outcome.stays.then(|| {
                Button::new("outcome-dismiss")
                    .ghost()
                    .with_size(px(HEIGHT))
                    .flex_none()
                    .px_2()
                    .child(icon(IconName::X, IconSize::Sm))
                    .accessibility_label("Dismiss")
                    .tooltip("Dismiss")
                    .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx)))
            });
            (self.render_line(entry, cx), action, dismiss)
        });
        let strip = h_flex()
            .id("outcomes")
            .key_context("Outcome")
            .track_focus(&self.focus)
            .min_w_0()
            .max_w_full()
            .h(px(HEIGHT))
            .on_hover(cx.listener(|this, hovered, _, cx| {
                this.hovered = *hovered;
                this.hold(cx);
            }))
            .on_mouse_move(cx.listener(|this, _, _, cx| {
                if !this.hovered && this.queue.shown.is_some() {
                    this.hovered = true;
                    this.hold(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &super::DismissOutcome, window, cx| {
                if this.queue.shown().is_some_and(|entry| entry.outcome.stays) {
                    this.dismiss(window, cx);
                } else {
                    this.leave(window, cx);
                }
            }))
            .when_some(shown, |strip, (line, action, dismiss)| {
                strip.occlude().child(line).children(action).children(dismiss)
            });
        // A dialog dims the window: what it came to still reads, and can be answered.
        let raised = self.raised || window.has_active_dialog(cx);
        h_flex()
            .size_full()
            .min_w_0()
            .map(|row| if raised { row.child(deferred(strip).with_priority(OVER_DIALOGS)) } else { row.child(strip) })
    }
}

/// Says an outcome to assistive technology as it shows: a live region laid over its line, which
/// elements can't be on their own (a role alone isn't announced).
struct Announced {
    key: u64,
    said: SharedString,
    live: Live,
    alert: bool,
}

impl Element for Announced {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(("outcome-said", self.key).into())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(if self.alert { Role::Alert } else { Role::Status })
    }

    fn write_a11y_info(&self, node: &mut Node) {
        node.set_label(self.said.to_string());
        node.set_live(self.live);
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style { position: Position::Absolute, ..Style::default() };
        style.inset = gpui::Edges::all(px(0.).into());
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(queue: &Queue) -> Option<String> {
        queue.shown().map(|entry| entry.outcome.line().to_string())
    }

    fn shows(queue: &Queue, text: &str) {
        assert_eq!(line(queue).as_deref(), Some(text));
    }

    #[test]
    fn outcomes_show_one_at_a_time_in_order() {
        let mut queue = Queue::default();
        assert_eq!(queue.wait(), None);
        queue.push(Outcome::success("one"));
        queue.push(Outcome::success("two").undo(|_, _| {}));
        queue.push(Outcome::info("three"));
        shows(&queue, "one");
        assert_eq!(queue.wait(), Some(SHOWN));
        queue.pass(Duration::from_secs(3));
        shows(&queue, "one");
        queue.pass(Duration::from_secs(1));
        shows(&queue, "two");
        // Time to reach Undo.
        assert_eq!(queue.wait(), Some(SHOWN_LONGER));
        queue.pass(SHOWN_LONGER);
        shows(&queue, "three");
        queue.pass(SHOWN);
        assert_eq!(line(&queue), None);
        assert!(queue.entries.is_empty());
    }

    #[test]
    fn a_held_outcome_keeps_its_place_and_goes_on_after() {
        let mut queue = Queue::default();
        queue.push(Outcome::success("one"));
        queue.push(Outcome::success("two"));
        queue.pass(Duration::from_secs(1));
        queue.hold(true);
        assert_eq!(queue.wait(), None);
        queue.pass(Duration::from_mins(1));
        shows(&queue, "one");
        queue.hold(false);
        assert_eq!(queue.wait(), Some(Duration::from_secs(3)));
        queue.pass(Duration::from_secs(3));
        shows(&queue, "two");
    }

    #[test]
    fn an_error_stays_until_dismissed_and_lets_others_by() {
        let mut queue = Queue::default();
        queue.push(Outcome::error("broken"));
        queue.pass(Duration::from_hours(1));
        shows(&queue, "broken");
        assert_eq!(queue.wait(), None);
        // Its turn was long over: the next needn't wait, and it comes back after.
        queue.push(Outcome::success("saved"));
        shows(&queue, "saved");
        queue.pass(SHOWN);
        shows(&queue, "broken");
        // Not while it's being read.
        queue.hold(true);
        queue.push(Outcome::success("saved"));
        shows(&queue, "broken");
        queue.hold(false);
        shows(&queue, "saved");
        queue.pass(SHOWN);
        // A second one waits behind it once each had its turn.
        queue.push(Outcome::error("also broken"));
        shows(&queue, "also broken");
        queue.remove(queue.shown.unwrap());
        shows(&queue, "broken");
        queue.remove(queue.shown.unwrap());
        assert_eq!(line(&queue), None);
    }

    #[test]
    fn a_newer_outcome_about_the_same_replaces_the_one_before() {
        let mut queue = Queue::default();
        queue.push(Outcome::error("refused").about("sign-in"));
        queue.push(Outcome::success("copied"));
        queue.push(Outcome::success("signed in").about("sign-in"));
        shows(&queue, "signed in");
        queue.pass(SHOWN);
        shows(&queue, "copied");
        // The same said again starts over rather than queueing.
        queue.pass(Duration::from_secs(3));
        queue.push(Outcome::success("copied"));
        assert_eq!(queue.wait(), Some(SHOWN));
        assert_eq!(queue.entries.len(), 1);
        // Each Undo is its own.
        queue.push(Outcome::success("deleted").undo(|_, _| {}));
        queue.push(Outcome::success("deleted").undo(|_, _| {}));
        assert_eq!(queue.entries.len(), 3);
        // What's tried again is no longer a failure.
        queue.push(Outcome::error("not sent").about("send"));
        queue.clear("send");
        assert_eq!(queue.entries.len(), 3);
    }

    #[test]
    fn a_line_is_one_line_and_assistive_technology_gets_it_all() {
        let outcome = Outcome::error("first\n  second").title("Files");
        assert_eq!(outcome.line(), "Files");
        assert_eq!(outcome.said(), "Files. first\n  second");
        assert_eq!(Outcome::error("first\n  second").line(), "first second");
        assert!(outcome.stays);
        assert!(!Outcome::warning("no").stays);
    }
}
