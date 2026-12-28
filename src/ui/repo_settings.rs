//! A repo's settings: its agent setup as the agent's files say:
//! commands and skills, subagents, hooks, permission rules, environment and
//! model. The agent's connector reads the setup from the agent's own files
//! ([`ar_agents::Adapter::repo_config`]) into the data layer
//! (`ar_data::catalog`), which this follows.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui::{AppContext as _, Entity};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use crate::data::{self, Live};
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_agents::config::{Decision, RepoConfig, Scope};
use ar_agents::{DetectedAgent, Source};
use ar_data::Actor;
use ar_data::Entity as _;
use ar_data::catalog::{Asked, CatalogAction, RepoSetup, repo_id};
use ar_repo::checks::{self, Check, ChecksFile};
use ar_store::git_fetch::{AutoFetch, FetchAction, Fetches, fetchable};
use ar_store::git_refs::{self, GitRefs};
use ar_store::worktree_sweep::{self, SweepAction, SweepRequest, WorktreeSummary};
use ar_tasks::connection::{Connection, RepoSync, repo_sync_off};
use ar_tasks::{ConnectionAction, Host};

/// The repo's worktrees as last swept, and whether a sweep waits.
type Worktrees = (Option<WorktreeSummary>, bool);

/// The GitHub connection and the repos whose pull requests are switched off.
type Pulls = (Option<Connection>, BTreeSet<PathBuf>);

/// The widest the settings read.
const COLUMN: f32 = 760.;

pub struct RepoSettingsView {
    repo: PathBuf,
    /// The agent whose setup is shown; none, only the worktrees are.
    agent: Option<DetectedAgent>,
    /// The worktrees the agents made in the repo, followed.
    worktrees: Entity<Live<Worktrees>>,
    /// The setup, once read.
    config: Option<RepoConfig>,
    /// The setup in the data layer, followed once asked for.
    setup: Option<Entity<Live<Option<RepoSetup>>>>,
    /// The GitHub connection and what the repo's own setting says, followed.
    pulls: Entity<Live<Pulls>>,
    /// Whether it's fetched by itself; none without a remote to fetch.
    fetched: Entity<Live<Option<bool>>>,
    /// Whether its origin is on github.com, once asked.
    on_github: Option<bool>,
    /// Drawn inside another page, which scrolls it.
    embedded: bool,
    /// The repo's checks file as its main checkout has it: none without one, or what's wrong with it.
    checks: Result<Option<ChecksFile>, Vec<String>>,
    /// The fields of the check being added, made with the first draw.
    add: Option<AddCheck>,
}

/// The fields of a new check.
struct AddCheck {
    name: Entity<InputState>,
    command: Entity<InputState>,
    paths: Entity<InputState>,
}

impl RepoSettingsView {
    pub fn new(repo: PathBuf, agent: Option<DetectedAgent>, cx: &mut Context<Self>) -> Self {
        let path = repo.clone();
        let kinds = &[WorktreeSummary::KIND, SweepRequest::KIND];
        let worktrees = Live::new(
            kinds,
            move |read| Ok((worktree_sweep::summary(read, &path)?, worktree_sweep::asked(read, &path)?)),
            cx,
        );
        cx.observe(&worktrees, |_, _, cx| cx.notify()).detach();
        let pulls = Live::new(
            &[Connection::KIND, RepoSync::KIND],
            |read| Ok((ar_tasks::connection::connection(read, Host::Github)?, repo_sync_off(read)?)),
            cx,
        );
        cx.observe(&pulls, |_, _, cx| cx.notify()).detach();
        let path = repo.clone();
        let fetched = Live::new(
            &[AutoFetch::KIND, GitRefs::KIND],
            move |read| {
                let can = git_refs::refs(read, &path)?.is_some_and(|kept| fetchable(&kept.refs).next().is_some());
                Ok(if can { Some(Fetches::of(read, &path)?.auto) } else { None })
            },
            cx,
        );
        cx.observe(&fetched, |_, _, cx| cx.notify()).detach();
        let path = repo.clone();
        let hosted = cx.background_spawn(async move { ar_profiles::github_repository(&path).is_some() });
        cx.spawn(async move |this, cx| {
            let hosted = hosted.await;
            let _ = this.update(cx, |this, cx| {
                this.on_github = Some(hosted);
                cx.notify();
            });
        })
        .detach();
        let checks = checks::read(&repo);
        let mut this = Self {
            repo,
            agent,
            worktrees,
            config: None,
            setup: None,
            pulls,
            fetched,
            on_github: None,
            embedded: false,
            checks,
            add: None,
        };
        this.reload(cx);
        this
    }

    /// Drawn inside another page, which scrolls it: its sections only.
    pub fn embed(&mut self) {
        self.embedded = true;
    }

    /// The agent whose setup is shown.
    pub fn agent_kind(&self) -> Option<ar_agents::AgentKind> {
        self.agent.as_ref().map(|agent| agent.kind)
    }

    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// Has the agent's connector read the setup again, in the background.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.checks = checks::read(&self.repo);
        let Some(agent) = self.agent.as_ref().map(|agent| agent.kind) else { return };
        let repo = self.repo.clone();
        data::apply(Actor::App, CatalogAction::Ask { agent, repo: repo.clone(), asked: Asked::Setup }, cx);
        if self.setup.is_none() {
            let id = repo_id(agent, &repo);
            let setup = Live::new(&[RepoSetup::KIND], move |read| read.get::<RepoSetup>(&id), cx);
            cx.observe(&setup, |this: &mut Self, setup, cx| {
                this.config = setup.read(cx).get().as_ref().map(|setup| setup.config.clone());
                cx.notify();
            })
            .detach();
            self.config = setup.read(cx).get().as_ref().map(|setup| setup.config.clone());
            self.setup = Some(setup);
        }
    }

    /// The view's part of the window's top bar.
    pub fn render_header(&self, cx: &App) -> AnyElement {
        let name = self.repo.file_name().map_or_default(|name| name.to_string_lossy().into_owned());
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl_4()
            .gap_2()
            .text(Text::Sm, cx)
            .child(icon(IconName::Settings, IconSize::Sm).text_color(cx.theme().muted_foreground))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(name)))
            .children(
                self.agent.as_ref().map(|agent| div().text_color(cx.theme().muted_foreground).child(agent.kind.name())),
            )
            .into_any_element()
    }
}

impl RepoSettingsView {
    /// Writes `change` of the checks file into the repo's checkout, and reads it again.
    fn change_checks(&mut self, change: impl FnOnce(&mut ChecksFile), cx: &mut Context<Self>) {
        let mut file = match &self.checks {
            Ok(file) => file.clone().unwrap_or_default(),
            Err(_) => return,
        };
        change(&mut file);
        if let Err(err) = checks::write(&self.repo, &file) {
            tracing::warn!("Couldn't write the checks file: {err:#}");
        }
        self.checks = checks::read(&self.repo);
        cx.notify();
    }

    fn add_check(&mut self, cx: &mut Context<Self>) {
        let Some(add) = &self.add else { return };
        let (name, command, paths) = (
            add.name.read(cx).value().trim().to_owned(),
            add.command.read(cx).value().trim().to_owned(),
            add.paths.read(cx).value().to_string(),
        );
        if name.is_empty() || command.is_empty() {
            return;
        }
        let paths: Vec<String> =
            paths.split(',').map(str::trim).filter(|path| !path.is_empty()).map(str::to_owned).collect();
        let check = Check {
            name,
            command,
            paths,
            dir: None,
            env: std::collections::BTreeMap::new(),
            timeout_minutes: None,
            required: true,
        };
        let problems = ChecksFile { checks: vec![check.clone()], ..ChecksFile::default() }.problems();
        if !problems.is_empty() {
            tracing::info!("Not a check: {}", problems.join("; "));
            return;
        }
        self.change_checks(|file| file.checks.push(check), cx);
    }

    /// The repo's checks: what a review runs, and the gate before it merges. They're edited in
    /// `.agent-hub/checks.json` in the repo's checkout, which agents read and write too.
    fn checks_section(&self, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let mut rows: Vec<AnyElement> = Vec::new();
        match &self.checks {
            Err(problems) => {
                for problem in problems {
                    rows.push(
                        row(cx)
                            .id("checks-invalid")
                            .role(gpui::Role::Alert)
                            .child(icon(IconName::CircleX, IconSize::Sm).text_color(theme.danger))
                            .child(div().text_color(theme.danger).child(SharedString::from(problem.clone())))
                            .into_any_element(),
                    );
                }
                rows.push(
                    row(cx)
                        .child(muted(format!("Fix {} to edit the checks here", checks::FILE), cx))
                        .into_any_element(),
                );
            }
            Ok(file) => {
                let file_ref = file.clone().unwrap_or_default();
                for (key, label, on) in [
                    ("fetch", "Fetch the base branch before a merge", file_ref.gate.fetch_base),
                    ("rebase", "Require the branch to be rebased on the base", file_ref.gate.require_rebased),
                ] {
                    rows.push(
                        row(cx)
                            .child(name(label))
                            .child(div().flex_1().min_w_0())
                            .child(
                                Switch::new(SharedString::from(format!("checks-gate-{key}")))
                                    .checked(on)
                                    .accessibility_label(label)
                                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.change_checks(
                                            |file| {
                                                if key == "fetch" {
                                                    file.gate.fetch_base = on;
                                                } else {
                                                    file.gate.require_rebased = on;
                                                }
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .into_any_element(),
                    );
                }
                for (n, check) in file_ref.checks.iter().enumerate() {
                    let required = check.required;
                    let paths = if check.paths.is_empty() { "always".to_owned() } else { check.paths.join(", ") };
                    rows.push(
                        row(cx)
                            .id(SharedString::from(format!("check-setting-{n}")))
                            .child(name(&check.name))
                            .child(div().flex_1().min_w_0().child(mono(format!("{} · {paths}", check.command), cx)))
                            .child(
                                Switch::new(SharedString::from(format!("check-required-{n}")))
                                    .checked(required)
                                    .accessibility_label(format!("Require {}", check.name))
                                    .tooltip("A merge waits for it to pass")
                                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.change_checks(
                                            |file| {
                                                if let Some(check) = file.checks.get_mut(n) {
                                                    check.required = on;
                                                }
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("check-remove-{n}")))
                                    .icon(icon(IconName::Trash, IconSize::Sm))
                                    .ghost()
                                    .small()
                                    .tooltip("Remove the check")
                                    .accessibility_label(format!("Remove {}", check.name))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.change_checks(
                                            |file| {
                                                if n < file.checks.len() {
                                                    file.checks.remove(n);
                                                }
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .into_any_element(),
                    );
                }
                if let Some(add) = &self.add {
                    rows.push(
                        row(cx)
                            .child(div().w(px(140.)).child(Input::new(&add.name)))
                            .child(div().flex_1().min_w_0().child(Input::new(&add.command)))
                            .child(div().flex_1().min_w_0().child(Input::new(&add.paths)))
                            .child(
                                Button::new("check-add")
                                    .icon(icon(IconName::Plus, IconSize::Sm))
                                    .label("Add")
                                    .small()
                                    .outline()
                                    .on_click(cx.listener(|this, _, _, cx| this.add_check(cx))),
                            )
                            .into_any_element(),
                    );
                }
                if file.is_none() {
                    rows.insert(
                        0,
                        row(cx)
                            .child(muted(format!("No checks yet: {} is made with the first one", checks::FILE), cx))
                            .into_any_element(),
                    );
                }
            }
        }
        v_flex()
            .gap_2()
            .child(div().text(Text::Base, cx).font_weight(FontWeight::SEMIBOLD).child("Checks"))
            .child(list(false, rows.into_iter(), cx))
            .into_any_element()
    }

    /// The worktrees the agents made in the repo, with their disk use as last
    /// swept, and Clean up now, which sweeps it again.
    fn worktrees_section(&self, cx: &App) -> AnyElement {
        let (summary, asked) = self.worktrees.read(cx).get().clone();
        let description = summary.map_or_else(
            || "Not looked at yet".to_owned(),
            |summary| {
                let count = summary.worktrees.len();
                let listed = if count == 1 { "1 worktree".to_owned() } else { format!("{count} worktrees") };
                format!("{listed} · {}", super::settings::size_label(summary.bytes()))
            },
        );
        let repo = self.repo.clone();
        let clean = Button::new("clean-up-worktrees")
            .label(if asked { "Cleaning up…" } else { "Clean up now" })
            .small()
            .outline()
            .disabled(asked)
            .on_click(move |_, _, cx| {
                data::apply(Actor::Operator, SweepAction::Ask { repo: repo.clone() }, cx);
            });
        let rows = std::iter::once(
            row(cx)
                .child(name("Worktrees"))
                .child(div().flex_1().min_w_0().child(muted(description, cx)))
                .child(clean)
                .into_any_element(),
        );
        v_flex()
            .gap_2()
            .child(div().text(Text::Base, cx).font_weight(FontWeight::SEMIBOLD).child("Worktrees"))
            .child(list(false, rows, cx))
            .into_any_element()
    }

    /// Whether the repo's remotes are fetched by themselves; nothing without one that can be.
    fn fetch_section(&self, cx: &App) -> Option<AnyElement> {
        const LABEL: &str = "Fetch while its history is open";
        let on = (*self.fetched.read(cx).get())?;
        let repo = self.repo.clone();
        let control =
            Switch::new("repo-auto-fetch").checked(on).accessibility_label(LABEL).on_click(move |on: &bool, _, cx| {
                data::apply(Actor::Operator, FetchAction::SetAuto { root: repo.clone(), on: *on }, cx);
            });
        let rows = std::iter::once(
            row(cx).child(name(LABEL)).child(div().flex_1().min_w_0()).child(control).into_any_element(),
        );
        Some(
            v_flex()
                .gap_2()
                .child(div().text(Text::Base, cx).font_weight(FontWeight::SEMIBOLD).child("Remotes"))
                .child(list(false, rows, cx))
                .into_any_element(),
        )
    }

    /// Whether the repo's pull requests sync from GitHub, for a repo whose origin is there. Nothing
    /// for the others; where GitHub isn't enabled, a pointer to enabling it.
    fn github_section(&self, cx: &App) -> Option<AnyElement> {
        const LABEL: &str = "Sync pull requests from GitHub";
        let (connection, off) = self.pulls.read(cx).get().clone();
        let connection = connection.filter(|connection| connection.on);
        let listed = connection.as_ref().and_then(|connection| connection.repos.iter().find(|r| r.path == self.repo));
        let control = match listed {
            Some(listed) => {
                let (repo, reachable) = (self.repo.clone(), listed.reachable);
                Switch::new("repo-github-pulls")
                    .checked(reachable && !off.contains(&self.repo))
                    .disabled(!reachable)
                    .accessibility_label(LABEL)
                    .when(!reachable, |this| this.tooltip("This token can't see the repo on GitHub"))
                    .on_click(move |on: &bool, _, cx| {
                        data::apply(Actor::Operator, ConnectionAction::SetRepo { repo: repo.clone(), on: *on }, cx);
                    })
                    .into_any_element()
            }
            None if connection.is_none() && self.on_github == Some(true) => {
                muted("Enable GitHub in Settings › Integrations".to_owned(), cx).into_any_element()
            }
            None => return None,
        };
        let rows = std::iter::once(
            row(cx).child(name(LABEL)).child(div().flex_1().min_w_0()).child(control).into_any_element(),
        );
        Some(
            v_flex()
                .gap_2()
                .child(div().text(Text::Base, cx).font_weight(FontWeight::SEMIBOLD).child("GitHub"))
                .child(list(false, rows, cx))
                .into_any_element(),
        )
    }

    /// The agent's setup: what its files declare for the repo.
    fn setup_sections(config: &RepoConfig, cx: &App) -> Vec<AnyElement> {
        let theme = cx.theme();
        let commands = config.commands.iter().map(|command| {
            row(cx)
                .child(icon(if command.skill { IconName::Sparkles } else { IconName::SquareSlash }, IconSize::Sm))
                .child(name(&format!("/{}", command.name)))
                .child(badge(source_label(command.source), cx))
                .when_some(command.argument_hint.clone(), |this, hint| this.child(mono(hint, cx)))
                .child(muted(command.description.clone(), cx))
                .into_any_element()
        });
        let subagents = config.subagents.iter().map(|subagent| {
            row(cx)
                .child(icon(IconName::Bot, IconSize::Sm))
                .child(name(&subagent.name))
                .child(badge(source_label(subagent.source), cx))
                .child(muted(subagent.description.clone(), cx))
                .into_any_element()
        });
        let hooks = config.hooks.iter().map(|hook| {
            row(cx)
                .child(name(&hook.event))
                .when_some(hook.matcher.clone(), |this, matcher| this.child(muted(matcher, cx)))
                .child(badge(scope_label(hook.scope), cx))
                .child(mono(hook.command.clone(), cx))
                .into_any_element()
        });
        let rules = config.permissions.iter().map(|rule| {
            let (word, color) = match rule.decision {
                Decision::Allow => ("Allow", theme.success),
                Decision::Ask => ("Ask", theme.warning),
                Decision::Deny => ("Deny", theme.danger),
            };
            row(cx)
                .child(div().w(px(48.)).flex_none().text_color(color).child(word))
                .child(mono(rule.rule.clone(), cx))
                .child(badge(scope_label(rule.scope), cx))
                .into_any_element()
        });
        let general: Vec<AnyElement> = [
            config.model.as_ref().map(|(model, scope)| ("Model", model.clone(), *scope)),
            config.default_mode.as_ref().map(|(mode, scope)| ("Permission mode", mode.clone(), *scope)),
        ]
        .into_iter()
        .flatten()
        .map(|(label, value, scope)| {
            row(cx)
                .child(div().w(px(140.)).flex_none().child(label))
                .child(mono(value, cx))
                .child(badge(scope_label(scope), cx))
                .into_any_element()
        })
        .chain(config.env.iter().map(|(variable, scope)| {
            row(cx)
                .child(div().w(px(140.)).flex_none().child("Environment"))
                .child(mono(variable.clone(), cx))
                .child(badge(scope_label(*scope), cx))
                .into_any_element()
        }))
        .collect();
        let general_empty = general.is_empty();
        vec![
            section("Commands and skills", config.commands.is_empty(), commands, cx),
            section("Subagents", config.subagents.is_empty(), subagents, cx),
            section("Hooks", config.hooks.is_empty(), hooks, cx),
            section("Permissions", config.permissions.is_empty(), rules, cx),
            section("General", general_empty, general.into_iter(), cx),
        ]
    }
}

impl Render for RepoSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.add.is_none() {
            self.add = Some(AddCheck {
                name: cx.new(|cx| InputState::new(window, cx).placeholder("Name, such as tests")),
                command: cx.new(|cx| InputState::new(window, cx).placeholder("Command, such as make test")),
                paths: cx
                    .new(|cx| InputState::new(window, cx).placeholder("Only for changes to (globs, comma-separated)")),
            });
        }
        let theme = cx.theme();
        // The setup shows once read; a repo with no agent has none.
        let setup = match (&self.agent, &self.config) {
            (Some(_), None) => return div().size_full().bg(theme.background).into_any_element(),
            (_, config) => config.as_ref().map(|config| Self::setup_sections(config, cx)),
        };
        let embedded = self.embedded;
        let sections = v_flex()
            .w_full()
            .max_w(px(COLUMN))
            .mx_auto()
            .when(!embedded, |this| this.px_4().py_8())
            .gap_8()
            .text(Text::Sm, cx)
            .child(self.worktrees_section(cx))
            .children(self.fetch_section(cx))
            .children(self.github_section(cx))
            .child(self.checks_section(cx))
            .children(setup.unwrap_or_default());
        if embedded {
            return sections.into_any_element();
        }
        div()
            .id("repo-settings")
            .size_full()
            .bg(theme.background)
            .overflow_y_scrollbar()
            .child(sections)
            .into_any_element()
    }
}

/// A titled list, or "None" under the title.
fn section(title: &'static str, empty: bool, rows: impl Iterator<Item = AnyElement>, cx: &App) -> AnyElement {
    v_flex()
        .gap_2()
        .child(div().text(Text::Base, cx).font_weight(FontWeight::SEMIBOLD).child(title))
        .child(list(empty, rows, cx))
        .into_any_element()
}

/// Rows in a frame, or "None".
pub(super) fn list(empty: bool, rows: impl Iterator<Item = AnyElement>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary.opacity(0.35))
        .when(empty, |this| this.child(div().px_3().py_2p5().text_color(theme.muted_foreground).child("None")))
        .children(rows.map(|row| div().border_b_1().border_color(theme.border.opacity(0.5)).child(row)))
}

pub(super) fn row(_cx: &App) -> gpui::Div {
    h_flex().min_w_0().px_3().py_2p5().gap_2p5()
}

pub(super) fn name(text: &str) -> impl IntoElement {
    div().flex_none().font_weight(FontWeight::MEDIUM).child(SharedString::from(text.to_owned()))
}

pub(super) fn muted(text: String, cx: &App) -> impl IntoElement {
    div().min_w_0().truncate().text_color(cx.theme().muted_foreground).child(SharedString::from(text))
}

pub(super) fn mono(text: String, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .min_w_0()
        .truncate()
        .font_family(theme.mono_font_family.clone())
        .text_color(theme.muted_foreground)
        .child(SharedString::from(text))
}

pub(super) fn badge(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .flex_none()
        .px_1p5()
        .rounded_sm()
        .border_1()
        .border_color(theme.border)
        .text(Text::Xs, cx)
        .text_color(theme.muted_foreground)
        .child(text.into())
}

fn scope_label(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "User",
        Scope::Project => "Repo",
        Scope::Local => "Local",
    }
}

fn source_label(source: Source) -> &'static str {
    match source {
        Source::Builtin => "Built in",
        Source::User => "User",
        Source::Project => "Repo",
        Source::Plugin => "Plugin",
        Source::Account => "Account",
        Source::Unknown => "Other",
    }
}
