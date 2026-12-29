//! Each kind of setting's control, and its row: the label and description
//! on the left, the control and a reset button on the right.

use ar_agents::AgentKind;
use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, Keystroke, ParentElement as _,
    PathPromptOptions, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, Textarea};
use gpui_component::kbd::Kbd;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex};
use serde_json::Value;

use super::page::{Conflict, Field, SettingsPage, size_label};
use super::{integrations, sections, subscriptions};
use super::{prefs, store};
use crate::ui::icons::{IconName, icon};
use crate::ui::models;
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_store::settings::schema::{self, Choice, Def, Kind, Source};

/// The width of single-line fields.
const FIELD: f32 = 280.;
/// A choice with up to this many options shows them all; more go in a menu.
const SEGMENTS: usize = 3;

impl SettingsPage {
    /// The row of `def`: what it is, its control, and a way back to its default.
    pub(super) fn render_row(&self, def: &'static Def, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let compact = prefs(cx).compact();
        let highlighted = self.highlight == Some(def.id.as_str());
        let wide = matches!(def.kind, Kind::List);
        // An integration that's on says how it's doing where its description was.
        let host = integrations::host_of(&def.kind);
        let browser = def.kind == Kind::Browser;
        // A subscription's row says its state.
        let subscription = subscriptions::of(&def.kind).map(|which| self.subscription_line(which, cx));
        let description = subscription
            .as_ref()
            .map(|(line, _)| line.clone())
            .or_else(|| host.and_then(|host| self.integration_line(host, cx)))
            .or_else(|| browser.then(|| self.browser.read(cx).line(cx)).flatten())
            .unwrap_or_else(|| def.description.clone());
        let color = subscription.map_or(theme.muted_foreground, |(_, tone)| tone.color(&theme));
        // These stay one line, so the row doesn't change size.
        let one_line = host.is_some() || browser || subscriptions::of(&def.kind).is_some();
        let text = v_flex()
            .flex_1()
            .min_w_0()
            .gap_0p5()
            .child(div().font_weight(FontWeight::MEDIUM).child(SharedString::from(def.label.clone())))
            .when(!description.is_empty(), |this| {
                this.child(
                    div()
                        .id(SharedString::from(format!("about-{}", def.id)))
                        .text(Text::Xs, cx)
                        .text_color(color)
                        .when(one_line, gpui::Styled::truncate)
                        // How it stands, to find it by.
                        .when(browser, |this| {
                            this.role(Role::Status)
                                .aria_label(SharedString::from(format!("{} · {description}", def.label)))
                        })
                        .child(SharedString::from(description)),
                )
            });
        // Its logo leads the row; a subscription's is on its group.
        let logo = host
            .map(crate::ui::assets::host_icon)
            .or_else(|| browser.then(|| icon(IconName::Globe, IconSize::Lg)))
            .map(|logo| logo.text_color(theme.foreground));
        let text = match logo {
            Some(logo) => {
                h_flex().flex_1().min_w_0().gap_3().child(logo.size(IconSize::Lg.px())).child(text).into_any_element()
            }
            None => text.into_any_element(),
        };
        let control = self.render_control(def, window, cx);
        let reset = (def.stored() && !store().is_default(&def.id)).then(|| {
            Button::new(SharedString::from(format!("reset-{}", def.id)))
                .icon(icon(IconName::RotateCcw, IconSize::Sm))
                .ghost()
                .small()
                .tooltip("Back to the default")
                .on_click(cx.listener(move |this, _, window, cx| this.reset(def, window, cx)))
        });
        let note = self.render_note(def, cx);
        let row = if wide {
            v_flex().gap_2().child(h_flex().gap_3().child(text).children(reset)).child(control).into_any_element()
        } else {
            h_flex()
                .gap_4()
                .child(text)
                .child(h_flex().flex_none().gap_1().child(control).child(div().w(px(28.)).children(reset)))
                .into_any_element()
        };
        div()
            .w_full()
            .px_3()
            .map(|this| if compact { this.py_2() } else { this.py_3p5() })
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(if highlighted { theme.primary.opacity(0.6) } else { gpui::transparent_black() })
            .when(highlighted, |this| this.bg(theme.primary.opacity(0.12)))
            .child(row)
            .children(note)
            .into_any_element()
    }

    /// What a row says under its control, when there's something to say: a
    /// shortcut's keys that another has, or a plan's usage.
    fn render_note(&self, def: &'static Def, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        if let Some(conflict) = self.conflict.as_ref().filter(|conflict| conflict.def.id == def.id) {
            let keys = conflict.keys.clone();
            return Some(
                h_flex()
                    .pt_2()
                    .gap_2()
                    .text(Text::Sm, cx)
                    .child(keys_element(&keys, cx))
                    .child(
                        div()
                            .flex_1()
                            .text_color(theme.warning)
                            .child(SharedString::from(format!("is {}'s", conflict.with.label))),
                    )
                    .child(
                        Button::new(SharedString::from(format!("swap-{}", def.id)))
                            .label("Swap")
                            .small()
                            .outline()
                            .tooltip(SharedString::from(format!("{} gets these keys' old ones", conflict.with.label)))
                            .on_click(cx.listener(move |this, _, _, cx| this.swap(cx))),
                    )
                    .child(
                        Button::new(SharedString::from(format!("keep-{}", def.id)))
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.conflict = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        subscriptions::of(&def.kind).and_then(|provider| Self::render_usage(provider, cx))
    }

    /// Gives the conflicting keys to their new shortcut, and its old keys to the other.
    fn swap(&mut self, cx: &mut Context<Self>) {
        let Some(conflict) = self.conflict.take() else { return };
        super::page::report(
            store().swap_shortcut(&conflict.def.id, &conflict.keys).err().map(|err| err.to_string()),
            cx,
        );
        cx.notify();
    }

    fn render_control(&self, def: &'static Def, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let value = store().get(&def.id);
        let id = |part: &str| SharedString::from(format!("{part}-{}", def.id));
        match &def.kind {
            Kind::Toggle => Switch::new(id("toggle"))
                .checked(value.as_bool().unwrap_or_default())
                .accessibility_label(def.label.clone())
                .on_click(cx.listener(move |this, on: &bool, _, cx| this.set(def, Value::Bool(*on), cx)))
                .into_any_element(),
            Kind::Choice(options) if options.len() <= SEGMENTS => h_flex()
                .gap_1()
                .children(options.iter().enumerate().map(|(index, option)| {
                    let chosen = option.value.clone();
                    Button::new(SharedString::from(format!("choice-{}-{index}", def.id)))
                        .label(SharedString::from(option.label.clone()))
                        .small()
                        .outline()
                        .selected(option.value == value)
                        .on_click(cx.listener(move |this, _, _, cx| this.set(def, chosen.clone(), cx)))
                }))
                .into_any_element(),
            Kind::Choice(options) => Self::render_menu(def, options.clone(), &value, cx),
            Kind::Pick(Source::Models) => self.render_default_model(def, &value, cx),
            Kind::Pick(source) => {
                let options = self.options(*source, cx);
                Self::render_menu(def, options, &value, cx)
            }
            Kind::Number { min, max, step, unit } => {
                let number = value.as_f64().unwrap_or(*min);
                let (lower, higher) = ((number - step).max(*min), (number + step).min(*max));
                h_flex()
                    .gap_1()
                    .child(
                        Button::new(id("less"))
                            .icon(icon(IconName::Minus, IconSize::Sm))
                            .small()
                            .outline()
                            .disabled(number <= *min)
                            .on_click(cx.listener(move |this, _, _, cx| this.set(def, Value::from(lower), cx))),
                    )
                    .child(div().w(px(56.)).text_center().child(SharedString::from(format!("{number}{unit}"))))
                    .child(
                        Button::new(id("more"))
                            .icon(icon(IconName::Plus, IconSize::Sm))
                            .small()
                            .outline()
                            .disabled(number >= *max)
                            .on_click(cx.listener(move |this, _, _, cx| this.set(def, Value::from(higher), cx))),
                    )
                    .into_any_element()
            }
            Kind::List => match self.fields.get(def.id.as_str()) {
                Some(Field::Area(input)) => Textarea::new(input).w_full().into_any_element(),
                Some(Field::Line(input)) => div().w(px(FIELD)).child(Input::new(input)).into_any_element(),
                None => div().into_any_element(),
            },
            Kind::Path { .. } => {
                let field = match self.fields.get(def.id.as_str()) {
                    Some(Field::Line(input)) => Some(Input::new(input)),
                    _ => None,
                };
                h_flex()
                    .gap_1()
                    .child(div().w(px(FIELD)).children(field))
                    .child(
                        Button::new(id("choose"))
                            .icon(icon(IconName::FolderOpen, IconSize::Sm))
                            .small()
                            .outline()
                            .tooltip("Choose")
                            .on_click(cx.listener(move |_, _, window, cx| Self::choose_path(def, window, cx))),
                    )
                    .into_any_element()
            }
            Kind::Shortcut { rebindable } => self.render_shortcut(def, *rebindable, cx),
            Kind::Action { button } => {
                let scratch_pads = (def.id == "storage.scratch_pads").then(|| self.scratch_pads.read(cx).get().clone());
                // These ask to be sure first.
                let asks = def.id == "storage.caches" || scratch_pads.is_some();
                let confirming = asks && self.confirming == Some(def.id.as_str());
                let (status, ready) = scratch_pads.as_ref().map_or((None, true), |pads| {
                    let (text, ready) = sections::scratch_pads_text(pads, crate::clock::now());
                    (Some(text), ready)
                });
                let detail = Self::folder(&def.id).map(|folder| {
                    let size = self.sizes.get(def.id.as_str()).map(|bytes| size_label(*bytes));
                    let path = folder.display().to_string();
                    match size {
                        Some(size) => format!("{path} · {size}"),
                        None => path,
                    }
                });
                let question =
                    scratch_pads.as_ref().map_or_else(|| "Clear them?".to_owned(), sections::scratch_pads_question);
                h_flex()
                    .gap_3()
                    .when_some(detail, |this, detail| {
                        this.child(
                            div()
                                .max_w(px(320.))
                                .truncate()
                                .font_family(theme.mono_font_family.clone())
                                .text(Text::Xs, cx)
                                .text_color(theme.muted_foreground)
                                .child(SharedString::from(detail)),
                        )
                    })
                    // The question says it too.
                    .when_some(status.filter(|_| !confirming), |this, status| {
                        let status = SharedString::from(status);
                        this.child(
                            div()
                                .id(id("status"))
                                .role(Role::Status)
                                .aria_label(status.clone())
                                .text(Text::Xs, cx)
                                .text_color(theme.muted_foreground)
                                .child(status),
                        )
                    })
                    .when(confirming, |this| {
                        let question = SharedString::from(question);
                        this.child(
                            div()
                                .id(id("question"))
                                .role(Role::Status)
                                .aria_label(question.clone())
                                .text_color(theme.warning)
                                .child(question),
                        )
                        .child(
                            Button::new(id("cancel")).label("Cancel").small().ghost().on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.confirming = None;
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .child({
                        let button = Button::new(id("action")).label(*button).small().disabled(!ready);
                        let button = if confirming { button.danger() } else { button.outline() };
                        button.on_click(cx.listener(move |this, _, window, cx| {
                            if asks && !confirming {
                                this.confirming = Some(def.id.as_str());
                                cx.notify();
                                return;
                            }
                            this.confirming = None;
                            this.act(&def.id, window, cx);
                            cx.notify();
                        }))
                    })
                    .into_any_element()
            }
            Kind::Secret { .. } => self.render_secret(def, cx),
            Kind::Subscription(_) => match subscriptions::of(&def.kind) {
                Some(which) => self.render_subscription_control(def, which, cx),
                None => div().into_any_element(),
            },
            Kind::Integration(_) => match integrations::host_of(&def.kind) {
                Some(host) => self.render_integration_control(host, cx),
                None => div().into_any_element(),
            },
            Kind::Browser => self.browser.read(cx).control(cx),
            // The page draws the list in the row's place.
            Kind::McpServers => div().into_any_element(),
            // Wraps, so what it says is read whole.
            Kind::Info => div()
                .max_w(px(360.))
                .text_color(theme.muted_foreground)
                .child(SharedString::from(self.info(&def.id).unwrap_or_default()))
                .into_any_element(),
        }
    }

    /// A secret's control: a field and Save until it's kept, then Clear. Its
    /// value never shows again once saved.
    fn render_secret(&self, def: &'static Def, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = |part: &str| SharedString::from(format!("{part}-{}", def.id));
        let saved = match def.id.as_str() {
            "voice.openai_key" => {
                crate::voice::read_soon(cx);
                crate::voice::has_key()
            }
            _ => None,
        };
        match saved {
            // The keyring hasn't answered yet.
            None => div().text_color(theme.muted_foreground).child("…").into_any_element(),
            Some(true) => h_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_color(theme.muted_foreground)
                        .child(icon(IconName::Check, IconSize::Sm).text_color(theme.success))
                        .child("Saved"),
                )
                .child(
                    Button::new(id("clear"))
                        .label("Clear")
                        .small()
                        .outline()
                        .on_click(cx.listener(move |_, _, _, cx| Self::clear_secret(def, cx))),
                )
                .into_any_element(),
            Some(false) => {
                let field = match self.fields.get(def.id.as_str()) {
                    Some(Field::Line(input)) => Some(input.clone()),
                    _ => None,
                };
                let empty = field.as_ref().is_none_or(|input| input.read(cx).value().trim().is_empty());
                h_flex()
                    .gap_1()
                    .child(div().w(px(FIELD)).children(field.map(|input| Input::new(&input))))
                    .child(
                        Button::new(id("save"))
                            .label("Save")
                            .small()
                            .outline()
                            .disabled(empty)
                            .on_click(cx.listener(move |this, _, window, cx| this.save_secret(def, window, cx))),
                    )
                    .into_any_element()
            }
        }
    }

    /// A button naming the chosen option, which opens the options.
    fn render_menu(def: &'static Def, options: Vec<Choice>, value: &Value, cx: &mut Context<Self>) -> AnyElement {
        let current = options
            .iter()
            .find(|option| option.value == *value)
            .map_or_else(|| value.as_str().unwrap_or_default().to_owned(), |option| option.label.clone());
        let entity = cx.entity();
        let options = std::rc::Rc::new(options);
        let chosen = value.clone();
        let muted = cx.theme().muted_foreground;
        Button::new(SharedString::from(format!("menu-{}", def.id)))
            .child(
                h_flex()
                    .gap_1p5()
                    .child(SharedString::from(current))
                    .child(icon(IconName::ChevronDown, IconSize::Sm).text_color(muted)),
            )
            .small()
            .outline()
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                options.iter().fold(menu, |menu, option| {
                    let (entity, value) = (entity.clone(), option.value.clone());
                    menu.item(
                        PopupMenuItem::new(SharedString::from(option.label.clone()))
                            .checked(option.value == chosen)
                            .on_click(move |_, _, cx| entity.update(cx, |this, cx| this.set(def, value.clone(), cx))),
                    )
                })
            })
            .into_any_element()
    }

    /// The default model, which opens the models by provider, as every picker shows them.
    fn render_default_model(&self, def: &'static Def, value: &Value, cx: &mut Context<Self>) -> AnyElement {
        let catalog = self.catalog.read(cx);
        let (logo, name) = catalog.face(AgentKind::Hub, None);
        let label = match (value.is_null(), catalog.default_model()) {
            (true, Some(_)) => format!("Automatic · {name}"),
            // Nothing is signed in to start on.
            (true, None) => "Automatic".to_owned(),
            (false, _) => name,
        };
        let set = |pick: fn(&str) -> Value| -> models::OnPick {
            let page = cx.entity();
            std::rc::Rc::new(move |id, _, cx| page.update(cx, |this, cx| this.set(def, pick(id), cx)))
        };
        let (on_pick, automatic) = (set(|id| Value::from(id)), set(|_| Value::Null));
        let current = value.as_str().map(str::to_owned);
        let (face, catalog) = ((logo, label), self.catalog.clone());
        models::ModelPicker {
            id: "default-model",
            name: "Choose default model",
            face,
            catalog,
            current,
            on_pick,
            automatic: Some(automatic),
        }
        .popover(cx)
        .anchor(gpui::Anchor::TopRight)
        .into_any_element()
    }

    /// The options the app knows for `source`, after the default (none).
    fn options(&self, source: Source, cx: &App) -> Vec<Choice> {
        let none = |label: &str| Choice { value: Value::Null, label: label.to_owned() };
        match source {
            Source::Models => std::iter::once(none("Automatic"))
                .chain(
                    self.catalog
                        .read(cx)
                        .models_of(AgentKind::Hub)
                        .iter()
                        .map(|model| Choice { value: Value::from(model.id.clone()), label: model.name.clone() }),
                )
                .collect(),
            Source::Repos => std::iter::once(none("The first repo"))
                .chain(store().read(|settings| settings.repos.clone()).into_iter().map(|path| {
                    Choice {
                        label: path
                            .file_name()
                            .map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned()),
                        value: Value::from(path.display().to_string()),
                    }
                }))
                .collect(),
            Source::Themes => {
                let mut names: Vec<String> = gpui_component::ThemeRegistry::global(cx)
                    .themes()
                    .keys()
                    .filter(|name| ![crate::ui::theme::DEFAULT, crate::ui::theme::LIGHT].contains(&name.as_ref()))
                    .map(ToString::to_string)
                    .collect();
                names.sort();
                std::iter::once(none("The app's own"))
                    .chain(names.into_iter().map(|name| Choice { value: Value::from(name.clone()), label: name }))
                    .collect()
            }
        }
    }

    /// The shortcut's keys: click, then press the new ones.
    fn render_shortcut(&self, def: &'static Def, rebindable: bool, cx: &mut Context<Self>) -> AnyElement {
        // The keys the app binds: none when another shortcut took them.
        let shortcut = def.id.strip_prefix("shortcuts.").unwrap_or_default();
        let keys =
            crate::ui::shortcuts(cx).into_iter().find(|(id, _, _)| *id == shortcut).and_then(|(_, _, keys)| keys);
        let recording = self.recording.as_ref().is_some_and(|(id, _)| *id == def.id);
        let kbd = match &keys {
            Some(keys) => keys_element(keys, cx),
            None => div().text_color(cx.theme().muted_foreground).child("None").into_any_element(),
        };
        if !rebindable {
            return kbd;
        }
        Button::new(SharedString::from(format!("keys-{}", def.id)))
            .small()
            .outline()
            .selected(recording)
            .child(if recording { div().child("Press keys").into_any_element() } else { kbd })
            .on_click(cx.listener(move |this, _, _, cx| this.record(def, cx)))
            .into_any_element()
    }

    /// Waits for the next keys pressed to become `def`'s; Escape gives up.
    fn record(&mut self, def: &'static Def, cx: &mut Context<Self>) {
        if self.recording.as_ref().is_some_and(|(id, _)| *id == def.id) {
            self.recording = None;
            cx.notify();
            return;
        }
        let page = cx.entity().downgrade();
        // Before any binding sees them, so the keys don't also do what they do now.
        let listening = cx.intercept_keystrokes(move |event, _, cx| {
            let keystroke = event.keystroke.clone();
            if keystroke.is_modifier_key() {
                return;
            }
            cx.stop_propagation();
            let _ = page.update(cx, |page, cx| page.recorded(def, &keystroke, cx));
        });
        self.recording = Some((def.id.as_str(), listening));
        cx.notify();
    }

    fn recorded(&mut self, def: &'static Def, keystroke: &Keystroke, cx: &mut Context<Self>) {
        self.recording = None;
        self.conflict = None;
        let plain = !keystroke.modifiers.modified();
        if plain && keystroke.key == "escape" {
            cx.notify();
            return;
        }
        let keys = keystroke.unparse(cx.platform_info().os);
        let shortcut = def.id.strip_prefix("shortcuts.").unwrap_or_default();
        let changed = store().read(|settings| settings.shortcuts.clone());
        let label = Kbd::format(keystroke);
        if !crate::ui::keys_read(&keys, cx) {
            super::page::report(Some(format!("{label} can't be a shortcut")), cx);
        } else if !schema::pickable_keys(&keys) {
            super::page::report(Some(format!("{label} would run as you type: add Ctrl, Alt or another modifier")), cx);
        } else if let Some(with) = schema::shortcut_with(&changed, shortcut, &keys) {
            let with = schema::def(&format!("shortcuts.{with}"));
            match with {
                Some(with) if with.stored() => self.conflict = Some(Conflict { def, keys, with }),
                with => {
                    let name = with.map_or("another shortcut", |with| with.label.as_str());
                    super::page::report(Some(format!("{label} is {name}'s, which can't change")), cx);
                }
            }
        } else {
            self.set(def, Value::from(keys), cx);
        }
        cx.notify();
    }

    fn choose_path(def: &'static Def, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                this.set(def, Value::from(path.display().to_string()), cx);
                if let Some(field) = this.fields.get(def.id.as_str()) {
                    field.set_value(&path.display().to_string(), window, cx);
                }
            });
        })
        .detach();
    }

    /// The setting's value in words, for the search's results.
    pub(super) fn value_label(&self, def: &Def, cx: &App) -> Option<String> {
        let value = store().get(&def.id);
        match &def.kind {
            Kind::Toggle => Some(if value.as_bool().unwrap_or_default() { "On" } else { "Off" }.to_owned()),
            Kind::Choice(options) => {
                options.iter().find(|option| option.value == value).map(|option| option.label.clone())
            }
            Kind::Pick(source) => {
                self.options(*source, cx).into_iter().find(|option| option.value == value).map(|option| option.label)
            }
            Kind::Number { unit, .. } => value.as_f64().map(|number| format!("{number}{unit}")),
            Kind::Path { .. } | Kind::Shortcut { .. } => value
                .as_str()
                .filter(|text| !text.is_empty())
                .map(|text| text.lines().next().unwrap_or_default().to_owned()),
            Kind::List => value.as_array().map(|items| format!("{}", items.len())),
            Kind::Info => self.info(&def.id),
            Kind::Secret { .. } => match crate::voice::has_key() {
                Some(true) => Some("Saved".to_owned()),
                Some(false) => Some("Not set".to_owned()),
                None => None,
            },
            Kind::Integration(_) => integrations::host_of(&def.kind).map(|host| {
                let on = self.connection(host, cx).is_some_and(|connection| connection.on);
                if on { "Enabled" } else { "Not enabled" }.to_owned()
            }),
            Kind::Browser => Some(if self.browser.read(cx).set_up(cx) { "Enabled" } else { "Not enabled" }.to_owned()),
            Kind::McpServers | Kind::Subscription(_) | Kind::Action { .. } => None,
        }
    }
}

/// `keys` drawn as keys; "First to ninth thread" stands for all nine.
pub(crate) fn keys_element(keys: &str, cx: &App) -> AnyElement {
    match Keystroke::parse_with_os(keys, cx.platform_info().os).ok() {
        Some(stroke) if keys.ends_with("-1") => Kbd::label(format!("{}–9", Kbd::format(&stroke))).into_any_element(),
        Some(stroke) => Kbd::new(stroke).into_any_element(),
        None => Kbd::label(keys.to_owned()).into_any_element(),
    }
}
