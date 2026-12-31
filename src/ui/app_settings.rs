//! How a repo's app is run, among the repo's settings: the user's own commands beside those found in
//! its files, what runs first in a new folder, and whether one app runs at a time. All of it is kept
//! on this computer ([`ar_store::apps`]), never in the repo.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use ar_data::{Actor, Entity as _};
use ar_store::apps::{self, AppAction, AppCommand, RepoApp};

use super::repo_settings::mono;
use crate::data::{self, Live};
use crate::ui::icons::{IconName, icon};
use crate::ui::outcomes::{Outcome, say};
use crate::ui::parts::{SettingRow, heading_button, settings_group};
use crate::ui::sizes::{IconSize, space};

pub struct AppSettings {
    repo: PathBuf,
    live: Entity<Live<RepoApp>>,
    /// What runs first in a new folder, once drawn.
    first: Option<(Entity<InputState>, Subscription)>,
    /// The command being added.
    add: Option<AddCommand>,
}

/// The fields of a new command.
struct AddCommand {
    name: Entity<InputState>,
    command: Entity<InputState>,
    folder: Entity<InputState>,
    _events: [Subscription; 3],
}

impl AppSettings {
    pub fn new(repo: &Path, cx: &mut Context<Self>) -> Self {
        let path = repo.to_path_buf();
        let live = Live::new(&[RepoApp::KIND], move |read| apps::of_repo(read, &path), cx);
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        Self { repo: repo.to_path_buf(), live, first: None, add: None }
    }

    /// The field of what runs first, which is saved as it's left.
    fn first_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((field, _)) = &self.first {
            return field.clone();
        }
        let now = self.live.read(cx).get().first.clone().unwrap_or_default();
        let field = cx.new(|cx| InputState::new(window, cx).placeholder("npm install").default_value(now));
        let saves = cx.subscribe(&field, |this: &mut Self, field, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                let first = field.read(cx).value().to_string();
                data::apply(Actor::Operator, AppAction::SetFirst { repo: this.repo.clone(), first }, cx);
            }
        });
        self.first = Some((field.clone(), saves));
        field
    }

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let (name, command, folder) =
            (field("Web", window, cx), field("npm run dev", window, cx), field("apps/web", window, cx));
        let events = [&name, &command, &folder].map(|input| {
            cx.subscribe(input, |this: &mut Self, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.add_command(cx),
                // Add is there once there's something to add.
                InputEvent::Change => cx.notify(),
                _ => {}
            })
        });
        name.update(cx, |name, cx| name.focus(window, cx));
        self.add = Some(AddCommand { name, command, folder, _events: events });
        cx.notify();
    }

    fn add_command(&mut self, cx: &mut Context<Self>) {
        let Some(add) = &self.add else { return };
        let [name, command, folder] = [&add.name, &add.command, &add.folder].map(|field| field.read(cx).value());
        if command.trim().is_empty() {
            return;
        }
        match AppCommand::new(&name, &command, &folder) {
            Ok(command) => {
                self.add = None;
                data::apply(Actor::Operator, AppAction::Add { repo: self.repo.clone(), command }, cx);
                cx.notify();
            }
            Err(why) => say(Outcome::warning(why).about("repo-app"), cx),
        }
    }

    fn render_form(add: &AddCommand, cx: &Context<Self>) -> AnyElement {
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(space::XS)
                .child(div().text_color(cx.theme().muted_foreground).child(label))
                .child(Input::new(input).aria_label(label))
        };
        let ready = !add.command.read(cx).value().trim().is_empty();
        v_flex()
            .py(space::S)
            .gap(space::S)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(space::S)
                    // One under the other once the page is narrower than 560.
                    .child(field("Name (optional)", &add.name).flex_basis(px(180.)))
                    .child(field("Command", &add.command).flex_basis(px(372.))),
            )
            .child(field("Folder (optional)", &add.folder))
            .child(
                h_flex()
                    .gap(space::S)
                    .child(
                        Button::new("app-command-add")
                            .label("Add")
                            .small()
                            .primary()
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.add_command(cx))),
                    )
                    .child(Button::new("app-command-cancel").label("Cancel").small().ghost().on_click(cx.listener(
                        |this, _, _, cx| {
                            this.add = None;
                            cx.notify();
                        },
                    ))),
            )
            .into_any_element()
    }

    /// One of the user's own commands.
    fn command_row(&self, index: usize, command: &AppCommand, cx: &App) -> AnyElement {
        let (label, repo, removed) = (command.label().to_owned(), self.repo.clone(), command.clone());
        let what = command.name.is_some().then(|| command.command.clone());
        let folder = command.folder.as_ref().map(|folder| folder.display().to_string());
        let what: Vec<String> = what.into_iter().chain(folder).collect();
        let remove = Button::new(SharedString::from(format!("app-command-remove-{index}")))
            .icon(icon(IconName::Trash, IconSize::Sm))
            .ghost()
            .small()
            .tooltip("Remove the command")
            .accessibility_label(format!("Remove {label}"))
            .on_click(move |_, _, cx| {
                let action = AppAction::Remove { repo: repo.clone(), command: removed.clone() };
                data::apply(Actor::Operator, action, cx);
            });
        let row = SettingRow::new(format!("app-command-{index}"), label).control(remove);
        let row = if what.is_empty() { row } else { row.detail(mono(what.join(" · "), cx)) };
        row.build(cx).into_any_element()
    }
}

impl Render for AppSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        const FIRST: &str = "Run first in a new folder";
        const ALONE: &str = "Run one app at a time";
        let first = self.first_field(window, cx);
        let app = self.live.read(cx).get().clone();
        let mut rows: Vec<AnyElement> =
            app.commands.iter().enumerate().map(|(index, command)| self.command_row(index, command, cx)).collect();
        rows.extend(self.add.as_ref().map(|add| Self::render_form(add, cx)));
        let mono_font = cx.theme().mono_font_family.clone();
        let field = Input::new(&first).aria_label(FIRST).font_family(mono_font).w(px(280.));
        rows.push(SettingRow::new("app-first", FIRST).control(field).build(cx).into_any_element());
        let repo = self.repo.clone();
        let alone = Switch::new("app-one-at-a-time").checked(app.one_at_a_time).accessibility_label(ALONE).on_click(
            move |on: &bool, _, cx| {
                data::apply(Actor::Operator, AppAction::SetOneAtATime { repo: repo.clone(), on: *on }, cx);
            },
        );
        rows.push(
            SettingRow::new("app-alone", ALONE)
                .hint("Starting it in one folder stops it in the others")
                .control(alone)
                .build(cx)
                .into_any_element(),
        );
        let add = heading_button("app-command-form", IconName::Plus, "Add command")
            .disabled(self.add.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.open_form(window, cx)));
        div().children(settings_group("App", Some(add.into_any_element()), rows, cx))
    }
}
