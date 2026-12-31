//! The App tab of a chat's right panel: the repo's app, run in the folder the chat works in. Before
//! its first start, play over the command it runs; then its name, address and output. The app
//! belongs to the folder ([`ar_store::apps`]), so every chat there shows the same one.
//!
//! The commands to pick from are the user's own (the repo's settings have them too) and those found
//! in the folder's files, which are read off this thread while the tab is on screen.

use std::path::PathBuf;

use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_component::popover::Popover;
use gpui_component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};

use ar_data::{Actor, Entity as _};
use ar_store::apps::{self, AppAction, AppCommand, RepoApp};
use ar_store::processes::{Process, ProcessAction, Status};

use crate::data::{self, Live};
use crate::processes::opened;
use crate::runner::ThreadRunner;
use crate::ui::files::Folder;
use crate::ui::icons::{IconName, icon};
use crate::ui::outcomes::{Outcome, clear, say};
use crate::ui::parts::{Selectable as _, heading_button, text_width_in};
use crate::ui::processes::{Written, address, dot, follow_pill, tick};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Type, space};
use crate::ui::terminal::{TerminalEvent, TerminalView};

/// What the outcomes of starting an app are about.
const ABOUT: &str = "app";

/// How the repo's app is run, and the folder's app as last run.
type State = (RepoApp, Option<Process>);

pub struct AppPanel {
    runner: Entity<ThreadRunner>,
    folder: Entity<Folder>,
    live: Entity<Live<State>>,
    /// The commands the folder's files have, once read, and whether they may have changed since.
    found: Option<Vec<AppCommand>>,
    stale: bool,
    finding: Option<Task<()>>,
    /// Whether the menu of commands is open, and the row its keys are on.
    menu: Option<usize>,
    /// The user's own command, as it's typed.
    own: Entity<InputState>,
    /// The output shown, of this process.
    output: Option<(String, Entity<TerminalView>, Subscription)>,
    /// The start last seen to fail, to say each once.
    failed: Option<(String, u32)>,
    follows: [Subscription; 2],
    _subscriptions: [Subscription; 1],
    _tick: Task<()>,
}

impl AppPanel {
    pub fn new(
        runner: &Entity<ThreadRunner>,
        folder: &Entity<Folder>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let own = cx.new(|cx| InputState::new(window, cx).placeholder("Start command"));
        let typed = cx.subscribe_in(&own, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.enter(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        let live = Self::live(runner, folder, cx);
        let failed = failure(live.read(cx).get().1.as_ref());
        Self {
            follows: Self::follow(&live, folder, cx),
            runner: runner.clone(),
            folder: folder.clone(),
            live,
            found: None,
            stale: true,
            finding: None,
            menu: None,
            own,
            output: None,
            failed,
            _subscriptions: [typed],
            _tick: tick(|this: &Self, cx| this.running(cx), cx),
        }
    }

    fn live(runner: &Entity<ThreadRunner>, folder: &Entity<Folder>, cx: &mut App) -> Entity<Live<State>> {
        let (repo, folder) = (runner.read(cx).cwd().to_path_buf(), folder.read(cx).path().to_path_buf());
        Live::new(
            &[RepoApp::KIND, Process::KIND],
            move |read| Ok((apps::of_repo(read, &repo)?, apps::in_folder(read, &folder)?)),
            cx,
        )
    }

    fn follow(live: &Entity<Live<State>>, folder: &Entity<Folder>, cx: &mut Context<Self>) -> [Subscription; 2] {
        [
            cx.observe(live, |this, _, cx| {
                this.say_failure(cx);
                cx.notify();
            }),
            cx.observe(folder, |this, _, cx| {
                this.stale = true;
                cx.notify();
            }),
        ]
    }

    /// Runs the app of `folder` instead, as when the chat moves to a worktree.
    pub fn set_folder(&mut self, folder: &Entity<Folder>, cx: &mut Context<Self>) {
        self.live = Self::live(&self.runner, folder, cx);
        self.follows = Self::follow(&self.live, folder, cx);
        self.failed = failure(self.live.read(cx).get().1.as_ref());
        self.folder = folder.clone();
        (self.found, self.stale, self.finding) = (None, true, None);
        (self.output, self.menu) = (None, None);
        cx.notify();
    }

    /// Why the app can't run yet: the chat has no folder of its own before its first message.
    pub fn waits(&self, cx: &App) -> Option<&'static str> {
        let runner = self.runner.read(cx);
        (runner.in_worktree && runner.transcript.session_id.is_none())
            .then_some("Runs once the chat has its worktree: send a message first")
    }

    /// The folder's app, while it runs, or since it ended in this run of Agent Hub.
    pub fn process<'a>(&self, cx: &'a App) -> Option<&'a Process> {
        // Until the chat has its worktree, what runs is of the folder it starts from.
        let process = self.live.read(cx).get().1.as_ref().filter(|_| self.waits(cx).is_none());
        process.filter(|process| process.status.is_live() || process.ended.is_some_and(|ended| ended >= opened()))
    }

    fn running(&self, cx: &App) -> bool {
        self.process(cx).is_some_and(|process| process.status == Status::Running)
    }

    /// Says why the app couldn't start, in the chat that started it: there's no output that does.
    fn say_failure(&mut self, cx: &mut Context<Self>) {
        let Some(process) = self.live.read(cx).get().1.clone() else { return };
        let failed = failure(Some(&process));
        if process.thread != self.runner.read(cx).id() || failed == self.failed {
            return;
        }
        self.failed = failed;
        if self.failed.is_some() {
            let why = process.error.clone().unwrap_or_default();
            say(Outcome::error(why).title(format!("Couldn't start {}", process.label())).about(ABOUT), cx);
        } else {
            clear(ABOUT, cx);
        }
    }

    /// Reads the folder's files for commands again, if they may have changed.
    fn find(&mut self, cx: &mut Context<Self>) {
        if !self.stale || self.finding.is_some() {
            return;
        }
        self.stale = false;
        let folder = self.folder.read(cx).path().to_path_buf();
        let work = cx.background_spawn(async move { ar_repo::start::find(&folder) });
        self.finding = Some(cx.spawn(async move |this, cx| {
            let found = work.await;
            let _ = this.update(cx, |this, cx| {
                let command = |found: ar_repo::start::Found| AppCommand {
                    name: found.name,
                    command: found.command,
                    folder: None,
                };
                this.found = Some(found.into_iter().map(command).collect());
                this.finding = None;
                cx.notify();
            });
        }));
    }

    fn choices(&self, cx: &App) -> Vec<AppCommand> {
        self.live.read(cx).get().0.choices(self.found.as_deref().unwrap_or_default())
    }

    /// The command that play runs.
    fn choice(&self, cx: &App) -> Option<AppCommand> {
        self.live.read(cx).get().0.choice(&self.choices(cx))
    }

    fn repo(&self, cx: &App) -> PathBuf {
        self.runner.read(cx).cwd().to_path_buf()
    }

    fn run(&mut self, command: AppCommand, cx: &mut Context<Self>) {
        let (thread, repo) = (self.runner.read(cx).id().to_owned(), self.repo(cx));
        let folder = self.folder.read(cx).path().to_path_buf();
        data::apply(Actor::Operator, AppAction::Run { thread, repo, folder, command }, cx);
    }

    /// Runs what runs, or ran last, again.
    fn run_again(&mut self, cx: &mut Context<Self>) {
        if let Some(command) = self.process(cx).map(command_of) {
            self.run(command, cx);
        }
    }

    /// What picking `command` does: with its output on screen it runs in place of the one there, and
    /// before the first start it's what play runs.
    fn pick(&mut self, command: AppCommand, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        if self.process(cx).is_some() {
            self.run(command, cx);
        } else {
            let repo = self.repo(cx);
            data::apply(Actor::Operator, AppAction::Pick { repo, command }, cx);
        }
    }

    /// The command typed, kept among the user's own; none while there's nothing.
    fn take_own(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AppCommand> {
        let command = AppCommand::new("", &self.own.read(cx).value(), "").ok()?;
        self.own.update(cx, |own, cx| own.set_value("", window, cx));
        let repo = self.repo(cx);
        // One that's there already keeps its name.
        if !self.choices(cx).iter().any(|known| known.runs_as(&command)) {
            data::apply(Actor::Operator, AppAction::Add { repo, command: command.clone() }, cx);
        }
        Some(command)
    }

    /// Enter in the field: its command, or in the menu the row the keys are on.
    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let own = self.take_own(window, cx);
        match self.menu {
            Some(at) => {
                if let Some(command) = own.or_else(|| self.choices(cx).get(at).cloned()) {
                    self.pick(command, window, cx);
                }
            }
            None => {
                if let Some(command) = own {
                    self.run(command, cx);
                }
            }
        }
    }

    fn open_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current(cx);
        let at = self.choices(cx).iter().position(|one| current.as_ref().is_some_and(|current| one.runs_as(current)));
        self.menu = Some(at.unwrap_or_default());
        self.own.update(cx, |own, cx| own.focus(window, cx));
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            self.own.update(cx, |own, cx| own.set_value("", window, cx));
            cx.notify();
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let last = self.choices(cx).len().saturating_sub(1);
        if let Some(at) = &mut self.menu {
            *at = at.saturating_add_signed(by).min(last);
            cx.notify();
        }
    }

    /// The command on screen: what runs or ran, else what play runs.
    fn current(&self, cx: &App) -> Option<AppCommand> {
        self.process(cx).map(command_of).or_else(|| self.choice(cx))
    }

    /// The menu of commands under `trigger`: those there are, and a field for the user's own.
    fn commands_menu(&self, trigger: Button, anchor: Anchor, cx: &mut Context<Self>) -> Popover {
        let (changes, content) = (cx.weak_entity(), cx.weak_entity());
        Popover::new("app-commands")
            .anchor(anchor)
            .open(self.menu.is_some())
            .p_1()
            .trigger_style(StyleRefinement::default().min_w_0().flex_shrink_1())
            .trigger(trigger)
            .on_open_change(move |open, window, cx| {
                let _ =
                    changes.update(
                        cx,
                        |this, cx| {
                            if *open { this.open_menu(window, cx) } else { this.close_menu(window, cx) }
                        },
                    );
            })
            .content(move |_, _, cx| {
                let menu = content.update(cx, |this, cx| this.render_menu(cx));
                menu.unwrap_or_else(|_| div().into_any_element())
            })
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let current = self.current(cx);
        let rows = self.choices(cx).into_iter().enumerate().map(|(index, command)| {
            let picked = current.as_ref().is_some_and(|current| current.runs_as(&command));
            let detail = command.name.is_some().then(|| command.command.clone());
            let label = SharedString::from(command.label().to_owned());
            h_flex()
                .id(("app-command", index))
                .role(gpui::Role::MenuItem)
                .aria_label(label.clone())
                .h(RowHeight::Heading.px(cx))
                .px(space::S)
                .gap(space::S)
                .rounded(theme.radius)
                .cursor_pointer()
                .selectable(self.menu == Some(index), cx)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(detail.is_some(), |name| name.flex_none().max_w(px(140.)))
                        .when(detail.is_none(), |name| name.flex_1().font_family(theme.mono_font_family.clone()))
                        .child(label),
                )
                .children(detail.map(|detail| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(theme.mono_font_family.clone())
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(detail))
                }))
                .children(picked.then(|| icon(IconName::Check, IconSize::Sm).flex_none()))
                .on_click(cx.listener(move |this, _, window, cx| this.pick(command.clone(), window, cx)))
        });
        v_flex()
            .id("app-commands-menu")
            .role(gpui::Role::Menu)
            .aria_label("Commands")
            .w(px(300.))
            .gap(space::XS)
            .typeset(Type::Body, cx)
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(-1, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(1, cx);
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                cx.stop_propagation();
                this.close_menu(window, cx);
            }))
            .child(v_flex().id("app-commands-rows").max_h(px(320.)).overflow_y_scroll().children(rows))
            .child(
                Input::new(&self.own).aria_label("Start command").font_family(theme.mono_font_family.clone()).w_full(),
            )
            .into_any_element()
    }

    /// Before the first start: play, over the command it runs, or over a field for one.
    fn render_first(&self, cx: &mut Context<Self>) -> AnyElement {
        // The files are read in a moment.
        if self.found.is_none() {
            return div().into_any_element();
        }
        let theme = cx.theme().clone();
        let choice = self.choice(cx);
        let ready = choice.is_some() || !self.own.read(cx).value().trim().is_empty();
        let play = Button::new("app-play")
            .size(px(64.))
            .p_0()
            .rounded_full()
            .disabled(!ready)
            .child(icon(IconName::PlayFill, IconSize::Xl))
            .accessibility_label("Start the app")
            .tooltip("Start the app")
            .on_click(cx.listener(|this, _, window, cx| match this.choice(cx) {
                Some(command) => this.run(command, cx),
                None => this.enter(window, cx),
            }));
        let command = match choice {
            Some(command) => {
                let label = SharedString::from(command.label().to_owned());
                let trigger = Button::new("app-command")
                    .outline()
                    .max_w(px(280.))
                    .accessibility_label(format!("Command: {label}"))
                    .tooltip(command.command.clone())
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(space::S)
                            .typeset(Type::Body, cx)
                            .when(command.name.is_none(), |line| line.font_family(theme.mono_font_family.clone()))
                            .child(div().min_w_0().truncate().child(label))
                            .child(icon(IconName::ChevronDown, IconSize::Sm).flex_none()),
                    );
                self.commands_menu(trigger, Anchor::TopCenter, cx).into_any_element()
            }
            None => Input::new(&self.own)
                .aria_label("Start command")
                .font_family(theme.mono_font_family.clone())
                .w_full()
                .max_w(px(240.))
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(space::XL)
            .p(space::L)
            .child(play)
            .child(command)
            .into_any_element()
    }

    /// The app's name, over the menu of commands, and its address.
    fn render_bar(&self, process: &Process, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let label = SharedString::from(process.label());
        let theme = cx.theme();
        let family = if process.name.is_some() { &theme.font_family } else { &theme.mono_font_family };
        let name = text_width_in(&label, family.clone(), Type::Label, window, cx);
        let trigger = Button::new("app-command")
            .ghost()
            .h(px(28.))
            .px(space::S)
            .min_w_0()
            .accessibility_label(format!("Command: {label}"))
            .tooltip(process.command.clone())
            .child(
                h_flex()
                    .min_w_0()
                    .gap(space::XS)
                    .typeset(Type::Label, cx)
                    .when(process.name.is_none(), |line| line.font_family(cx.theme().mono_font_family.clone()))
                    .child(div().min_w_0().truncate().child(label))
                    .child(
                        icon(IconName::ChevronDown, IconSize::Sm).flex_none().text_color(cx.theme().muted_foreground),
                    ),
            );
        let url = process.url.clone().filter(|_| process.status == Status::Running);
        h_flex()
            .flex_none()
            .h(RowHeight::List.px(cx))
            .pl(space::L)
            .pr(space::M)
            .gap(space::XS)
            .typeset(Type::Body, cx)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(dot("app-state", process, cx))
            .child(self.commands_menu(trigger, Anchor::TopLeft, cx))
            .child(div().flex_1())
            .children(url.map(|url| {
                // The dot, the menu's caret and the arrow, with the room around them.
                let written = Written::beside(&url, name, px(110.), window, cx);
                address(url, true, &written, cx)
            }))
            .into_any_element()
    }

    /// The output of `process`, attached to it.
    fn output(&mut self, process: &Process, cx: &mut Context<Self>) -> Entity<TerminalView> {
        if let Some((of, terminal, _)) = &self.output
            && *of == process.id
        {
            return terminal.clone();
        }
        let (id, folder) = (process.id.clone(), process.folder.clone());
        // Its log starts with the command itself.
        let terminal = cx.new(|cx| TerminalView::process(id.clone(), None, folder, false, cx));
        let changed = cx.subscribe(&terminal, |_, _, event, cx| {
            if *event == TerminalEvent::Changed {
                cx.notify();
            }
        });
        self.output = Some((id, terminal.clone(), changed));
        terminal
    }

    /// Restart and Stop for the end of the tabs' row, or play in Stop's place once it ended.
    pub fn actions(panel: &Entity<Self>, cx: &App) -> Vec<AnyElement> {
        let this = panel.read(cx);
        let Some(process) = this.process(cx) else { return Vec::new() };
        let on = |act: fn(&mut Self, &mut Context<Self>)| {
            let panel = panel.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| panel.update(cx, act)
        };
        if !process.status.is_live() {
            let play = heading_button("app-start", IconName::Play, "Start the app").on_click(on(Self::run_again));
            return vec![play.into_any_element()];
        }
        let stop = |this: &mut Self, cx: &mut Context<Self>| {
            if let Some(id) = this.process(cx).map(|process| process.id.clone()) {
                data::apply(Actor::Operator, ProcessAction::Stop { id }, cx);
            }
        };
        vec![
            heading_button("app-restart", IconName::RotateCw, "Restart the app")
                .on_click(on(Self::run_again))
                .into_any_element(),
            heading_button("app-stop", IconName::Stop, "Stop the app")
                .disabled(process.status == Status::Stopping)
                .on_click(on(stop))
                .into_any_element(),
        ]
    }
}

/// The run of `process` that couldn't start, if it couldn't.
fn failure(process: Option<&Process>) -> Option<(String, u32)> {
    process.filter(|process| process.status == Status::Failed).map(|process| (process.id.clone(), process.run))
}

/// The command `process` runs, as it's picked.
fn command_of(process: &Process) -> AppCommand {
    let within = process.app.as_ref().and_then(|app| process.folder.strip_prefix(&app.folder).ok());
    AppCommand {
        name: process.name.clone(),
        command: process.command.clone(),
        folder: within.filter(|folder| !folder.as_os_str().is_empty()).map(std::path::Path::to_path_buf),
    }
}

impl Render for AppPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.find(cx);
        let Some(process) = self.process(cx).cloned() else {
            return self.render_first(cx);
        };
        let terminal = self.output(&process, cx);
        let follow = terminal.read(cx).is_scrolled_up().then(|| {
            let terminal = terminal.clone();
            follow_pill(move |_, _, cx| terminal.update(cx, TerminalView::scroll_to_end), cx)
        });
        v_flex()
            .size_full()
            .child(self.render_bar(&process, window, cx))
            .child(
                div()
                    .id("app-output")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(cx.theme().background)
                    .child(terminal)
                    .children(follow),
            )
            .into_any_element()
    }
}
