//! A bot's settings, in the main area: its name, its automations, its
//! memory, and deleting it. Its workers are its threads in the
//! sidebar.

use std::path::{Path, PathBuf};

use super::outcomes::{Outcome, say};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, ExternalPaths, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use jiff::tz::TimeZone;
use serde_json::Value;

use super::board::Rail;
use super::models;
use super::workspace::WorkspaceView;
use crate::clock::now;
use crate::runner::ContinueWith;
use crate::ui::avatar::BotAvatar;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::Selectable as _;
use crate::ui::sizes::{BOT_AVATAR_LARGE, IconSize, SizeExt as _, Text};
use ar_agents::AgentKind;
use ar_profiles::picture::read_square_png;
use ar_store::automation_events::event_words;
use ar_store::automations::{Action, Automation, Trigger, at_words, describe_trigger, schedule_words};
use ar_store::bots::{Bot, MEMORY_CAP};
use ar_store::threads::relative_time;
use ar_tools::bot_settings::{self, Call};
use ar_tools::ipc::Response;

/// The picture at `path` in the bot's home `home`, as an avatar; refused when it leads outside.
fn read_in_home(home: &Path, path: &str) -> Result<Vec<u8>, String> {
    let found = |err: std::io::Error| format!("There's no file {path} in your home: {err}");
    let file = home.join(path).canonicalize().map_err(found)?;
    if !file.starts_with(home.canonicalize().map_err(found)?) {
        return Err(format!("{path} leads outside your home"));
    }
    read_square_png(&file).map_err(|err| err.to_string())
}

/// The memory file that sessions read first.
const MEMORY_INDEX: &str = "MEMORY.md";

/// An automation being added, or changed (`editing`), in the bot's settings.
pub struct AutomationForm {
    editing: Option<String>,
    name: Entity<InputState>,
    trigger: Entity<InputState>,
    message: Entity<InputState>,
    error: Option<String>,
}

/// The bot settings open in the main area.
pub struct BotSettings {
    bot: String,
    name: Entity<InputState>,
    memory: Option<MemoryEditor>,
    _name_events: Subscription,
}

/// A memory file open in the editor, with the text it had when opened.
struct MemoryEditor {
    file: String,
    original: String,
    text: Entity<TextareaState>,
}

impl WorkspaceView {
    /// Opens the settings of the bot `id` in the main area.
    pub(super) fn open_bot_settings(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bot) = self.bots.iter().find(|bot| bot.id == id).cloned() else { return };
        self.leave_pages(Rail::Conversations, cx);
        self.bot_form = None;
        self.open_bot_id = Some(bot.id.clone());
        self.automation_form = None;
        let name = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Name");
            input.set_value(bot.name.clone(), window, cx);
            input
        });
        let events = cx.subscribe_in(&name, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.rename_bot(cx);
            }
        });
        self.bot_settings = Some(BotSettings { bot: bot.id.clone(), name, memory: None, _name_events: events });
        self.open_memory_file(MEMORY_INDEX, window, cx);
        self.repo_settings = None;
        self.show_rail(Rail::Conversations, cx);
    }

    pub(super) fn close_bot_settings(&mut self, cx: &mut Context<Self>) {
        if self.bot_settings.take().is_some() {
            self.automation_form = None;
            cx.notify();
        }
    }

    fn rename_bot(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = &self.bot_settings else { return };
        let name = settings.name.read(cx).value().trim().to_owned();
        let Some(mut bot) = self.bots.iter().find(|bot| bot.id == settings.bot).cloned() else { return };
        if name.is_empty() || name == bot.name {
            return;
        }
        bot.name = name;
        if let Err(err) = self.bot_store.save(&bot) {
            tracing::error!("Could not rename {}: {err}", bot.id);
        }
        self.bots = self.bot_store.list();
        cx.notify();
    }

    /// Opens the memory file `file` of the open bot in the editor.
    fn open_memory_file(&mut self, file: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = &self.bot_settings else { return };
        let original = match self.bot_store.memory_document(&settings.bot, file) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                say(Outcome::error(format!("Couldn't read {file}: {err}")), cx);
                String::new()
            }
        };
        let text = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(8, 32);
            input.set_value(original.clone(), window, cx);
            input
        });
        if let Some(settings) = &mut self.bot_settings {
            settings.memory = Some(MemoryEditor { file: file.to_owned(), original, text });
        }
        cx.notify();
    }

    fn save_memory_file(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = &mut self.bot_settings else { return };
        let Some(memory) = &mut settings.memory else { return };
        let text = memory.text.read(cx).value().to_string();
        match self.bot_store.save_memory_document(&settings.bot, &memory.file, &memory.original, &text) {
            Ok(()) => {
                memory.original = text;
            }
            Err(err) => say(Outcome::error(format!("Couldn't save it: {err}")), cx),
        }
        cx.notify();
    }

    fn open_automation_form(&mut self, editing: Option<&Automation>, window: &mut Window, cx: &mut Context<Self>) {
        let zone = TimeZone::system();
        let field = |placeholder: &'static str, value: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(placeholder);
                input.set_value(value, window, cx);
                input
            })
        };
        let message = editing.map_or_else(String::new, |automation| match &automation.action {
            Action::Message { text } => text.clone(),
            Action::CreateTask { title, .. } => title.clone(),
            // A script is edited by its path, as the message is.
            Action::RunScript { script, .. } => script.clone(),
        });
        let name = field("Name", editing.map_or_else(String::new, |automation| automation.name.clone()), window, cx);
        let trigger = field(
            "every 30m · cron 0 9 * * 1-5 · at 2026-12-02 09:00 · on pull request waiting",
            editing.map_or_else(String::new, |automation| describe_trigger(&automation.trigger, &zone)),
            window,
            cx,
        );
        let message = field("What the bot is told then", message, window, cx);
        name.update(cx, |name, cx| name.focus(window, cx));
        self.automation_form = Some(AutomationForm {
            editing: editing.map(|automation| automation.id.clone()),
            name,
            trigger,
            message,
            error: None,
        });
        cx.notify();
    }

    fn save_automation(&mut self, bot: &Bot, cx: &mut Context<Self>) {
        let Some(trigger) = self.automation_form.as_ref().map(|form| form.trigger.read(cx).value()) else { return };
        let trigger = self.read_trigger(&trigger);
        let Some(form) = &mut self.automation_form else { return };
        let name = form.name.read(cx).value().trim().to_owned();
        let message = form.message.read(cx).value().trim().to_owned();
        let trigger = match trigger {
            Ok(trigger) => trigger,
            Err(err) => {
                form.error = Some(err);
                cx.notify();
                return;
            }
        };
        if name.is_empty() || message.is_empty() {
            form.error = Some("An automation needs a name and a message".into());
            cx.notify();
            return;
        }
        let store = self.bot_store.automations(&bot.id);
        let saved = match form.editing.clone() {
            Some(id) => store
                .update(&id, |automation| {
                    automation.name = name;
                    automation.trigger = trigger;
                    if let Action::Message { text } = &mut automation.action {
                        *text = message;
                    } else if let Action::CreateTask { title, .. } = &mut automation.action {
                        *title = message;
                    } else if let Action::RunScript { script, .. } = &mut automation.action {
                        *script = message;
                    }
                })
                .map(|_| ()),
            None => store.add(&name, trigger, Action::Message { text: message }, None, now()).map(|_| ()),
        };
        match saved {
            Ok(()) => self.automation_form = None,
            Err(err) => say(Outcome::error(format!("Couldn't save it: {err}")), cx),
        }
        cx.notify();
    }

    fn render_bot_automations(&self, bot: &Bot, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let zone = TimeZone::system();
        let store = self.bot_store.automations(&bot.id);
        let automations = store.list();
        let names: std::collections::HashMap<String, String> =
            automations.iter().map(|automation| (automation.id.clone(), automation.name.clone())).collect();
        let runs = store.runs(8);
        let form = self.automation_form.as_ref().map(|form| {
            let saved = bot.clone();
            v_flex()
                .px_3()
                .py_2()
                .gap_2()
                .child(Input::new(&form.name))
                .child(Input::new(&form.trigger))
                .child(Input::new(&form.message))
                .when_some(form.error.clone(), |this, error| {
                    this.child(div().text_color(theme.danger).child(SharedString::from(error)))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("save-automation")
                                .label("Save")
                                .primary()
                                .small()
                                .on_click(cx.listener(move |this, _, _, cx| this.save_automation(&saved, cx))),
                        )
                        .child(Button::new("cancel-automation").label("Cancel").ghost().small().on_click(cx.listener(
                            |this, _, _, cx| {
                                this.automation_form = None;
                                cx.notify();
                            },
                        ))),
                )
        });
        let rows: Vec<AnyElement> = automations
            .iter()
            .enumerate()
            .map(|(index, automation)| {
                // As Upcoming says them, beside the bot's chat.
                let schedule = match &automation.trigger {
                    Trigger::On { event, filters } => event_words(event, filters, &|id| self.event_name(id)),
                    Trigger::Once { at } => at_words(*at, now(), &zone),
                    trigger => schedule_words(trigger, &zone),
                };
                let next = automation.next_run(now(), &zone);
                let next = match &automation.trigger {
                    _ if !automation.enabled => Some("Paused".to_owned()),
                    // Its words say when, or what it waits for.
                    Trigger::On { .. } | Trigger::Once { .. } if !automation.finished() => None,
                    _ => Some(next.map_or_else(
                        || "Doesn't run again".to_owned(),
                        |at| {
                            let at =
                                at_words(at, now(), &zone).replace("Today", "today").replace("Tomorrow", "tomorrow");
                            format!("Next {at}")
                        },
                    )),
                };
                let ran = match automation.max_runs {
                    Some(max) => format!("Ran {} of {max}", automation.runs),
                    None => format!("Ran {}", automation.runs),
                };
                let facts = next.into_iter().chain([ran]).collect::<Vec<_>>().join(" · ");
                let (toggled, run, edited, deleted) =
                    (automation.clone(), automation.clone(), automation.clone(), automation.id.clone());
                let (bot_run, bot_toggle, bot_delete) = (bot.clone(), bot.clone(), bot.clone());
                v_flex()
                    .px_3()
                    .py_2()
                    .gap_1()
                    .rounded_md()
                    .hover(|style| style.bg(theme.sidebar_accent))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(SharedString::from(automation.name.clone())),
                            )
                            .child(
                                Button::new(("run-automation", index))
                                    .icon(icon(IconName::Play, IconSize::Sm))
                                    .ghost()
                                    .small()
                                    .tooltip("Run now")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.run_automation(&bot_run, &run, None, cx);
                                    })),
                            )
                            .child(
                                Button::new(("edit-automation", index))
                                    .icon(icon(IconName::SquarePen, IconSize::Sm))
                                    .ghost()
                                    .small()
                                    .tooltip("Edit")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_automation_form(Some(&edited), window, cx);
                                    })),
                            )
                            .child(
                                Button::new(("delete-automation", index))
                                    .icon(icon(IconName::Trash, IconSize::Sm))
                                    .ghost()
                                    .small()
                                    .tooltip("Delete")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = this.bot_store.automations(&bot_delete.id).remove(&deleted) {
                                            tracing::error!("Could not delete the automation: {err}");
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Switch::new(("automation-on", index))
                                    .checked(automation.enabled)
                                    .accessibility_label(format!("Enable {}", automation.name))
                                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                        let on = *on;
                                        if let Err(err) = this
                                            .bot_store
                                            .automations(&bot_toggle.id)
                                            .update(&toggled.id, |automation| automation.enabled = on)
                                        {
                                            tracing::error!("Could not change the automation: {err}");
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id(("automation-schedule", index))
                            .role(gpui::Role::Label)
                            .aria_value(schedule.clone())
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(schedule)),
                    )
                    .child(
                        div()
                            .id(("automation-facts", index))
                            .role(gpui::Role::Label)
                            .aria_value(facts.clone())
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(facts)),
                    )
                    .into_any_element()
            })
            .collect();
        let history: Vec<AnyElement> = runs
            .iter()
            .map(|run| {
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(div().w(px(36.)).flex_none().child(SharedString::from(relative_time(now(), run.at))))
                    .child(div().flex_1().min_w_0().truncate().text_color(theme.foreground).child(SharedString::from(
                        names.get(&run.automation).cloned().unwrap_or_else(|| run.automation.clone()),
                    )))
                    .child(SharedString::from(run.outcome.clone()))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .gap_1()
            .text(Text::Sm, cx)
            .child(
                h_flex()
                    .px_3()
                    .justify_between()
                    .child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).child("While Agent Hub is open"))
                    .when(self.automation_form.is_none(), |this| {
                        this.child(
                            Button::new("add-automation")
                                .icon(icon(IconName::Plus, IconSize::Sm))
                                .label("Add")
                                .ghost()
                                .small()
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.open_automation_form(None, window, cx)),
                                ),
                        )
                    }),
            )
            .children(form)
            .when(rows.is_empty() && self.automation_form.is_none(), |this| {
                this.child(div().px_3().py_2().text_color(theme.muted_foreground).child("No automations"))
            })
            .children(rows)
            .when(!history.is_empty(), |this| {
                this.child(div().px_3().pt_3().pb_1().font_weight(FontWeight::SEMIBOLD).child("Recent runs"))
                    .children(history)
            })
            .into_any_element()
    }

    /// The open bot's settings, in the main area.
    pub(super) fn render_bot_settings(&self, settings: &BotSettings, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(bot) = self.bots.iter().find(|bot| bot.id == settings.bot).cloned() else {
            return div().into_any_element();
        };
        let delete_id = bot.id.clone();
        let section = |title: &'static str| {
            div().pt_4().font_weight(FontWeight::SEMIBOLD).text_color(theme.foreground).child(title)
        };
        let avatar = self.render_bot_avatar_button(&bot, cx);
        div()
            .id("bot-settings")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme.background)
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(720.))
                    .mx_auto()
                    .px_4()
                    .py_8()
                    .gap_2()
                    .text(Text::Sm, cx)
                    .child(
                        h_flex()
                            .gap_3()
                            .child(avatar)
                            .child(div().flex_1().min_w_0().child(Input::new(&settings.name)))
                            .child(div().flex_none().child(self.render_bot_model(&bot, cx))),
                    )
                    .child(section("Automations"))
                    .child(self.render_bot_automations(&bot, cx))
                    .child(section("Memory"))
                    .child(self.render_bot_memory(&bot, settings, cx))
                    .child(
                        h_flex().pt_8().child(
                            Button::new("delete-bot")
                                .icon(icon(IconName::Trash, IconSize::Sm))
                                .label("Delete bot")
                                .danger()
                                .outline()
                                .small()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_bot_delete(&delete_id, window, cx);
                                })),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// The model the bot runs on, which opens the models to pick another.
    fn render_bot_model(&self, bot: &Bot, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let catalog = self.catalog.read(cx);
        let face = self.thread_face(&bot.thread, bot.agent, bot.model.as_deref(), cx);
        let own = bot.agent == AgentKind::Hub;
        let current = catalog.or_default(bot.agent, bot.model.as_deref()).filter(|_| own).map(str::to_owned);
        let (view, id) = (cx.entity(), bot.id.clone());
        let on_pick: models::OnPick = std::rc::Rc::new(move |model, _, cx| {
            view.update(cx, |this, cx| this.set_bot_model(&id, model, cx));
        });
        models::ModelPicker {
            id: "bot-settings-model",
            name: "Choose model",
            face,
            catalog: self.catalog.clone(),
            current,
            on_pick,
            automatic: None,
        }
        .popover(cx)
        .anchor(gpui::Anchor::TopRight)
    }

    /// Has bot `id` go on with `model`, in the thread it has: with its
    /// conversation as it is on Hub, handed over from an agent from before.
    fn set_bot_model(&mut self, id: &str, model: &str, cx: &mut Context<Self>) {
        let Some(bot) = self.bots.iter().find(|bot| bot.id == id).cloned() else { return };
        let runner = self.bot_runner(&bot, cx);
        let (agent, started, repo) = {
            let runner = runner.read(cx);
            (runner.agent_kind(), !runner.transcript.is_empty(), runner.cwd().to_path_buf())
        };
        if agent == Some(AgentKind::Hub) {
            runner.update(cx, |runner, cx| runner.set_model(model, cx));
            self.save_thread(&runner, cx);
        } else if started {
            let to = ContinueWith { agent: AgentKind::Hub, model: Some(model.to_owned()), effort: None, reason: None };
            let thread = ar_tasks::ThreadRef { repo, id: bot.thread.clone() };
            if let Err(err) = self.continue_thread(&thread, &to, &ar_tasks::Role::Operator, cx) {
                say(Outcome::error(err), cx);
            }
        } else {
            runner.update(cx, |runner, cx| runner.start_on(model, cx));
        }
        self.bots = self.bot_store.list();
        cx.notify();
    }

    /// The settings page's avatar: a button to change it, which also takes a dropped image.
    fn render_bot_avatar_button(&self, bot: &Bot, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let id = bot.id.clone();
        let default = self.bot_store.has_default_avatar(bot);
        let dropped = id.clone();
        let button = Button::new("bot-avatar")
            .ghost()
            .p_0()
            .size(BOT_AVATAR_LARGE)
            .accessibility_label("Change avatar")
            .tooltip("Change avatar")
            .child(BotAvatar::new(id.clone(), BOT_AVATAR_LARGE))
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |menu, _, _| {
                let (shuffle, choose, reset) = (view.clone(), view.clone(), view.clone());
                let (shuffled, chosen, defaulted) = (id.clone(), id.clone(), id.clone());
                menu.item(PopupMenuItem::new("Shuffle").icon(icon(IconName::Shuffle, IconSize::Sm)).on_click(
                    move |_, _, cx| {
                        let _ = shuffle.update(cx, |this, cx| this.shuffle_bot_avatar(&shuffled, cx));
                    },
                ))
                .item(PopupMenuItem::new("Choose image…").icon(icon(IconName::Image, IconSize::Sm)).on_click(
                    move |_, _, cx| {
                        let _ = choose.update(cx, |_, cx| Self::choose_bot_picture(chosen.clone(), cx));
                    },
                ))
                .item(
                    PopupMenuItem::new("Use default")
                        .icon(icon(IconName::RotateCcw, IconSize::Sm))
                        .disabled(default)
                        .on_click(move |_, _, cx| {
                            let _ = reset.update(cx, |this, cx| this.reset_bot_avatar(&defaulted, cx));
                        }),
                )
            });
        div()
            .id("bot-avatar-drop")
            .flex_none()
            .drag_over::<ExternalPaths>(|style, _, _, _| style.opacity(0.5))
            .on_drop(cx.listener(move |_, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    Self::set_bot_picture(dropped.clone(), path.clone(), cx);
                }
            }))
            .child(button)
            .into_any_element()
    }

    /// The bots changed here: their rows and faces follow at once.
    fn avatar_changed(&mut self, result: std::io::Result<()>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                let all = crate::data::hub(cx).read(ar_store::bots::all).unwrap_or_default();
                crate::ui::avatar::follow_bots(&all, &self.bot_store, cx);
                self.bots = ar_store::bots::in_use(&all);
                cx.notify();
            }
            Err(err) => say(Outcome::error(format!("Couldn't change the avatar: {err}")), cx),
        }
    }

    fn shuffle_bot_avatar(&mut self, id: &str, cx: &mut Context<Self>) {
        let result = self.bot_store.shuffle_avatar(&ar_data::Actor::Operator, id);
        self.avatar_changed(result, cx);
    }

    fn reset_bot_avatar(&mut self, id: &str, cx: &mut Context<Self>) {
        let avatar = self.bot_store.default_avatar(id);
        let result = self.bot_store.set_avatar(&ar_data::Actor::Operator, id, avatar);
        self.avatar_changed(result, cx);
    }

    fn choose_bot_picture(id: String, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |_, cx| Self::set_bot_picture(id, path, cx));
        })
        .detach();
    }

    /// Makes the image at `path` the avatar of the bot `id`.
    fn set_bot_picture(id: String, path: PathBuf, cx: &mut Context<Self>) {
        let read = cx.background_spawn(async move { read_square_png(&path) });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| match read {
                Ok(png) => {
                    let result = this.bot_store.set_picture(&ar_data::Actor::Operator, &id, &png);
                    this.avatar_changed(result, cx);
                }
                Err(err) => say(Outcome::error(err.to_string()), cx),
            });
        })
        .detach();
    }

    /// A bot's call of one of its settings tools: `bot_settings_get`, or `bot_settings_set`, which
    /// tells the user what the bot changed. Answered now, or through `answer` once a picture is read.
    pub(super) fn bot_settings_tool(
        &mut self,
        thread: &str,
        tool: &str,
        arguments: &Value,
        answer: &async_channel::Sender<Response>,
        cx: &mut Context<Self>,
    ) -> Option<Response> {
        let error = |message: String| Some(Response::Error { message });
        let Some(bot) = self.bot_of_thread(thread).cloned() else {
            return error("Only a bot has settings of its own".into());
        };
        let actor = ar_data::Actor::Bot { id: bot.id.clone() };
        let call = match bot_settings::parse(tool, arguments) {
            Ok(call) => call,
            Err(err) => return error(format!("{err:#}")),
        };
        let result = match call {
            Call::Get => {
                let avatar = if matches!(bot.avatar, Some(ar_store::bot_avatar::BotAvatar::Picture { .. })) {
                    "image"
                } else if self.bot_store.has_default_avatar(&bot) {
                    "default"
                } else {
                    "generated"
                };
                return Some(Response::Text { text: bot_settings::get(avatar) });
            }
            Call::DefaultAvatar if self.bot_store.has_default_avatar(&bot) => {
                return Some(Response::Text { text: "Your avatar is already the default: nothing changed".into() });
            }
            Call::DefaultAvatar => self.bot_store.set_avatar(&actor, &bot.id, self.bot_store.default_avatar(&bot.id)),
            Call::Shuffle => self.bot_store.shuffle_avatar(&actor, &bot.id),
            Call::Image(path) => {
                let (home, answer) = (self.bot_store.home(&bot.id), answer.clone());
                let read = cx.background_spawn(async move { read_in_home(&home, &path) });
                cx.spawn(async move |this, cx| {
                    let read = read.await;
                    let _ = this.update(cx, |this, cx| {
                        let done = read.and_then(|png| {
                            this.bot_store.set_picture(&actor, &bot.id, &png).map_err(|err| err.to_string())
                        });
                        let response = match done {
                            Ok(()) => this.bot_changed_avatar(&bot, cx),
                            Err(message) => Response::Error { message },
                        };
                        let _ = answer.try_send(response);
                    });
                })
                .detach();
                return None;
            }
        };
        match result {
            Ok(()) => Some(self.bot_changed_avatar(&bot, cx)),
            Err(err) => error(format!("Couldn't change the avatar: {err}")),
        }
    }

    /// Tells the user that `bot` changed its avatar, and the bot that it did.
    fn bot_changed_avatar(&mut self, bot: &Bot, cx: &mut Context<Self>) -> Response {
        self.avatar_changed(Ok(()), cx);
        tracing::info!(bot = %bot.id, "A bot changed its avatar");
        say(Outcome::info(format!("{} changed its avatar", bot.name)), cx);
        Response::Text { text: "Changed your avatar".into() }
    }

    /// The memory folder's files, and the open one in an editor.
    fn render_bot_memory(&self, bot: &Bot, settings: &BotSettings, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let files = self.bot_store.memory_files(&bot.id);
        let (_, cut) = self.bot_store.memory_index(&bot.id);
        let folder = self.bot_store.memory_dir(&bot.id);
        let open = settings.memory.as_ref().map(|memory| memory.file.clone());
        let rows = files.into_iter().enumerate().map(|(index, (name, size))| {
            let selected = open.as_deref() == Some(name.as_str());
            let file = name.clone();
            h_flex()
                .id(("memory-file", index))
                .px_3()
                .h_8()
                .gap_2()
                .rounded_md()
                .tab_index(0)
                .cursor_pointer()
                .selectable(selected, cx)
                .on_click(cx.listener(move |this, _, window, cx| this.open_memory_file(&file, window, cx)))
                .child(icon(IconName::File, IconSize::Sm).text_color(theme.muted_foreground))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(name == MEMORY_INDEX, |this| this.font_weight(FontWeight::SEMIBOLD))
                        .child(SharedString::from(name)),
                )
                .child(
                    div()
                        .text(Text::Xs, cx)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(size_label(size))),
                )
        });
        let editor =
            settings.memory.as_ref().map(|memory| {
                let changed = memory.text.read(cx).value().as_ref() != memory.original;
                let file = memory.file.clone();
                v_flex().gap_2().pt_2().child(Textarea::new(&memory.text)).child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("save-memory")
                                .label("Save")
                                .primary()
                                .small()
                                .disabled(!changed)
                                .on_click(cx.listener(|this, _, _, cx| this.save_memory_file(cx))),
                        )
                        .child(Button::new("reload-memory").label("Reload").ghost().small().on_click(
                            cx.listener(move |this, _, window, cx| this.open_memory_file(&file, window, cx)),
                        )),
                )
            });
        v_flex()
            .gap_0p5()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(folder.display().to_string())),
                    )
                    .child(
                        Button::new("open-memory-folder")
                            .icon(icon(IconName::FolderOpen, IconSize::Sm))
                            .label("Open folder")
                            .ghost()
                            .small()
                            .on_click(move |_, _, cx| cx.open_with_system(&folder)),
                    ),
            )
            .when(cut, |this| {
                this.child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .text_color(theme.warning)
                        .child(icon(IconName::TriangleAlert, IconSize::Sm))
                        .child(SharedString::from(format!(
                            "{MEMORY_INDEX} is over {} KB; sessions see its start",
                            MEMORY_CAP / 1024
                        ))),
                )
            })
            .children(rows)
            .children(editor)
            .into_any_element()
    }
}

/// A file size the short way: 812 B, 4.2 KB.
fn size_label(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        _ => format!("{:.1} KB", f64::from(u32::try_from(bytes).unwrap_or(u32::MAX)) / 1024.),
    }
}
