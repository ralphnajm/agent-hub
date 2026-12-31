//! A thread's processes, beside its conversation: the Processes section of
//! the right panel (a row each for those that run, with the local address it
//! showed or how long it has run, and those that failed since the app started), with the commands
//! its agent's turn runs now, and the page of a process's output: a terminal
//! attached to it, with Stop or Restart, copy and search. Both follow the
//! `process` entities (`ar_store::processes`); the output is read from the
//! log file as it grows. The turn's commands come from its transcript
//! (`Transcript::running_commands`) and are stored nowhere.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Focusable as _, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
    rgb,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use ar_agents::transcript::RunningCommand;
use ar_data::Actor;
use ar_pty::screen::Color;
use ar_store::processes::{self, Process, ProcessAction, Status};

use crate::clock::now;
use crate::data::{self, Live};
use crate::processes::opened;
use crate::runner::ThreadRunner;
use crate::ui::find_bar::{FindBar, FindEvent};
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Selectable as _, text_width};
use crate::ui::resize_handle::Split;
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Text, Type, space};
use crate::ui::terminal::{TerminalEvent, TerminalView};

/// How long a turn's command runs, in seconds, before it's listed: most take a moment, and would only flash by.
const LISTED_AFTER: i64 = 2;

/// The Processes section of a thread's right panel.
pub struct ProcessesSection {
    live: Entity<Live<Vec<Process>>>,
    runner: Entity<ThreadRunner>,
    /// The commands the thread's turn runs now, those too new to list among them; none in a bot's
    /// own thread, whose commands are processes (`Process::is_call`).
    commands: Vec<RunningCommand>,
    /// It stands in a bot's column, under its Upcoming, rather than under a
    /// thread's files.
    in_column: bool,
    /// Under the app's output, whose tab says what runs: rows of a line each, with no heading.
    pub under_app: bool,
    _subscriptions: [Subscription; 2],
    _tick: Task<()>,
}

/// What the section asks of the window.
pub enum SectionEvent {
    /// Open process `id`'s output.
    Open(String),
}

impl EventEmitter<SectionEvent> for ProcessesSection {}

impl ProcessesSection {
    /// The processes of `runner`'s thread; a bot's are listed in the column beside it, under its Upcoming.
    pub fn new(runner: &Entity<ThreadRunner>, cx: &mut Context<Self>) -> Self {
        let (thread, in_column) = (runner.read(cx).id().to_owned(), runner.read(cx).bot.is_some());
        let live = Live::new(processes::KINDS, move |read| processes::listed(read, &thread, opened()), cx);
        let subscriptions = [
            cx.observe(&live, |_, _, cx| cx.notify()),
            cx.observe(runner, |this, _, cx| {
                // The runner changes with every word of a reply; the list seldom does.
                let commands = this.running_commands(cx);
                if commands != this.commands {
                    this.commands = commands;
                    cx.notify();
                }
            }),
        ];
        let running =
            |this: &Self, cx: &App| !this.commands.is_empty() || this.rows(cx).any(|p| p.status == Status::Running);
        let mut this = Self {
            live,
            runner: runner.clone(),
            commands: Vec::new(),
            in_column,
            under_app: false,
            _subscriptions: subscriptions,
            _tick: tick(running, cx),
        };
        this.commands = this.running_commands(cx);
        this
    }

    fn running_commands(&self, cx: &App) -> Vec<RunningCommand> {
        if self.in_column { Vec::new() } else { self.runner.read(cx).transcript.running_commands() }
    }

    /// The processes as the data says, to follow; it changes only when they do.
    pub fn live(&self) -> &Entity<Live<Vec<Process>>> {
        &self.live
    }

    /// The processes to list: not the app of the thread's folder, which has a tab of its own.
    fn rows<'a>(&self, cx: &'a App) -> impl Iterator<Item = &'a Process> + use<'a> {
        let folder = self.runner.read(cx).folder().read(cx).path();
        let its_app = move |process: &&Process| process.app.as_ref().is_some_and(|app| app.folder == folder);
        self.live.read(cx).get().iter().filter(move |process| !its_app(process))
    }

    /// Whether the thread has no processes to list.
    pub fn is_empty(&self, cx: &App) -> bool {
        self.rows(cx).next().is_none()
    }

    /// Whether a bot's column opens for what it lists: not for a command of a
    /// turn alone, which comes and goes as the bot works.
    pub fn opens_column(&self, cx: &App) -> bool {
        self.rows(cx).any(|process| !process.is_call())
    }

    /// A command of the agent's turn: its output is in the conversation, and it ends only with the turn,
    /// which the chat stops.
    fn render_command(running: &RunningCommand, now: i64, cx: &App) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let RunningCommand { id, command, since } = running;
        let state = format!("{} · agent", processes::short_duration(now - since));
        h_flex()
            .id(SharedString::from(format!("command-{id}")))
            .px_2()
            .py_1()
            .gap_2()
            .child(status_dot(theme.success))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(label(format!("command-name-{id}"), command.clone()).truncate())
                    .child(
                        label(format!("command-state-{id}"), state)
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground),
                    ),
            )
    }

    fn render_row(process: &Process, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let id = process.id.clone();
        let label_text = SharedString::from(process.label());
        let state = match process.status {
            Status::Running => processes::short_duration(process.uptime(now())),
            _ => process.state(now()),
        };
        let url = process.url.clone().filter(|_| process.status == Status::Running);
        // Its page has both.
        let state = url.is_none().then_some(state);
        h_flex()
            .id(SharedString::from(format!("process-{id}")))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(format!("Show the output of {label_text}")))
            .px_2()
            .py_1()
            .gap_2()
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(theme.accent))
            .on_click({
                let id = id.clone();
                cx.listener(move |_, _, _, cx| cx.emit(SectionEvent::Open(id.clone())))
            })
            .child(dot(format!("process-dot-{id}"), process, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(label(format!("process-name-{id}"), label_text.clone()).truncate())
                    .child(
                        h_flex()
                            .gap_1p5()
                            .min_w_0()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .children(
                                state.map(|state| label(format!("process-state-{id}"), state).min_w_0().truncate()),
                            )
                            .when_some(url, |line, url| line.child(link(url, cx))),
                    ),
            )
    }
}

impl ProcessesSection {
    /// What the agent runs, under the app's output: a line each, with the robot, and the address or
    /// how long it has run at its end.
    fn render_under_app(
        commands: &[RunningCommand],
        listed: &[Process],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let now = now();
        let row = |id: String, name: SharedString, cx: &App| {
            h_flex()
                .id(SharedString::from(format!("{id}-row")))
                .flex_none()
                .h(RowHeight::List.px(cx))
                .pl(space::L)
                .pr(space::M)
                .gap(space::S)
                .typeset(Type::Body, cx)
                .map(|row| (row, label(format!("{id}-name"), name).min_w_0().truncate()))
        };
        let robot = |id: String| {
            div()
                .id(SharedString::from(format!("{id}-by")))
                .flex_none()
                .role(gpui::Role::Label)
                .aria_value("Started by an agent")
                .tooltip(|window, cx| Tooltip::new("Started by an agent").build(window, cx))
                .child(icon(IconName::Bot, IconSize::Md).text_color(theme.muted_foreground))
        };
        let quiet = |id: String, text: String| {
            label(format!("{id}-state"), text).flex_none().text_color(theme.muted_foreground)
        };
        let commands = commands.iter().map(|running| {
            let id = format!("command-{}", running.id);
            let (row, name) = row(id.clone(), running.command.clone().into(), cx);
            row.child(status_dot(theme.success))
                .child(name)
                .child(robot(id.clone()))
                .child(div().flex_1())
                .child(quiet(id, processes::short_duration(now - running.since)))
                .into_any_element()
        });
        // Those that run, the newest first, then those that failed, as in the list.
        let (live, failed): (Vec<&Process>, Vec<&Process>) =
            listed.iter().rev().partition(|process| process.status.is_live());
        let rows = live.into_iter().chain(failed).map(|process| {
            let (id, open) = (format!("process-{}", process.id), process.id.clone());
            let name = SharedString::from(process.label());
            let url = process.url.clone().filter(|_| process.status == Status::Running);
            let state = match process.status {
                Status::Running => processes::short_duration(process.uptime(now)),
                _ => process.state(now),
            };
            let by_agent = process.by.starts_with("agent:") || process.by.starts_with("bot:");
            let (row, shown) = row(id.clone(), name.clone(), cx);
            row.role(gpui::Role::Button)
                .aria_label(SharedString::from(format!("Show the output of {name}")))
                .cursor_pointer()
                .selectable(false, cx)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(SectionEvent::Open(open.clone()))))
                .child(dot(format!("{id}-dot"), process, cx))
                .child(shown)
                .children(by_agent.then(|| robot(id.clone())))
                .child(div().flex_1())
                .child(match url {
                    Some(url) => {
                        let name = text_width(&name, Type::Body, window, cx);
                        // The dot, the robot and the arrow, with the room around them.
                        let written = Written::beside(&url, name, px(110.), window, cx);
                        address(url, false, &written, cx).into_any_element()
                    }
                    None => quiet(id, state).into_any_element(),
                })
                .into_any_element()
        });
        let rows: Vec<_> = commands.chain(rows).collect();
        v_flex()
            .id("processes")
            .flex_none()
            .max_h(px(200.))
            .overflow_y_scroll()
            .bg(theme.background)
            .border_l_1()
            .border_t_1()
            .border_color(theme.border)
            .children(rows)
            .into_any_element()
    }
}

impl Render for ProcessesSection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let listed: Vec<Process> = self.rows(cx).cloned().collect();
        let now = now();
        let commands: Vec<_> = shown(&self.commands, now).cloned().collect();
        if listed.is_empty() && commands.is_empty() {
            return div().into_any_element();
        }
        // Over the processes: the panel's list grows upwards, so one that comes or goes moves no process's row.
        if self.under_app {
            return Self::render_under_app(&commands, &listed, window, cx);
        }
        let commands: Vec<_> =
            commands.iter().map(|running| Self::render_command(running, now, cx).into_any_element()).collect();
        // The newest first, and the turns' commands under them as they came: one that starts moves no other.
        // What failed is last.
        let (running, failed): (Vec<&Process>, Vec<&Process>) =
            listed.iter().partition(|process| process.status.is_live());
        let count = commands.len() + running.len();
        let (calls, others): (Vec<_>, Vec<_>) = running.into_iter().partition(|process| process.is_call());
        let heading = if count == 0 { "Processes".into() } else { format!("Processes ({count})") };
        let heading = SharedString::from(heading);
        let processes = others
            .into_iter()
            .rev()
            .chain(calls)
            .chain(failed.into_iter().rev())
            .map(|process| Self::render_row(process, cx).into_any_element());
        let rows: Vec<_> = commands.into_iter().chain(processes).collect();
        let title = div()
            .id("processes-title")
            .role(gpui::Role::Heading)
            .aria_label(heading.clone())
            .child(heading)
            .px_2()
            .text_color(theme.muted_foreground);
        if self.in_column {
            // As the column's Upcoming heads its list.
            return v_flex()
                .flex_none()
                .gap_0p5()
                .text(Text::Sm, cx)
                .child(title.h_8().flex().items_center().font_weight(FontWeight::MEDIUM))
                .children(rows)
                .into_any_element();
        }
        v_flex()
            .flex_none()
            .max_h(px(260.))
            .p_2()
            .gap_1()
            .text(Text::Sm, cx)
            .bg(theme.sidebar)
            .border_l_1()
            .border_t_1()
            .border_color(theme.sidebar_border)
            .child(title)
            .child(v_flex().id("processes").flex_1().min_h_0().gap_0p5().overflow_y_scroll().children(rows))
            .into_any_element()
    }
}

/// Those of `commands` that have run long enough at `now` to be listed.
fn shown(commands: &[RunningCommand], now: i64) -> impl Iterator<Item = &RunningCommand> {
    commands.iter().filter(move |running| now - running.since >= LISTED_AFTER)
}

/// `text`, as a label screen readers (and the UI checks) read.
fn label(id: impl Into<SharedString>, text: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let (id, text) = (id.into(), text.into());
    div().id(id).role(gpui::Role::Label).aria_value(text.clone()).child(text)
}

/// Redraws a view each second while `running` says one of its processes
/// runs, for how long it has.
pub(super) fn tick<V: 'static>(running: fn(&V, &App) -> bool, cx: &mut Context<V>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let ticked = this.update(cx, |this, cx| {
                if running(this, cx) {
                    cx.notify();
                }
            });
            if ticked.is_err() {
                break;
            }
        }
    })
}

/// The dot that says where `process` stands: running, ended, or failed; its tooltip has the words.
pub(super) fn dot(id: impl Into<SharedString>, process: &Process, cx: &App) -> gpui::Stateful<gpui::Div> {
    let theme = cx.theme();
    let color = match process.status {
        Status::Running => theme.success,
        Status::Starting | Status::Stopping => theme.warning,
        Status::Exited | Status::Failed if process.failed() => theme.danger,
        Status::Exited | Status::Failed => theme.muted_foreground,
    };
    let state = process.outcome().unwrap_or_else(|| {
        let word = match process.status {
            Status::Starting => "Starting",
            Status::Stopping => "Stopping",
            _ => "Running",
        };
        word.to_owned()
    });
    let state = SharedString::from(state);
    div()
        .id(id.into())
        .role(gpui::Role::Label)
        .aria_value(state.clone())
        .flex_none()
        .size(px(8.))
        .rounded_full()
        .bg(color)
        .tooltip(move |window, cx| Tooltip::new(state.clone()).build(window, cx))
}

fn status_dot(color: Hsla) -> impl IntoElement + use<> {
    div().flex_none().size(px(8.)).rounded_full().bg(color)
}

/// How `url` is written at the end of a row: without its scheme, or by its port alone where that leaves `room` for
/// the name before it.
pub(super) enum Written {
    Full,
    Port,
}

impl Written {
    /// In a row of the chat's right panel, whose name is `name` wide and all beside the two `rest`.
    pub fn beside(url: &str, name: Pixels, rest: Pixels, window: &Window, cx: &App) -> Self {
        let width = Split::chat_panel(window, cx).width;
        let address = text_width(&without_scheme(url).to_owned().into(), Type::Body, window, cx);
        if name + address + rest <= width { Self::Full } else { Self::Port }
    }
}

fn without_scheme(url: &str) -> &str {
    url.trim_start_matches("http://").trim_start_matches("https://").trim_end_matches('/')
}

/// The port of a local `url`, as `:3000`, if it names one.
fn port_of(url: &str) -> Option<&str> {
    let host = without_scheme(url).split('/').next()?;
    let port = &host[host.rfind(':')?..];
    (port.len() > 1 && port[1..].bytes().all(|byte| byte.is_ascii_digit())).then_some(port)
}

/// `url` at the end of a row, opening in the browser: in the color of links where it's what matters most (`strong`).
/// Its name and tooltip have all of it, however it's `written`.
pub(super) fn address(url: String, strong: bool, written: &Written, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let full = SharedString::from(without_scheme(&url).to_owned());
    let port = port_of(&url).filter(|_| matches!(written, Written::Port));
    let shown = port.map_or_else(|| full.clone(), |port| port.to_owned().into());
    let tooltip = SharedString::from(format!("Open {full} in the browser"));
    let color = if strong { theme.link } else { theme.muted_foreground };
    h_flex()
        .id(SharedString::from(format!("url-{url}")))
        .flex_none()
        .max_w(px(200.))
        .gap(space::S)
        .text_color(color)
        .cursor_pointer()
        .hover(|style| style.text_color(theme.foreground))
        .role(gpui::Role::Link)
        .aria_label(full)
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(div().min_w_0().truncate().child(shown))
        .child(icon(IconName::ExternalLink, IconSize::Md).flex_none())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            crate::browser::open_address(&url, cx);
        })
}

/// `url` within a line of text, opening in the browser.
fn link(url: String, cx: &App) -> impl IntoElement + use<> {
    let shown = url.trim_start_matches("http://").trim_start_matches("https://").trim_end_matches('/').to_owned();
    div()
        .id(SharedString::from(format!("url-{url}")))
        .min_w_0()
        .truncate()
        .text_color(cx.theme().link)
        .cursor_pointer()
        .hover(gpui::Styled::underline)
        .role(gpui::Role::Link)
        .aria_value(SharedString::from(shown.clone()))
        .child(SharedString::from(shown))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            crate::browser::open_address(&url, cx);
        })
}

/// The way back to the newest output, over its bottom while it's scrolled up, so it moves nothing as it comes and
/// goes.
pub(super) fn follow_pill(follow: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> gpui::Div {
    let theme = cx.theme();
    h_flex().absolute().bottom_2().left_0().right_0().justify_center().child(
        div()
            .id("process-log-follow-pill")
            .occlude()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .child(
                Button::new("process-log-follow")
                    .label("Follow output")
                    .icon(icon(IconName::ChevronDown, IconSize::Sm))
                    .ghost()
                    .small()
                    .on_click(follow),
            ),
    )
}

/// The page of a process's output: a terminal attached to it
/// (`TerminalView`), live while it runs, which starts with its command and
/// takes what's typed (Ctrl+C stops it), under its state and folder. Copying its
/// output and Stop or Restart are in the top bar. Ctrl+F finds text in it.
pub struct ProcessLog {
    live: Entity<Live<Option<Process>>>,
    terminal: Entity<TerminalView>,
    /// The bar that finds text in the output, while it's open.
    find: Option<(Entity<FindBar>, Subscription)>,
    copied: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _tick: Task<()>,
}

impl ProcessLog {
    pub fn new(id: &str, cx: &mut Context<Self>) -> Self {
        let wanted = id.to_owned();
        let live = Live::new(processes::KINDS, move |read| processes::get(read, &wanted), cx);
        let process = live.read(cx).get().as_ref();
        let folder = process.map_or_else(PathBuf::new, |process| process.folder.clone());
        // An app's log starts with it.
        let command = process.filter(|process| process.app.is_none()).map(|process| process.command.clone());
        let plain = process.is_some_and(Process::is_call);
        let terminal = cx.new(|cx| TerminalView::process(id.to_owned(), command, folder, plain, cx));
        let subscriptions = vec![
            cx.observe(&live, |_, _, cx| cx.notify()),
            cx.subscribe(&terminal, |this, _, event, cx| {
                if *event == TerminalEvent::Changed {
                    this.show_place(cx);
                    cx.notify();
                }
            }),
        ];
        Self {
            live,
            terminal,
            find: None,
            copied: None,
            _subscriptions: subscriptions,
            _tick: tick(
                |this: &Self, cx: &App| {
                    this.live.read(cx).get().as_ref().is_some_and(|process| process.status == Status::Running)
                },
                cx,
            ),
        }
    }

    /// Puts the keys in the output: they go to the process, as in a terminal.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.terminal.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// Whether the process is still kept.
    pub fn is_there(&self, cx: &App) -> bool {
        self.live.read(cx).get().is_some()
    }

    /// What the process is called.
    pub fn label(&self, cx: &App) -> Option<String> {
        self.live.read(cx).get().as_ref().map(Process::label)
    }

    /// Opens the bar that finds text in the output, or goes to it.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((bar, _)) = &self.find {
            FindBar::focus(bar, window, cx);
            return;
        }
        let bar = FindBar::open("Find in output", window, cx);
        let events = cx.subscribe_in(&bar, window, |this, bar, event, window, cx| match event {
            FindEvent::Changed => {
                // Goes to the last match, as output is read from its end.
                let query = bar.read(cx).query(cx).trim().to_owned();
                this.terminal.update(cx, |terminal, cx| terminal.find(&query, cx));
                this.show_place(cx);
                cx.notify();
            }
            FindEvent::Next => this.step(1, cx),
            FindEvent::Previous => this.step(-1, cx),
            FindEvent::Close => {
                this.close_find(window, cx);
            }
        });
        self.find = Some((bar, events));
        cx.notify();
    }

    /// Closes the bar and gives the keyboard back; false if it wasn't open.
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((bar, _)) = self.find.take() else { return false };
        self.terminal.update(cx, |terminal, cx| terminal.find("", cx));
        if !FindBar::give_back(&bar, window, cx) {
            window.focus(&self.terminal.focus_handle(cx), cx);
        }
        cx.notify();
        true
    }

    /// Tells the bar where the output is among its matches.
    fn show_place(&self, cx: &mut Context<Self>) {
        let Some((bar, _)) = &self.find else { return };
        let (count, current) = self.terminal.read(cx).matches();
        bar.update(cx, |bar, cx| {
            let place = (!bar.query(cx).trim().is_empty()).then_some((current, count));
            bar.show(place, cx);
        });
    }

    /// Goes `by` matches on (or back), around.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        self.terminal.update(cx, |terminal, cx| terminal.step_match(by, cx));
    }

    /// Back to the newest output.
    fn follow(&mut self, cx: &mut Context<Self>) {
        self.terminal.update(cx, TerminalView::scroll_to_end);
        cx.notify();
    }

    /// Copies the output, as plain text.
    fn copy(&mut self, cx: &mut Context<Self>) {
        let text = self.terminal.read(cx).text();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Copying the output, and Stop or Restart, for the top bar.
    pub fn header_actions(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(process) = self.live.read(cx).get().clone() else { return Vec::new() };
        let id = process.id.clone();
        let action = (!process.is_call() || process.status.is_live()).then(|| {
            if process.status.is_live() {
                Button::new("process-log-stop")
                    .label("Stop")
                    .icon(icon(IconName::Stop, IconSize::Sm))
                    .small()
                    .disabled(process.status == Status::Stopping)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        data::apply(Actor::Operator, ProcessAction::Stop { id: id.clone() }, cx);
                    }))
            } else {
                Button::new("process-log-restart")
                    .label("Restart")
                    .icon(icon(IconName::RotateCcw, IconSize::Sm))
                    .small()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.follow(cx);
                        window.focus(&this.terminal.focus_handle(cx), cx);
                        data::apply(Actor::Operator, ProcessAction::Restart { id: id.clone() }, cx);
                    }))
            }
        });
        let copied = self.copied.is_some();
        let copy = Button::new("process-log-copy")
            .icon(icon(if copied { IconName::Check } else { IconName::Copy }, IconSize::Sm))
            .ghost()
            .small()
            .tooltip(if copied { "Copied" } else { "Copy the output" })
            .accessibility_label(if copied { "Copied" } else { "Copy the output" })
            .on_click(cx.listener(|this, _, _, cx| this.copy(cx)));
        std::iter::once(copy).chain(action).map(IntoElement::into_any_element).collect()
    }

    /// Where the process stands, over its output.
    fn render_state(process: &Process, cx: &App) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let url = process.url.clone().filter(|_| process.status == Status::Running);
        h_flex()
            .flex_none()
            .h_8()
            .gap_2()
            .text(Text::Sm, cx)
            .text_color(theme.muted_foreground)
            .child(dot("process-log-dot", process, cx))
            .child(label("process-log-state", process.state(now())).flex_none())
            .children(url.map(|url| div().flex_none().child(link(url, cx))))
            .child(label("process-log-folder", format!("in {}", process.folder.display())).min_w_0().truncate())
    }
}

impl Render for ProcessLog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let state = self.live.read(cx).get().as_ref().map(|process| Self::render_state(process, cx));
        let follow = self
            .terminal
            .read(cx)
            .is_scrolled_up()
            .then(|| follow_pill(cx.listener(|this, _, _, cx| this.follow(cx)), cx));
        v_flex()
            .id("process-log")
            .size_full()
            .px_4()
            .py_2()
            .gap_2()
            .bg(theme.background)
            .text_color(theme.foreground)
            .children(state)
            .child(
                div()
                    .id("process-log-output")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.terminal.clone())
                    .children(follow)
                    .children(self.find.as_ref().map(|(bar, _)| bar.clone())),
            )
    }
}

/// A terminal colour: the first 16 from the theme, the rest as the palette
/// (or the program) says.
pub(crate) fn color_of(color: Color, cx: &App) -> Hsla {
    let theme = cx.theme();
    match color {
        Color::Indexed(index) => match index {
            0 | 8 => theme.muted_foreground,
            1 => theme.red,
            2 => theme.green,
            3 => theme.yellow,
            4 => theme.blue,
            5 => theme.magenta,
            6 => theme.cyan,
            7 | 15 => theme.foreground,
            9 => theme.red_light,
            10 => theme.green_light,
            11 => theme.yellow_light,
            12 => theme.blue_light,
            13 => theme.magenta_light,
            14 => theme.cyan_light,
            16..=231 => {
                let step = |value: u8| if value == 0 { 0 } else { 55 + u32::from(value) * 40 };
                let index = index - 16;
                rgb((step(index / 36) << 16) | (step(index / 6 % 6) << 8) | step(index % 6)).into()
            }
            _ => {
                let level = 8 + u32::from(index - 232) * 10;
                rgb((level << 16) | (level << 8) | level).into()
            }
        },
        Color::Rgb(r, g, b) => rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{RunningCommand, port_of, shown};

    #[test]
    fn a_narrow_row_has_the_port_of_an_address() {
        let cases = [
            ("http://localhost:23840/", Some(":23840")),
            ("https://127.0.0.1:8443/app", Some(":8443")),
            ("http://[::1]:3000", Some(":3000")),
            ("http://[::1]/", None),
            ("http://app.localhost/a:1", None),
        ];
        for (url, port) in cases {
            assert_eq!(port_of(url), port, "{url}");
        }
    }

    #[test]
    fn a_command_is_listed_once_it_has_run_a_moment() {
        let command = |id: &str, since| RunningCommand { id: id.into(), command: "make".into(), since };
        let commands = [command("old", 100), command("new", 101)];
        let ids = |now| shown(&commands, now).map(|running| running.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids(101), [""; 0]);
        assert_eq!(ids(102), ["old"]);
        assert_eq!(ids(103), ["old", "new"]);
    }
}
