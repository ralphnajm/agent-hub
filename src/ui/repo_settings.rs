//! A repo's settings: its agent setup as the agent's files say:
//! commands and skills, subagents, hooks, permission rules, environment and
//! model. The agent's connector reads the setup from the agent's own files
//! ([`ar_agents::Adapter::repo_config`]) into the data layer
//! (`ar_data::catalog`), which this follows.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
    px,
};
use gpui::{AppContext as _, Entity};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use crate::data::{self, Live};
use crate::ui::app_settings::AppSettings;
use crate::ui::icons::{IconName, icon};
use crate::ui::outcomes::{Outcome, say};
use crate::ui::parts::{SettingRow, heading_button, settings_group, settings_note, settings_page};
use crate::ui::sizes::{IconSize, SizeExt as _, Text, space};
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
    /// How its app is run.
    app: Entity<AppSettings>,
    /// The check being added.
    add: Option<AddCheck>,
}

/// The fields of a new check.
struct AddCheck {
    name: Entity<InputState>,
    command: Entity<InputState>,
    paths: Entity<InputState>,
    _events: [Subscription; 3],
}

impl AddCheck {
    /// Whether it has what a check needs.
    fn ready(&self, cx: &App) -> bool {
        [&self.name, &self.command].iter().all(|input| !input.read(cx).value().trim().is_empty())
    }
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
        let app = cx.new(|cx| AppSettings::new(&repo, cx));
        let mut this = Self {
            repo,
            app,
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
            say(Outcome::error(format!("Couldn't write {}: {err:#}", checks::FILE)).about("repo-checks"), cx);
        }
        self.checks = checks::read(&self.repo);
        cx.notify();
    }

    /// Shows the fields of a new check, under the others.
    fn open_check_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let (name, command, paths) =
            (field("tests", window, cx), field("make test", window, cx), field("src/**, *.md", window, cx));
        let events = [&name, &command, &paths].map(|input| {
            cx.subscribe(input, |this: &mut Self, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.add_check(cx),
                // Add is there once there's something to add.
                InputEvent::Change => cx.notify(),
                _ => {}
            })
        });
        name.update(cx, |name, cx| name.focus(window, cx));
        self.add = Some(AddCheck { name, command, paths, _events: events });
        cx.notify();
    }

    fn add_check(&mut self, cx: &mut Context<Self>) {
        let Some(add) = self.add.as_ref().filter(|add| add.ready(cx)) else { return };
        let (name, command, paths) = (
            add.name.read(cx).value().trim().to_owned(),
            add.command.read(cx).value().trim().to_owned(),
            add.paths.read(cx).value().to_string(),
        );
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
        let mut file = self.checks.clone().ok().flatten().unwrap_or_default();
        file.checks.push(check.clone());
        let problems = file.problems();
        if !problems.is_empty() {
            // Without where in the file it would be.
            let said =
                problems.iter().map(|problem| problem.split_once("].").map_or(problem.as_str(), |(_, said)| said));
            say(Outcome::warning(said.collect::<Vec<_>>().join("; ")).about("repo-checks"), cx);
            return;
        }
        self.add = None;
        self.change_checks(|file| file.checks.push(check), cx);
    }

    /// The fields of a new check: its name and command, and which changes it's for.
    fn check_form(add: &AddCheck, new_file: bool, cx: &Context<Self>) -> AnyElement {
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(space::XS)
                .child(div().text_color(cx.theme().muted_foreground).child(label))
                .child(Input::new(input).aria_label(label))
        };
        v_flex()
            .py(space::S)
            .gap(space::S)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(space::S)
                    // One under the other once the page is narrower than 560.
                    .child(field("Name", &add.name).flex_basis(px(180.)))
                    .child(field("Command", &add.command).flex_basis(px(372.))),
            )
            .child(field("Paths (optional)", &add.paths))
            .children(new_file.then(|| settings_note(format!("Makes {} in the repo", checks::FILE), cx)))
            .child(
                h_flex()
                    .gap(space::S)
                    .child(
                        Button::new("check-add")
                            .label("Add")
                            .small()
                            .primary()
                            .disabled(!add.ready(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.add_check(cx))),
                    )
                    .child(Button::new("check-cancel").label("Cancel").small().ghost().on_click(cx.listener(
                        |this, _, _, cx| {
                            this.add = None;
                            cx.notify();
                        },
                    ))),
            )
            .into_any_element()
    }

    /// The repo's checks: what a review runs, and the gate before it merges. They're edited in
    /// `.agent-hub/checks.json` in the repo's checkout, which agents read and write too.
    fn checks_section(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let mut rows: Vec<AnyElement> = Vec::new();
        let file = match &self.checks {
            Err(problems) => {
                for (n, problem) in problems.iter().enumerate() {
                    rows.push(
                        h_flex()
                            .id(("checks-invalid", n))
                            .role(gpui::Role::Alert)
                            .aria_label(SharedString::from(problem.clone()))
                            .py(space::XS)
                            .gap(space::S)
                            .text_color(theme.danger)
                            .child(icon(IconName::CircleX, IconSize::Sm))
                            .child(div().min_w_0().child(SharedString::from(problem.clone())))
                            .into_any_element(),
                    );
                }
                rows.push(
                    settings_note(format!("Fix {} to edit the checks here", checks::FILE), cx).into_any_element(),
                );
                return settings_group("Checks", None, rows, cx);
            }
            Ok(file) => file,
        };
        let gate = file.as_ref().map_or_default(|file| file.gate);
        for (key, label, on) in [
            ("fetch", "Fetch the base branch before a merge", gate.fetch_base),
            ("rebase", "Require the branch to be rebased on the base", gate.require_rebased),
        ] {
            let control = Switch::new(SharedString::from(format!("checks-gate-{key}")))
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
                }));
            rows.push(SettingRow::new(format!("gate-{key}"), label).control(control).build(cx).into_any_element());
        }
        for (n, check) in file.iter().flat_map(|file| &file.checks).enumerate() {
            let what = std::iter::once(check.command.clone())
                .chain((!check.paths.is_empty()).then(|| check.paths.join(", ")))
                .collect::<Vec<_>>()
                .join(" · ");
            let remove = Button::new(SharedString::from(format!("check-remove-{n}")))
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
                }));
            let required = Switch::new(SharedString::from(format!("check-required-{n}")))
                .checked(check.required)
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
                }));
            rows.push(
                SettingRow::new(format!("check-setting-{n}"), check.name.clone())
                    .detail(mono(what, cx))
                    .control(remove)
                    .control(required)
                    .build(cx)
                    .into_any_element(),
            );
        }
        rows.extend(self.add.as_ref().map(|add| Self::check_form(add, file.is_none(), cx)));
        let add = heading_button("open-check-form", IconName::Plus, "Add check")
            .disabled(self.add.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.open_check_form(window, cx)));
        settings_group("Checks", Some(add.into_any_element()), rows, cx)
    }

    /// The worktrees the agents made in the repo, with their disk use as last swept, and Clean up now,
    /// which sweeps it again. Nothing without any.
    fn worktrees_row(&self, cx: &App) -> Option<AnyElement> {
        let (summary, asked) = self.worktrees.read(cx).get().clone();
        let summary = summary.filter(|summary| asked || !summary.worktrees.is_empty())?;
        let detail = format!("{} · {}", summary.worktrees.len(), super::settings::size_label(summary.bytes()));
        let repo = self.repo.clone();
        let clean = Button::new("clean-up-worktrees")
            .label(if asked { "Cleaning up…" } else { "Clean up now" })
            .small()
            .outline()
            .disabled(asked)
            .on_click(move |_, _, cx| {
                data::apply(Actor::Operator, SweepAction::Ask { repo: repo.clone() }, cx);
            });
        let row = SettingRow::new("worktrees", "Worktrees").detail(muted(detail, cx)).control(clean);
        Some(row.build(cx).into_any_element())
    }

    /// Whether the repo's remotes are fetched by themselves; nothing without one that can be.
    fn fetch_row(&self, cx: &App) -> Option<AnyElement> {
        const LABEL: &str = "Fetch while its history is open";
        let on = (*self.fetched.read(cx).get())?;
        let repo = self.repo.clone();
        let control =
            Switch::new("repo-auto-fetch").checked(on).accessibility_label(LABEL).on_click(move |on: &bool, _, cx| {
                data::apply(Actor::Operator, FetchAction::SetAuto { root: repo.clone(), on: *on }, cx);
            });
        Some(SettingRow::new("fetch", LABEL).control(control).build(cx).into_any_element())
    }

    /// Whether the repo's pull requests sync from GitHub, for a repo whose origin is there. Nothing
    /// for the others; where GitHub isn't enabled, a pointer to enabling it.
    fn github_row(&self, cx: &App) -> Option<AnyElement> {
        const LABEL: &str = "Sync pull requests from GitHub";
        let (connection, off) = self.pulls.read(cx).get().clone();
        let connection = connection.filter(|connection| connection.on);
        let listed = connection.as_ref().and_then(|connection| connection.repos.iter().find(|r| r.path == self.repo));
        let row = SettingRow::new("github", LABEL);
        let row = match listed {
            Some(listed) => {
                let (repo, reachable) = (self.repo.clone(), listed.reachable);
                row.control(
                    Switch::new("repo-github-pulls")
                        .checked(reachable && !off.contains(&self.repo))
                        .disabled(!reachable)
                        .accessibility_label(LABEL)
                        .when(!reachable, |this| this.tooltip("This token can't see the repo on GitHub"))
                        .on_click(move |on: &bool, _, cx| {
                            data::apply(Actor::Operator, ConnectionAction::SetRepo { repo: repo.clone(), on: *on }, cx);
                        }),
                )
            }
            None if connection.is_none() && self.on_github == Some(true) => {
                row.hint("Enable GitHub in Settings › Integrations")
            }
            None => return None,
        };
        Some(row.build(cx).into_any_element())
    }

    /// The agent's setup: what its files declare for the repo.
    fn setup_sections(config: &RepoConfig, cx: &App) -> Vec<AnyElement> {
        let row = |id: String, name: &str, scope: &'static str| {
            SettingRow::new(id, name.to_owned()).control(badge(scope, cx))
        };
        let shown = |row: SettingRow| row.build(cx).into_any_element();
        let commands = config.commands.iter().enumerate().map(|(n, command)| {
            let mark = icon(if command.skill { IconName::Sparkles } else { IconName::Command }, IconSize::Md);
            let row =
                row(format!("command-{n}"), &format!("/{}", command.name), source_label(command.source)).mark(mark);
            let row = match command.argument_hint.clone() {
                Some(hint) => row.detail(mono(hint, cx)),
                None => row,
            };
            shown(row.detail(muted(command.description.clone(), cx)))
        });
        let subagents = config.subagents.iter().enumerate().map(|(n, subagent)| {
            let row = row(format!("subagent-{n}"), &subagent.name, source_label(subagent.source));
            shown(row.mark(icon(IconName::Bot, IconSize::Md)).detail(muted(subagent.description.clone(), cx)))
        });
        let hooks = config.hooks.iter().enumerate().map(|(n, hook)| {
            let row = row(format!("hook-{n}"), &hook.event, scope_label(hook.scope));
            let row = match hook.matcher.clone() {
                Some(matcher) => row.detail(muted(matcher, cx)),
                None => row,
            };
            shown(row.detail(mono(hook.command.clone(), cx)))
        });
        let rules = config.permissions.iter().enumerate().map(|(n, rule)| {
            let word = match rule.decision {
                Decision::Allow => "Allow",
                Decision::Ask => "Ask",
                Decision::Deny => "Deny",
            };
            shown(row(format!("rule-{n}"), word, scope_label(rule.scope)).detail(mono(rule.rule.clone(), cx)))
        });
        let general = [
            config.model.as_ref().map(|(model, scope)| ("Model", model.clone(), *scope)),
            config.default_mode.as_ref().map(|(mode, scope)| ("Permission mode", mode.clone(), *scope)),
        ]
        .into_iter()
        .flatten()
        .chain(config.env.iter().map(|(variable, scope)| ("Environment", variable.clone(), *scope)))
        .enumerate()
        .map(|(n, (label, value, scope))| {
            shown(row(format!("general-{n}"), label, scope_label(scope)).detail(mono(value, cx)))
        });
        [
            settings_group("Commands and skills", None, commands.collect(), cx),
            settings_group("Subagents", None, subagents.collect(), cx),
            settings_group("Hooks", None, hooks.collect(), cx),
            settings_group("Permissions", None, rules.collect(), cx),
            settings_group("General", None, general.collect(), cx),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Whether the agent's setup is in, so that nothing more comes in over what follows.
    pub fn is_read(&self) -> bool {
        self.agent.is_none() || self.config.is_some()
    }
}

impl Render for RepoSettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The setup shows once read; a repo with no agent has none.
        if !self.is_read() {
            return div().into_any_element();
        }
        let setup = self.config.as_ref().map(|config| Self::setup_sections(config, cx));
        let sections = v_flex()
            .children(self.fetch_row(cx))
            .children(self.github_row(cx))
            .children(self.worktrees_row(cx))
            .child(self.app.clone())
            .children(self.checks_section(cx))
            .children(setup.unwrap_or_default());
        if self.embedded {
            return sections.into_any_element();
        }
        div()
            .id("repo-settings")
            .size_full()
            .bg(cx.theme().background)
            .overflow_y_scrollbar()
            .child(settings_page(cx).child(sections))
            .into_any_element()
    }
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
