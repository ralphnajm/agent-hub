//! The model and effort picker, and the context ring.

use super::ChatView;

use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::hover_card::HoverCard;
use gpui_component::popover::Popover;
use gpui_component::progress::{Progress, ProgressCircle};
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};

use crate::agents;
use crate::ui::assets::agent_icon;
use crate::ui::icons::{IconName, icon};
use crate::ui::models::{self, OnPick, mark};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_agents::transcript::{percent_label, tokens_label};
use ar_agents::{AgentKind, ContextKind, ContextUsage};

impl ChatView {
    /// The model and effort, which open a picker of the models by provider and their effort.
    /// A thread from before Hub also has the agent it's on there, to stay with it.
    pub(super) fn render_model_picker(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let agent = self.shown_agent(cx)?;
        let model = self.current_model(cx);
        let id = model.as_ref().map(|model| model.id.clone());
        let label = model.map_or_else(|| agent.name().to_owned(), |model| agents::model_name(&model.name).to_owned());
        let label = SharedString::from(label);
        let effort = self.current_effort(cx);
        let theme = cx.theme();
        let trigger = Button::new("model").ghost().accessibility_label("Model and effort").child(
            h_flex()
                .gap_1p5()
                .child(mark(agent, id.as_deref()).size(IconSize::Md.px()))
                .child(div().font_weight(FontWeight::MEDIUM).child(label))
                .when_some(effort, |this, effort| {
                    this.child(div().text_color(theme.muted_foreground).child(effort_label(&effort)))
                })
                .child(icon(IconName::ChevronDown, IconSize::Sm).text_color(theme.muted_foreground)),
        );
        let view = cx.entity();
        Some(Popover::new("model-picker").anchor(gpui::Anchor::BottomRight).trigger(trigger).content(
            move |_, _, cx| {
                let this = view.read(cx);
                let theme = cx.theme();
                let current_model = this.current_model(cx);
                let current = current_model.as_ref().map(|model| model.id.clone());
                let efforts = current_model.map_or_default(|model| model.efforts);
                let chosen_effort = this.current_effort(cx);
                let models = this.catalog.read(cx).models_of(AgentKind::Hub);
                let heading =
                    |text: &'static str| div().text(Text::Sm, cx).text_color(theme.muted_foreground).child(text);
                let active = this.shown_agent(cx);
                // The agent a thread from before runs on, to stay with it.
                let own = this.old_agent(cx).map(|kind| {
                    let view = view.clone();
                    let stays = active == Some(kind);
                    let label = format!("Stay on {}", kind.name());
                    Button::new("own-agent")
                        .accessibility_label(SharedString::from(label.clone()))
                        .ghost()
                        .w_full()
                        .selected(stays)
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .child(agent_icon(kind).size(IconSize::Sm.px()))
                                .child(div().flex_1().child(SharedString::from(label)))
                                .when(stays, |this| this.child(icon(IconName::Check, IconSize::Md))),
                        )
                        .on_click(move |_, window, cx| view.update(cx, |this, cx| this.stay(window, cx)))
                });
                let picking = view.clone();
                let on_pick: OnPick = std::rc::Rc::new(move |id, window, cx| {
                    picking.update(cx, |this, cx| this.set_model(id, window, cx));
                });
                let current = current.filter(|_| active == Some(AgentKind::Hub));
                // An old thread's agent has one provider, whatever its model.
                let opens_on = active.and_then(|agent| match agent {
                    AgentKind::Hub => this.catalog.read(cx).tab_of(current.as_deref()),
                    old => old.plan(None).map(ar_agents::Provider::name),
                });
                let models = models::list(models, current.as_deref(), opens_on, &on_pick);
                let effort_pills = (!efforts.is_empty()).then(|| {
                    h_flex().gap_1().children(efforts.iter().enumerate().map(|(index, effort)| {
                        let (view, level) = (view.clone(), effort.clone());
                        Button::new(("effort", index))
                            .outline()
                            .small()
                            .rounded_full()
                            .selected(chosen_effort.as_deref() == Some(level.as_str()))
                            .label(effort_label(effort))
                            .on_click(move |_, _, cx| view.update(cx, |this, cx| this.set_effort(&level, cx)))
                    }))
                });
                // A bot works unattended, so its pick says what Hub may do.
                let full_access = active == Some(AgentKind::Hub) && this.thread(cx).is_bot_home();
                v_flex()
                    .w(px(300.))
                    .gap_3()
                    .children(own)
                    .when(full_access, |this| {
                        const ACCESS: &str = "Hub always has full access";
                        let note = div().id("picker-access").role(gpui::Role::Label).aria_value(ACCESS);
                        this.child(note.child(heading(ACCESS)))
                    })
                    .child(models)
                    .when_some(effort_pills, |this, pills| {
                        this.child(v_flex().gap_1p5().child(heading("Effort")).child(pills))
                    })
            },
        ))
    }

    /// How full the context window is, as a ring with the breakdown on hover.
    pub(super) fn render_context(&self, cx: &Context<Self>) -> AnyElement {
        let usage = self.transcript(cx).context.clone().filter(|usage| usage.max > 0);
        let theme = cx.theme();
        #[allow(clippy::cast_precision_loss)]
        let percent = usage.as_ref().map_or(0., |usage| usage.used as f32 * 100. / usage.max as f32);
        let ring = div()
            .id("context-ring")
            .size_8()
            .flex()
            .items_center()
            .justify_center()
            // As big as the send button's arrow, so its ring (a share of its width) reads as a gauge.
            .child(ProgressCircle::new("context-progress").value(percent).color(theme.primary).size(IconSize::Lg.px()));
        // Empty until the agent says, so nothing beside it moves when it does.
        let Some(usage) = usage else { return ring.into_any_element() };
        HoverCard::new("context")
            .anchor(gpui::Anchor::BottomRight)
            .trigger(ring)
            .content(move |_, _, cx| context_breakdown(&usage, percent, cx))
            .into_any_element()
    }
}

/// The context window's use, by category.
fn context_breakdown(usage: &ContextUsage, percent: f32, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let row = |name: String, value: String| {
        h_flex()
            .justify_between()
            .gap_6()
            .child(SharedString::from(name))
            .child(div().text_color(theme.muted_foreground).child(SharedString::from(value)))
    };
    let mut counted: Vec<_> =
        usage.categories.iter().filter(|c| c.kind != ContextKind::Deferred && c.tokens > 0).collect();
    counted.sort_by_key(|category| std::cmp::Reverse(category.tokens));
    let deferred: Vec<_> =
        usage.categories.iter().filter(|c| c.kind == ContextKind::Deferred && c.tokens > 0).collect();
    v_flex()
        .w(px(280.))
        .gap_2()
        .text(Text::Sm, cx)
        .child(
            h_flex()
                .justify_between()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Context"))
                .child(SharedString::from(format!("{}/{}", tokens_label(usage.used), tokens_label(usage.max)))),
        )
        .child(Progress::new("context-bar").value(percent).color(theme.primary))
        .child(
            v_flex()
                .gap_1()
                .children(counted.into_iter().map(|c| row(c.name.clone(), percent_label(c.tokens, usage.max)))),
        )
        .when(!deferred.is_empty(), |this| {
            this.child(div().h(px(1.)).bg(theme.border)).child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child("Loaded when needed, not counted as used."),
                    )
                    .children(deferred.into_iter().map(|c| row(c.name.clone(), tokens_label(c.tokens)))),
            )
        })
}

/// An effort level the short way.
pub(crate) fn effort_label(effort: &str) -> SharedString {
    match effort {
        "low" => "Low".into(),
        "medium" => "Med".into(),
        "high" => "High".into(),
        "xhigh" => "XHigh".into(),
        "max" => "Max".into(),
        other => SharedString::from(other.to_owned()),
    }
}
