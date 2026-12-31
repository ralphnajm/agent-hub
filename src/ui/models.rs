//! The models as every picker shows them: a tab for each agent installed, with
//! its logo and its own models, those of Agent Hub's own agent by their
//! provider, and a Sign in where one is needed first. And the mark of a thread,
//! ticket or bot: its model's provider and the model's name on Hub, or the agent
//! it runs on.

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
use ar_agents::{AgentKind, ModelOption, Provider, Readiness};

/// The most of a list of models that shows without scrolling, in pixels.
const LIST_HEIGHT: f32 = 320.;

/// Whether an agent hadn't listed its models yet when the picker drawn here opened. Such a picker has the room of a
/// full one for as long as it's open: its models would otherwise move what's in it from under the pointer as they come.
pub fn opened_early(groups: &[Group], window: &mut Window, cx: &mut App) -> bool {
    let early = groups.iter().any(|group| group.note().is_some());
    // Kept while the picker is drawn, so each opening asks again.
    *window.use_keyed_state("models-opened-early", cx, |_, _| early).read(cx)
}

/// What picking a model does with its agent and its id.
pub type OnPick = Rc<dyn Fn(AgentKind, &str, &mut Window, &mut App)>;

/// What picking none does.
pub type OnAutomatic = Rc<dyn Fn(&mut App)>;

/// Whose models a picker offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    /// Every agent's that's installed.
    Installed,
    /// Agent Hub's own alone: what bots run on.
    Hub,
}

/// An agent's models, behind its tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub agent: AgentKind,
    /// One for each provider with something to show; empty before the first check.
    pub sections: Vec<Section>,
}

/// The models of one provider of an agent's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// None for models of neither provider.
    pub provider: Option<Provider>,
    pub models: Vec<ModelOption>,
    /// What it takes to have models, when a sign-in is missing or its program is too old.
    pub needs: Option<Needs>,
}

/// What it takes to run a section's models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Needs {
    /// A sign-in, with the buttons the app has for it.
    SignIn(Provider),
    /// What the user does elsewhere, as it's said.
    Said(String),
}

impl Section {
    /// Its heading, where an agent has several.
    pub fn name(&self) -> &'static str {
        self.provider.map_or("Other", Provider::name)
    }
}

/// What stands in place of an agent's models until it has listed them.
const CHECKING: &str = "Checking the models…";

impl Needs {
    /// What to say where the app has no button for it.
    pub fn note(&self) -> Option<String> {
        match self {
            Self::SignIn(_) => None,
            Self::Said(note) => Some(note.clone()),
        }
    }
}

impl Group {
    /// What to say of an agent with nothing to pick yet.
    pub fn note(&self) -> Option<&'static str> {
        self.sections.is_empty().then_some(CHECKING)
    }
}

/// The models of Agent Hub's own agent by provider, those of the `signed_out` ones left out.
/// A provider with nothing to show, such as before the first check, isn't there.
fn by_provider(models: &[ModelOption], signed_out: impl Fn(Provider) -> bool) -> Vec<Section> {
    let providers = Provider::ALL.into_iter().map(Some).chain([None]);
    let sections = providers.map(|provider| {
        let needs = provider.filter(|provider| signed_out(*provider)).map(Needs::SignIn);
        let own = models.iter().filter(|model| AgentKind::Hub.plan(Some(&model.id)) == provider);
        let models = if needs.is_some() { Vec::new() } else { own.cloned().collect() };
        Section { provider, models, needs }
    });
    sections.filter(|section| section.needs.is_some() || !section.models.is_empty()).collect()
}

/// The models of Claude Code or Codex, `agent`, as they list them.
fn own(agent: AgentKind, models: &[ModelOption], readiness: Option<&Readiness>) -> Vec<Section> {
    let provider = agent.plan(None);
    let needs = match readiness {
        // Claude Code's sign-in is the app's to start.
        Some(Readiness::SignedOut { .. }) if agent == AgentKind::Claude => provider.map(Needs::SignIn),
        Some(Readiness::SignedOut { command }) => {
            Some(Needs::Said(format!("Run `{command}` in a terminal to sign in")))
        }
        Some(Readiness::Unsupported { minimum, .. }) => {
            Some(Needs::Said(format!("Update {} to {minimum} or newer", agent.name())))
        }
        _ => None,
    };
    let models = if needs.is_some() { Vec::new() } else { models.to_vec() };
    if needs.is_none() && models.is_empty() {
        return Vec::new();
    }
    vec![Section { provider, models, needs }]
}

/// The agents `from` offers with their models, as `catalog` and the sign-ins stand now.
pub fn groups(catalog: &Catalog, from: From, cx: &App) -> Vec<Group> {
    let agents = match from {
        From::Installed => catalog.installed.clone(),
        From::Hub => vec![AgentKind::Hub],
    };
    let sections = |agent| match agent {
        AgentKind::Hub => by_provider(catalog.models_of(agent), |provider| subscriptions::signed_out(provider, cx)),
        agent => own(agent, catalog.models_of(agent), catalog.readiness.get(&agent)),
    };
    agents.into_iter().map(|agent| Group { agent, sections: sections(agent) }).collect()
}

/// The group to show: the one of `agent`, else the first.
fn shown(groups: &[Group], agent: Option<AgentKind>) -> Option<&Group> {
    groups.iter().find(|group| Some(group.agent) == agent).or_else(|| groups.first())
}

/// What picking an agent's tab does.
type OnTab = Rc<dyn Fn(AgentKind, &mut Window, &mut App)>;

/// A tab for each of `groups`, that of `shown` selected; none when there's only one.
fn tabs(groups: &[Group], shown: Option<AgentKind>, on_tab: &OnTab) -> Option<impl IntoElement + use<>> {
    (groups.len() > 1).then(|| {
        h_flex().gap_1().children(groups.iter().map(|group| {
            let (on_tab, agent) = (on_tab.clone(), group.agent);
            Button::new((gpui::ElementId::from("agent-tab"), agent.id()))
                .accessibility_label(SharedString::from(format!("{} models", agent.name())))
                .ghost()
                .small()
                .rounded_full()
                .selected(shown == Some(agent))
                .child(h_flex().gap_1p5().child(agent_icon(agent).size(IconSize::Sm.px())).child(agent.name()))
                .on_click(move |_, window, cx| on_tab(agent, window, cx))
        }))
    })
}

/// The tabs and the models of the one shown: `current` is checked and in view, and picking one calls `on_pick`.
#[derive(IntoElement)]
pub struct ModelList {
    groups: Vec<Group>,
    current: Option<(AgentKind, String)>,
    opens_on: Option<AgentKind>,
    on_pick: OnPick,
}

/// `opens_on` is whose tab shows until another is picked.
pub fn list(
    groups: Vec<Group>,
    current: Option<(AgentKind, String)>,
    opens_on: Option<AgentKind>,
    on_pick: &OnPick,
) -> ModelList {
    ModelList { groups, current, opens_on, on_pick: on_pick.clone() }
}

impl RenderOnce for ModelList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut chosen = None;
        let tab = window.use_keyed_state("models-tab", cx, |_, _| None::<AgentKind>);
        let group = shown(&self.groups, tab.read(cx).or(self.opens_on)).cloned();
        let agent = group.as_ref().map(|group| group.agent);
        let on_tab: OnTab = Rc::new(move |agent, _, cx| {
            tab.update(cx, |tab, cx| {
                *tab = Some(agent);
                cx.notify();
            });
        });
        let tabs = tabs(&self.groups, agent, &on_tab);
        // As high as the longest list, so the tabs stay where they are.
        let lines = |group: &Group| -> usize {
            let headings = if group.sections.len() > 1 { group.sections.len() } else { 0 };
            headings + group.sections.iter().map(|section| section.models.len().max(1)).sum::<usize>()
        };
        #[allow(clippy::cast_precision_loss)]
        let height = self.groups.iter().map(lines).max().unwrap_or(0) as f32 * 2.125;
        let height = (window.rem_size() * height).min(px(LIST_HEIGHT));
        let height = if opened_early(&self.groups, window, cx) { px(LIST_HEIGHT) } else { height };
        if let Some(Group { agent, sections }) = group {
            let several = sections.len() > 1;
            for section in sections {
                if several {
                    let name = section.name();
                    rows.push(
                        h_flex()
                            .id(("models-heading", rows.len()))
                            .role(gpui::Role::Label)
                            .aria_value(name)
                            .flex_none()
                            .h_8()
                            .px_2()
                            .gap_1p5()
                            .text(Text::Sm, cx)
                            .text_color(muted)
                            .children(section.provider.map(|of| provider_icon(of).size(IconSize::Sm.px())))
                            .child(name)
                            .into_any_element(),
                    );
                }
                match section.needs {
                    Some(Needs::SignIn(provider)) => {
                        let buttons =
                            subscriptions::buttons(provider, Spot::Thread { id: "models", named: several }, cx);
                        rows.push(h_flex().px_2().py_1().gap_1().children(buttons).into_any_element());
                    }
                    Some(needs @ Needs::Said(_)) => {
                        let line = SharedString::from(needs.note().unwrap_or_default());
                        rows.push(
                            div()
                                .id("models-need")
                                .role(gpui::Role::Note)
                                .aria_label(line.clone())
                                .px_2()
                                .py_1()
                                .text(Text::Sm, cx)
                                .text_color(muted)
                                .child(line)
                                .into_any_element(),
                        );
                    }
                    None => {}
                }
                for option in section.models {
                    let selected = self.current.as_ref().is_some_and(|(of, model)| *of == agent && *model == option.id);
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
                        .on_click(move |_, window, cx| on_pick(agent, &id, window, cx));
                    rows.push(row.into_any_element());
                }
            }
        }
        let key = SharedString::from(format!("models-scroll-{}", agent.map_or_default(AgentKind::id)));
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
            .when(empty, |this| this.child(div().px_2().text(Text::Sm, cx).text_color(muted).child(CHECKING)))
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
    pub from: From,
    pub current: Option<(AgentKind, String)>,
    pub on_pick: OnPick,
    /// What picking none does, where that's a choice.
    pub automatic: Option<OnAutomatic>,
}

impl ModelPicker {
    pub fn popover(self, cx: &App) -> Popover {
        let Self { id, name, face, catalog, from, current, on_pick, automatic } = self;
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
            let automatic = automatic.clone().map(|pick| {
                let popover = popover.clone();
                Button::new("automatic-model")
                    .accessibility_label("Automatic")
                    .ghost()
                    .w_full()
                    .selected(current.is_none())
                    .child(div().w_full().child("Automatic"))
                    .on_click(move |_, window, cx| {
                        pick(cx);
                        popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                    })
            });
            let on_pick = on_pick.clone();
            let closing: OnPick = Rc::new(move |agent, id, window, cx| {
                on_pick(agent, id, window, cx);
                popover.update(cx, |popover, cx| popover.dismiss(window, cx));
            });
            let groups = groups(catalog.read(cx), from, cx);
            let opens_on = current.as_ref().map_or(AgentKind::Hub, |(agent, _)| *agent);
            let models = list(groups, current.clone(), Some(opens_on), &closing);
            v_flex().w(px(300.)).gap_3().children(automatic).child(models)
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
    /// The model that work on Hub without one starts on ([`agents::default_model`]).
    pub fn default_model(&self) -> Option<&ModelOption> {
        agents::default_model(self.models_of(AgentKind::Hub))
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
    /// Others say their agent, with its model.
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
    fn hubs_models_are_by_provider_and_a_signed_out_one_has_its_sign_in() {
        let shape = |sections: Vec<Section>| -> Vec<(&str, usize, bool)> {
            sections.iter().map(|section| (section.name(), section.models.len(), section.needs.is_some())).collect()
        };
        assert_eq!(shape(by_provider(&all(), |_| false)), [("Claude", 2, false), ("ChatGPT", 1, false)]);
        let claude_out = |provider| provider == Provider::Claude;
        assert_eq!(shape(by_provider(&all(), claude_out)), [("Claude", 0, true), ("ChatGPT", 1, false)]);
        // Not known yet, and models of neither.
        assert_eq!(shape(by_provider(&[], |_| false)), []);
        assert_eq!(shape(by_provider(&models(&[("fake/echo", "Echo")]), |_| false)), [("Other", 1, false)]);
    }

    #[test]
    fn an_installed_agent_lists_its_own_models_or_how_to_sign_in() {
        let opus = models(&[("opus", "Opus 5.6")]);
        let listed = own(AgentKind::Claude, &opus, Some(&Readiness::Ready));
        assert_eq!((listed.len(), &listed[0].models, &listed[0].needs), (1, &opus, &None));
        assert_eq!(own(AgentKind::Claude, &[], None), []);
        // What it listed before it was signed out can't be picked.
        let out = |command: &str| Readiness::SignedOut { command: command.to_owned() };
        let claude = own(AgentKind::Claude, &opus, Some(&out("claude auth login")));
        assert_eq!((claude[0].models.len(), &claude[0].needs), (0, &Some(Needs::SignIn(Provider::Claude))));
        let codex = own(AgentKind::Codex, &[], Some(&out("codex login")));
        // One the app has a button for needs no words; nor does an agent with something to show.
        let said = |sections: &[Section]| sections[0].needs.as_ref().and_then(Needs::note);
        assert_eq!(said(&codex).as_deref(), Some("Run `codex login` in a terminal to sign in"));
        assert_eq!(said(&claude), None);
        // Too old for Agent Hub, it isn't checked for models.
        let old = Readiness::Unsupported { version: "2.1.0".into(), minimum: "2.1.327".into() };
        let old = own(AgentKind::Claude, &opus, Some(&old));
        assert_eq!((old[0].models.len(), said(&old).as_deref()), (0, Some("Update Claude Code to 2.1.327 or newer")));
        assert_eq!(Group { agent: AgentKind::Codex, sections: codex }.note(), None);
        assert_eq!(Group { agent: AgentKind::Codex, sections: Vec::new() }.note(), Some(CHECKING));
    }

    #[test]
    fn the_picked_tab_shows_or_the_first() {
        let groups = AgentKind::ALL.map(|agent| Group { agent, sections: Vec::new() });
        let name = |agent| shown(&groups, agent).map(|group| group.agent);
        assert_eq!(name(Some(AgentKind::Hub)), Some(AgentKind::Hub));
        assert_eq!(name(None), Some(AgentKind::Claude));
        // One that isn't installed has no tab.
        assert_eq!(shown(&groups[..1], Some(AgentKind::Codex)).map(|group| group.agent), Some(AgentKind::Claude));
        assert_eq!(shown(&[], Some(AgentKind::Claude)), None);
    }

    #[test]
    fn work_on_hub_shows_its_model_and_other_work_its_agent_too() {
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
