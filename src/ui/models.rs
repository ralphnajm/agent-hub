//! The models as every picker shows them: a tab for each provider, with its
//! logo, and its Sign in where the provider isn't signed in. And the mark
//! of a thread, ticket or bot: its model's provider and the model's name, or
//! the agent it ran on for those from before Hub.

use std::rc::Rc;

use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::{ActiveTheme as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};

use super::assets::{agent_icon, provider_icon};
use super::icons::{IconName, icon};
use super::sizes::{IconSize, SizeExt as _, Text};
use super::subscriptions::{self, Spot};
use super::workspace::{Catalog, WorkspaceView};
use crate::agents;
use ar_agents::{AgentKind, ModelOption, Provider};

/// The most of a list of models that shows without scrolling, in pixels.
const LIST_HEIGHT: f32 = 320.;

/// What picking a model does with its id.
pub type OnPick = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// A provider's models, behind its tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// None for models of neither provider.
    pub provider: Option<Provider>,
    pub models: Vec<ModelOption>,
    /// It isn't signed in, so it has no models but a Sign in.
    pub signed_out: bool,
}

impl Group {
    pub fn name(&self) -> &'static str {
        group_name(self.provider)
    }
}

/// The name of the group of `provider`'s models, by which its tab is kept too.
fn group_name(provider: Option<Provider>) -> &'static str {
    provider.map_or("Other", Provider::name)
}

/// `models` by provider, those of the `signed_out` ones left out. A provider
/// with nothing to show, such as before the first check, isn't there.
fn group(models: &[ModelOption], signed_out: impl Fn(Provider) -> bool) -> Vec<Group> {
    let providers = Provider::ALL.into_iter().map(Some).chain([None]);
    let groups = providers.map(|provider| {
        let signed_out = provider.is_some_and(&signed_out);
        let own = models.iter().filter(|model| !signed_out && AgentKind::Hub.plan(Some(&model.id)) == provider);
        Group { provider, models: own.cloned().collect(), signed_out }
    });
    groups.filter(|group| group.signed_out || !group.models.is_empty()).collect()
}

/// `models` by provider, as the sign-ins stand now.
pub fn groups(models: &[ModelOption], cx: &App) -> Vec<Group> {
    group(models, |provider| subscriptions::signed_out(provider, cx))
}

/// The group to show: the one named `tab`, else the first.
pub fn shown<'a>(groups: &'a [Group], tab: Option<&str>) -> Option<&'a Group> {
    groups.iter().find(|group| Some(group.name()) == tab).or_else(|| groups.first())
}

/// What picking a provider's tab does with its group's name.
pub type OnTab = Rc<dyn Fn(&'static str, &mut Window, &mut App)>;

/// A tab for each of `groups`, `shown` selected; none when there's only one.
pub fn tabs(groups: &[Group], shown: Option<&str>, on_tab: &OnTab) -> Option<impl IntoElement + use<>> {
    (groups.len() > 1).then(|| {
        h_flex().gap_1().children(groups.iter().map(|group| {
            let (on_tab, name) = (on_tab.clone(), group.name());
            Button::new((gpui::ElementId::from("provider-tab"), name))
                .accessibility_label(SharedString::from(format!("{name} models")))
                .ghost()
                .small()
                .rounded_full()
                .selected(shown == Some(name))
                .child(
                    h_flex()
                        .gap_1p5()
                        .children(group.provider.map(|provider| provider_icon(provider).size(IconSize::Sm.px())))
                        .child(name),
                )
                .on_click(move |_, window, cx| on_tab(name, window, cx))
        }))
    })
}

/// The tabs and the models of the one shown: `current` is checked and in view, and picking one calls `on_pick`.
#[derive(IntoElement)]
pub struct ModelList {
    models: Vec<ModelOption>,
    current: Option<String>,
    opens_on: Option<&'static str>,
    on_pick: OnPick,
}

/// `opens_on` names the tab that shows until another is picked.
pub fn list(
    models: &[ModelOption],
    current: Option<&str>,
    opens_on: Option<&'static str>,
    on_pick: &OnPick,
) -> ModelList {
    ModelList { models: models.to_vec(), current: current.map(str::to_owned), opens_on, on_pick: on_pick.clone() }
}

impl RenderOnce for ModelList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut chosen = None;
        let tab = window.use_keyed_state("models-tab", cx, |_, _| None::<&'static str>);
        let groups = groups(&self.models, cx);
        let shown = shown(&groups, tab.read(cx).or(self.opens_on)).cloned();
        let name = shown.as_ref().map(Group::name);
        let on_tab: OnTab = Rc::new(move |name, _, cx| {
            tab.update(cx, |tab, cx| {
                *tab = Some(name);
                cx.notify();
            });
        });
        let tabs = tabs(&groups, name, &on_tab);
        // As high as the longest list, so the tabs stay where they are.
        #[allow(clippy::cast_precision_loss)]
        let height = groups.iter().map(|group| group.models.len()).max().unwrap_or(0) as f32 * 2.125;
        let height = (window.rem_size() * height).min(px(LIST_HEIGHT));
        if let Some(group) = shown {
            if let Some(provider) = group.provider.filter(|_| group.signed_out) {
                let place = Spot::Thread { id: "models", named: false };
                let buttons = subscriptions::buttons(provider, place, cx);
                rows.push(h_flex().px_2().py_1().gap_1().children(buttons).into_any_element());
            }
            for option in group.models {
                let selected = self.current.as_deref() == Some(option.id.as_str());
                if selected {
                    chosen = Some(rows.len());
                }
                let (on_pick, id) = (self.on_pick.clone(), option.id);
                let row = Button::new(("model-option", rows.len()))
                    .accessibility_label(SharedString::from(option.name.clone()))
                    .ghost()
                    .w_full()
                    .selected(selected)
                    .child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .child(SharedString::from(option.name))
                            .when(selected, |this| this.child(icon(IconName::Check, IconSize::Md))),
                    )
                    .on_click(move |_, window, cx| on_pick(&id, window, cx));
                rows.push(row.into_any_element());
            }
        }
        let key = SharedString::from(format!("models-scroll-{}", name.unwrap_or_default()));
        let scroll = window.use_keyed_state(key, cx, |_, _| {
            let scroll = ScrollHandle::new();
            if let Some(chosen) = chosen {
                scroll.scroll_to_item(chosen);
            }
            scroll
        });
        let empty = rows.is_empty();
        let list = v_flex()
            .id("models")
            .min_h(height)
            .max_h(px(LIST_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(scroll.read(cx))
            .gap_0p5()
            .when(empty, |this| {
                this.child(div().px_2().text(Text::Sm, cx).text_color(muted).child("Checking the models…"))
            })
            .children(rows);
        v_flex().gap_3().children(tabs).child(list)
    }
}

/// A button showing what's picked, which opens the list and closes with a pick.
pub struct ModelPicker {
    pub id: &'static str,
    /// What it's called for assistive technology.
    pub name: &'static str,
    pub face: (Icon, String),
    pub catalog: Entity<Catalog>,
    pub current: Option<String>,
    pub on_pick: OnPick,
    /// What picking none does, where that's a choice.
    pub automatic: Option<OnPick>,
}

impl ModelPicker {
    pub fn popover(self, cx: &App) -> Popover {
        let Self { id, name, face, catalog, current, on_pick, automatic } = self;
        let (logo, label) = face;
        let trigger = Button::new(id).accessibility_label(name).small().outline().child(
            h_flex()
                .gap_1p5()
                .child(logo.size(IconSize::Sm.px()))
                .child(SharedString::from(label))
                .child(icon(IconName::ChevronDown, IconSize::Sm).text_color(cx.theme().muted_foreground)),
        );
        Popover::new(SharedString::from(format!("{id}-list"))).trigger(trigger).content(move |_, _, cx| {
            let popover = cx.entity();
            let closing = |pick: OnPick| -> OnPick {
                let popover = popover.clone();
                Rc::new(move |id, window, cx| {
                    pick(id, window, cx);
                    popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                })
            };
            let automatic = automatic.clone().map(|pick| {
                let pick = closing(pick);
                Button::new("automatic-model")
                    .accessibility_label("Automatic")
                    .ghost()
                    .w_full()
                    .selected(current.is_none())
                    .child(div().w_full().child("Automatic"))
                    .on_click(move |_, window, cx| pick("", window, cx))
            });
            let catalog = catalog.read(cx);
            let opens_on = catalog.tab_of(current.as_deref());
            let models = catalog.models_of(AgentKind::Hub);
            let models = list(models, current.as_deref(), opens_on, &closing(on_pick.clone()));
            v_flex().w(px(280.)).gap_3().children(automatic).child(models)
        })
    }
}

/// The logo of what `kind` runs on `model`: its provider's on Hub, the agent's
/// own for the others.
pub fn mark(kind: AgentKind, model: Option<&str>) -> Icon {
    match kind.plan(model).filter(|_| kind == AgentKind::Hub) {
        Some(provider) => provider_icon(provider),
        None => agent_icon(kind),
    }
}

impl Catalog {
    /// The model work without one starts on ([`agents::default_model`]).
    pub fn default_model(&self) -> Option<&ModelOption> {
        agents::default_model(self.models_of(AgentKind::Hub))
    }

    /// The tab with `model` of Hub, or with the default model without one.
    pub fn tab_of(&self, model: Option<&str>) -> Option<&'static str> {
        self.or_default(AgentKind::Hub, model).map(|model| group_name(AgentKind::Hub.plan(Some(model))))
    }

    /// `model` of `kind` by its name: as its agent lists it, by its id or the
    /// model it runs, else as it is.
    pub fn model_name(&self, kind: AgentKind, model: &str) -> String {
        let listed = self.models_of(kind).iter();
        let named = listed
            .filter(|option| option.id == model || option.model.as_deref() == Some(model))
            // An id says more than the model several of them run.
            .min_by_key(|option| {
                (option.id != model, option.id == "default", option.id.contains('['), option.id.len())
            });
        named.map_or_else(|| model.to_owned(), |option| agents::model_name(&option.name).to_owned())
    }

    /// `model`, or the one work of `kind` without one starts on.
    pub fn or_default<'a>(&'a self, kind: AgentKind, model: Option<&'a str>) -> Option<&'a str> {
        let default = || self.default_model().map(|model| model.id.as_str());
        model.or_else(|| (kind == AgentKind::Hub).then(default).flatten())
    }

    /// The logo and name of what works on `model` of `kind`, for a thread,
    /// ticket or bot: on Hub the model, the default one when it has none.
    /// Those from before keep the agent they ran on, with its model.
    pub fn face(&self, kind: AgentKind, model: Option<&str>) -> (Icon, String) {
        if kind != AgentKind::Hub {
            let name = model.map(|model| format!("{} · {}", kind.name(), self.model_name(kind, model)));
            return (agent_icon(kind), name.unwrap_or_else(|| kind.name().to_owned()));
        }
        match self.or_default(kind, model) {
            Some(model) => (mark(kind, Some(model)), self.model_name(kind, model)),
            None => (agent_icon(kind), "Default model".to_owned()),
        }
    }
}

impl WorkspaceView {
    /// [`Catalog::face`] of thread `id`, saved as `kind` on `model`: what it
    /// runs on now when it's loaded.
    pub(super) fn thread_face(&self, id: &str, kind: AgentKind, model: Option<&str>, cx: &App) -> (Icon, String) {
        let catalog = self.catalog.read(cx);
        match self.runners.get(id).map(|runner| runner.read(cx)) {
            Some(runner) => {
                let (kind, model) = (runner.agent_kind().unwrap_or(kind), runner.face_model(cx));
                catalog.face(kind, model.as_deref())
            }
            None => catalog.face(kind, model),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models(ids: &[(&str, &str)]) -> Vec<ModelOption> {
        let model = |(id, name): &(&str, &str)| ModelOption {
            id: (*id).to_owned(),
            model: Some((*id).to_owned()),
            name: (*name).to_owned(),
            efforts: Vec::new(),
            detail: None,
        };
        ids.iter().map(model).collect()
    }

    fn all() -> Vec<ModelOption> {
        models(&[
            ("openai-codex/gpt-6.2-sol", "GPT-6.2 Sol"),
            ("claude-code/default", "Default (Claude Opus 5.6)"),
            ("claude-code/claude-opus-5-6", "Claude Opus 5.6"),
        ])
    }

    #[test]
    fn models_are_grouped_by_provider_and_a_signed_out_one_has_its_sign_in() {
        let shape = |groups: Vec<Group>| -> Vec<(&str, usize, bool)> {
            groups.iter().map(|group| (group.name(), group.models.len(), group.signed_out)).collect()
        };
        assert_eq!(shape(group(&all(), |_| false)), [("Claude", 2, false), ("ChatGPT", 1, false)]);
        let claude_out = |provider| provider == Provider::Claude;
        assert_eq!(shape(group(&all(), claude_out)), [("Claude", 0, true), ("ChatGPT", 1, false)]);
        // Not known yet, and models of neither.
        assert_eq!(shape(group(&[], |_| false)), []);
        assert_eq!(shape(group(&models(&[("fake/echo", "Echo")]), |_| false)), [("Other", 1, false)]);
    }

    #[test]
    fn the_picked_tab_shows_or_the_first() {
        let groups = group(&all(), |_| false);
        let name = |tab| shown(&groups, tab).map(Group::name);
        assert_eq!(name(Some("ChatGPT")), Some("ChatGPT"));
        assert_eq!(name(None), Some("Claude"));
        assert_eq!(shown(&groups[..1], Some("ChatGPT")).map(Group::name), Some("Claude"));
        assert_eq!(shown(&[], Some("Claude")), None);
    }

    #[test]
    fn work_shows_its_model_and_old_work_the_agent_it_ran_on() {
        let mut catalog = Catalog::default();
        catalog.models.insert(AgentKind::Hub, all());
        catalog.models.insert(AgentKind::Claude, models(&[("opus", "Opus 5.6")]));
        let name = |kind, model| catalog.face(kind, model).1;
        assert_eq!(name(AgentKind::Hub, Some("claude-code/claude-opus-5-6")), "Claude Opus 5.6");
        assert_eq!(name(AgentKind::Hub, Some("claude-code/default")), "Claude Opus 5.6");
        // Not picked, it's what it will start on; gone from the list, its id.
        assert_eq!(name(AgentKind::Hub, None), "GPT-6.2 Sol");
        assert_eq!(name(AgentKind::Hub, Some("claude-code/claude-opus-4")), "claude-code/claude-opus-4");
        assert_eq!(name(AgentKind::Claude, Some("opus")), "Claude Code · Opus 5.6");
        assert_eq!(name(AgentKind::Codex, None), "Codex");
        assert_eq!(Catalog::default().face(AgentKind::Hub, None).1, "Default model");
    }
}
