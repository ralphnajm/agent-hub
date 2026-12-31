//! First-run setup: sign in to Claude, `ChatGPT` or both, then choose the repos to
//! work on, found from where Claude Code and Codex were used before, then the
//! MCP servers to import from those agents' own files (a step skipped when
//! there are none). Or everything comes back from a backup, instead of any of it.

use std::path::PathBuf;

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};

use crate::backup::restore;
use crate::repo_discovery;
use crate::ui::assets::provider_icon;
use crate::ui::backups;
use crate::ui::icons::{IconName, icon};
use crate::ui::mcp_import::{self, Choice};
use crate::ui::outcomes::{Outcome, clear, say};
use crate::ui::sizes::{IconSize, SizeExt as _, Text, space};
use crate::ui::subscriptions::{self, Spot, Tone};
use crate::ui::title_bar::{self, TitleBar};
use crate::ui::work_circle::{Look, work_circle};
use ar_agents::{AgentKind, Provider};
use ar_backup::Failure;
use ar_store::mcp::Own;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    SignIn,
    Repos,
    Mcp,
    /// The password of the backup to restore, in place of the others.
    Password,
}

/// What the outcomes of restoring are about.
const RESTORE: &str = "restore";

/// The agents whose own files say what the user worked on.
const USED_BEFORE: [AgentKind; 2] = [AgentKind::Claude, AgentKind::Codex];

/// Setup is done: the repos the user added, and the MCP servers they chose to
/// import of those shown.
#[derive(Debug, Clone)]
pub struct SetupDone {
    pub repos: Vec<PathBuf>,
    pub mcp: Vec<Own>,
    pub mcp_shown: Vec<Own>,
}

struct Repo {
    path: PathBuf,
    selected: bool,
}

/// A backup picked to restore.
struct Restoring {
    file: PathBuf,
    password: Entity<InputState>,
    /// The password typed wasn't its.
    wrong: bool,
    _typed: Subscription,
}

pub struct SetupView {
    /// Whether Hub's helper is there, which signs in to `ChatGPT`.
    has_hub: bool,
    step: Step,
    repos: Vec<Repo>,
    initial_folder: Option<PathBuf>,
    adding: bool,
    /// How many repos were found, once looked for.
    searched: Option<usize>,
    searching: bool,
    /// The MCP servers found in the agents' own files, to choose from.
    mcp: Vec<Choice>,
    /// Looking for them, after the repos.
    looking: bool,
    /// Whether there's nothing yet that a backup would take the place of.
    restores: bool,
    /// The backup picked, while its password is asked for.
    restoring: Option<Restoring>,
    /// A backup is being unpacked, up to the start with what it has.
    unpacking: bool,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<SetupDone> for SetupView {}

impl SetupView {
    pub fn new(has_hub: bool, repos: Vec<PathBuf>, initial_folder: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let initial_folder = initial_folder.filter(|folder| !repos.contains(folder));
        let repos = repos.into_iter().map(|path| Repo { path, selected: true }).collect();
        let (claude, chatgpt) = (subscriptions::global(cx), crate::chatgpt::changes(cx));
        Self {
            has_hub,
            step: Step::SignIn,
            repos,
            initial_folder,
            adding: false,
            searched: None,
            searching: false,
            mcp: Vec::new(),
            looking: false,
            restores: restore::is_offered(&crate::data::hub(cx)),
            restoring: None,
            unpacking: false,
            _subscriptions: [cx.observe(&claude, |_, _, cx| cx.notify()), cx.observe(&chatgpt, |_, _, cx| cx.notify())],
        }
    }

    /// Adds `paths` the user doesn't have yet, selected.
    fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let mut added = 0;
        for path in paths {
            if !self.repos.iter().any(|repo| repo.path == path) {
                self.repos.push(Repo { path, selected: true });
                added += 1;
            }
        }
        added
    }

    fn show_repos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step = Step::Repos;
        if let Some(folder) = self.initial_folder.take() {
            self.check_folders(vec![folder], window, cx);
        }
        cx.notify();
        if self.searching || self.searched.is_some() {
            return;
        }
        self.searching = true;
        let found = cx.background_spawn(async { repo_discovery::discover(&USED_BEFORE) });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                let count = found.len();
                this.add(found);
                this.searched = Some(count);
                this.searching = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn selected_repos(&self) -> Vec<PathBuf> {
        self.repos.iter().filter(|repo| repo.selected).map(|repo| repo.path.clone()).collect()
    }

    /// After the repos: the MCP servers of the agents' files, if there are any.
    fn look_for_mcp(&mut self, cx: &mut Context<Self>) {
        if self.looking {
            return;
        }
        self.looking = true;
        cx.notify();
        let found = crate::mcp::candidates(self.selected_repos(), cx);
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.looking = false;
                this.mcp = mcp_import::choices(found);
                if this.mcp.is_empty() {
                    this.finish(false, cx);
                } else {
                    this.step = Step::Mcp;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Done: with the chosen MCP servers if `import`, else none.
    fn finish(&self, import: bool, cx: &mut Context<Self>) {
        let (mut mcp, mcp_shown) = mcp_import::chosen(&self.mcp);
        if !import {
            mcp.clear();
        }
        cx.emit(SetupDone { repos: self.selected_repos(), mcp, mcp_shown });
    }

    fn toggle_mcp(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(choice) = self.mcp.get_mut(index) {
            choice.chosen = !choice.chosen;
            cx.notify();
        }
    }

    fn add_repos(window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let _ = this.update_in(cx, |this, window, cx| this.check_folders(paths, window, cx));
        })
        .detach();
    }

    fn check_folders(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let mut repos = Vec::new();
            for path in paths {
                let Ok(path) = ar_repo::canonical(&path) else { continue };
                if path.is_dir() && super::repo_init::ensure_repo(path.clone(), cx).await.is_some() {
                    repos.push(path);
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.add(repos);
                this.adding = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks for the backup to restore.
    fn pick_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = backups::test_file() {
            self.picked(file, window, cx);
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Restore".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(file) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |this, window, cx| this.picked(file, window, cx));
        })
        .detach();
    }

    /// Restores `file`, once its password is typed if it has one.
    fn picked(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        clear(RESTORE, cx);
        match ar_backup::needs_password(&file) {
            Ok(false) => self.unpack(file, None, cx),
            Ok(true) => {
                let password = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Password"));
                password.update(cx, |password, cx| password.focus(window, cx));
                let typed = cx.subscribe(&password, |this: &mut Self, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        if let Some(restoring) = &mut this.restoring {
                            restoring.wrong = false;
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.try_password(cx),
                    _ => {}
                });
                self.restoring = Some(Restoring { file, password, wrong: false, _typed: typed });
                self.step = Step::Password;
                cx.notify();
            }
            Err(failure) => say(Outcome::error(backups::from_home(&failure.to_string())).about(RESTORE), cx),
        }
    }

    fn try_password(&mut self, cx: &mut Context<Self>) {
        let Some(Restoring { file, password, .. }) = &self.restoring else { return };
        let (file, password) = (file.clone(), password.read(cx).value().to_string());
        if !password.is_empty() {
            self.unpack(file, Some(password), cx);
        }
    }

    /// Unpacks the backup `file` off the UI thread; then the app starts again with what it has.
    fn unpack(&mut self, file: PathBuf, password: Option<String>, cx: &mut Context<Self>) {
        if self.unpacking {
            return;
        }
        self.unpacking = true;
        clear(RESTORE, cx);
        cx.notify();
        let staged = cx.background_spawn(async move { restore::stage(&file, password.as_deref()) });
        cx.spawn(async move |this, cx| {
            let staged = staged.await;
            let _ = this.update(cx, |this, cx| {
                match staged {
                    // It stays as it is until the app is gone.
                    Ok(()) => return backups::start_again(cx),
                    Err(Failure::WrongPassword) if this.restoring.is_some() => {
                        if let Some(restoring) = &mut this.restoring {
                            restoring.wrong = true;
                        }
                    }
                    Err(failure) => say(Outcome::error(backups::from_home(&failure.to_string())).about(RESTORE), cx),
                }
                this.unpacking = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn render_password(&self, restoring: &Restoring, cx: &mut Context<Self>) -> impl IntoElement {
        let name = restoring.file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // Its line is there from the start, so nothing moves.
        let wrong =
            div().id("restore-wrong").h(Text::Sm.line(cx)).text(Text::Sm, cx).text_color(cx.theme().danger).when(
                restoring.wrong,
                |line| {
                    let says = SharedString::from(Failure::WrongPassword.to_string());
                    line.role(gpui::Role::Alert).aria_label(says.clone()).child(says)
                },
            );
        let empty = restoring.password.read(cx).value().is_empty();
        step(
            "Restore a backup",
            SharedString::from(name),
            v_flex()
                .gap(space::S)
                .child(Input::new(&restoring.password).mask_toggle().disabled(self.unpacking))
                .child(wrong),
            h_flex()
                .justify_between()
                .child(Button::new("back").label("Back").ghost().disabled(self.unpacking).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.step = Step::SignIn;
                        this.restoring = None;
                        cx.notify();
                    },
                )))
                .child(
                    Button::new("restore")
                        .label("Restore")
                        .primary()
                        .loading(self.unpacking)
                        .disabled(empty || self.unpacking)
                        .on_click(cx.listener(|this, _, _, cx| this.try_password(cx))),
                ),
            cx,
        )
    }

    fn render_sign_in(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let rows = v_flex().gap_2().children(Provider::ALL.map(|provider| {
            // Signing in to ChatGPT goes through Hub's helper.
            let usable = provider == Provider::Claude || self.has_hub;
            let (line, tone) = if usable {
                subscriptions::line(provider, cx)
            } else {
                (subscriptions::WITHOUT_HUB.to_owned(), Tone::Plain)
            };
            h_flex()
                .gap_3()
                .px_3()
                .py_2p5()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(provider_icon(provider).size(IconSize::Lg.px()))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(provider.name()))
                        .child(div().text(Text::Sm, cx).truncate().text_color(tone.color(theme)).child(line)),
                )
                .children(subscriptions::buttons(provider, Spot::Row { id: "setup", usable }, cx))
        }));
        // One is enough to start; the other can come later, in Settings.
        let ready = Provider::ALL.into_iter().any(|provider| !subscriptions::lacks(provider, cx));
        let next = Button::new("next")
            .label(if ready { "Next" } else { "Skip" })
            .when(ready, ButtonVariants::primary)
            .when(!ready, ButtonVariants::ghost)
            .disabled(self.unpacking)
            .on_click(cx.listener(|this, _, window, cx| this.show_repos(window, cx)));
        let restore = self.restores.then(|| {
            Button::new("restore-backup")
                .label("Restore a backup…")
                .ghost()
                .loading(self.unpacking)
                .disabled(self.unpacking)
                .on_click(cx.listener(|this, _, window, cx| this.pick_backup(window, cx)))
        });
        let buttons = h_flex().justify_between().child(div().children(restore)).child(next);
        step("Sign in", "One is enough", rows, buttons, cx)
    }

    fn render_repos(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let list = v_flex().id("repos").max_h(px(360.)).overflow_y_scroll().gap_2().children(
            self.repos.iter().enumerate().map(|(index, repo)| {
                let path = &repo.path;
                let selected = repo.selected;
                let name =
                    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                // The whole row toggles the repo, not just its checkbox.
                h_flex()
                    .id(("repo", index))
                    .flex_none()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if selected { theme.ring } else { theme.border })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.muted))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.repos[index].selected = !selected;
                        cx.notify();
                    }))
                    .child(Checkbox::new(("repo-checkbox", index)).checked(selected).on_click(cx.listener(
                        move |this, checked: &bool, _, cx| {
                            // Otherwise the row toggles it back.
                            cx.stop_propagation();
                            this.repos[index].selected = *checked;
                            cx.notify();
                        },
                    )))
                    .child(icon(IconName::Repo, IconSize::Lg).text_color(theme.muted_foreground))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(name)))
                            .child(
                                div()
                                    .text(Text::Sm, cx)
                                    .truncate()
                                    .text_color(theme.muted_foreground)
                                    .child(SharedString::from(tilde(path))),
                            ),
                    )
            }),
        );

        let agents = USED_BEFORE.map(AgentKind::name).join(" and ");
        let description = match &self.searched {
            _ if self.searching => format!("Looking in {agents}…"),
            Some(found @ 1..) => format!("{found} found in {agents}."),
            _ => "The folders your agents work in.".to_owned(),
        };
        let description = h_flex()
            .gap_2()
            .when(self.searching, |this| this.child(work_circle("search-mark", IconSize::Md, Look::Working)))
            .child(SharedString::from(description));
        let selected = self.repos.iter().filter(|repo| repo.selected).count();

        step(
            "Your repos",
            description,
            v_flex().gap_3().when(!self.repos.is_empty(), |this| this.child(list)).child(
                h_flex().child(
                    Button::new("add")
                        .icon(icon(IconName::Plus, IconSize::Sm))
                        .label("Add repos…")
                        .outline()
                        .disabled(self.adding)
                        .on_click(cx.listener(|_, _, window, cx| Self::add_repos(window, cx))),
                ),
            ),
            h_flex()
                .justify_between()
                .child(Button::new("back").label("Back").ghost().on_click(cx.listener(|this, _, _, cx| {
                    this.step = Step::SignIn;
                    cx.notify();
                })))
                .child(
                    Button::new("done")
                        .label("Next")
                        .primary()
                        .disabled(selected == 0 || self.adding)
                        .loading(self.looking)
                        .on_click(cx.listener(|this, _, _, cx| this.look_for_mcp(cx))),
                ),
            cx,
        )
    }

    fn render_mcp(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rows = mcp_import::rows(&self.mcp, "", Self::toggle_mcp, cx);
        let list = v_flex()
            .id("mcp-servers")
            .max_h(px(320.))
            .overflow_y_scroll()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .children(
                rows.into_iter().map(|row| div().border_b_1().border_color(theme.border.opacity(0.5)).child(row)),
            );
        let count = self.mcp.iter().filter(|choice| choice.chosen).count();
        step(
            "MCP servers",
            "Found in Claude Code and Codex, which keep using them. Import the ones Hub and your bots should have too.",
            v_flex().gap_3().child(list).child(mcp_import::connectors_note(cx)),
            h_flex()
                .gap_2()
                .child(Button::new("back").label("Back").ghost().on_click(cx.listener(|this, _, _, cx| {
                    this.step = Step::Repos;
                    cx.notify();
                })))
                .child(div().flex_1())
                .child(
                    Button::new("skip")
                        .label("Skip")
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| this.finish(false, cx))),
                )
                .child(
                    Button::new("import")
                        .label(if count > 0 { format!("Import {count}") } else { "Import".to_owned() })
                        .primary()
                        .disabled(count == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.finish(true, cx))),
                ),
            cx,
        )
    }
}

/// `path` with the home folder as `~`.
fn tilde(path: &std::path::Path) -> String {
    match std::env::home_dir().and_then(|home| path.strip_prefix(home).ok().map(std::path::Path::to_path_buf)) {
        Some(inside) if inside.as_os_str().is_empty() => "~".to_owned(),
        Some(inside) => format!("~{}{}", std::path::MAIN_SEPARATOR, inside.display()),
        None => path.display().to_string(),
    }
}

/// A step of setup: a heading and explanation, its content, and its buttons.
fn step(
    title: &'static str,
    description: impl IntoElement,
    content: impl IntoElement,
    buttons: impl IntoElement,
    cx: &Context<SetupView>,
) -> impl IntoElement {
    v_flex()
        .w_full()
        .max_w(px(560.))
        .mx_auto()
        .px_4()
        .gap_5()
        .child(
            v_flex()
                .gap_1()
                .child(div().text(Text::Xl, cx).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(cx.theme().muted_foreground).child(description)),
        )
        .child(content)
        .child(buttons)
}

impl Render for SetupView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let number = match self.step {
            Step::SignIn | Step::Password => 1,
            Step::Repos => 2,
            Step::Mcp => 3,
        };
        let title_bar = TitleBar::new().child(
            h_flex().w_full().h_full().px_3().justify_between().text(Text::Sm, cx).child(title_bar::brand(cx)).child(
                h_flex()
                    .id("setup-progress")
                    .role(gpui::Role::Image)
                    .aria_label(SharedString::from(format!("Step {number} of 3")))
                    .gap(space::S)
                    .children((1..=3).map(|step| {
                        let color = if step == number { theme.primary } else { theme.muted_foreground.opacity(0.4) };
                        div().size(px(6.)).rounded_full().bg(color)
                    })),
            ),
        );
        let body = match self.step {
            Step::SignIn => self.render_sign_in(cx).into_any_element(),
            Step::Repos => self.render_repos(cx).into_any_element(),
            Step::Mcp => self.render_mcp(cx).into_any_element(),
            Step::Password => match &self.restoring {
                Some(restoring) => self.render_password(restoring, cx).into_any_element(),
                None => self.render_sign_in(cx).into_any_element(),
            },
        };
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(title_bar)
            .child(v_flex().flex_1().min_h_0().justify_center().child(body))
            // The room the status bar has once set up.
            .child(
                div().w_full().h(px(super::status_bar::HEIGHT)).flex_none().px_1().children(super::outcomes::view(cx)),
            )
    }
}
