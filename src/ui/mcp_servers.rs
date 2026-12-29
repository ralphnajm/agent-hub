//! The MCP servers the app gives sessions (`ar_store::mcp`), in Settings: one
//! list, every server of which every session gets (each chat, ticket worker
//! and bot, in every repo), to turn on and off, sign in to and open. Adding
//! and changing one is [`crate::ui::mcp_dialog`]'s; the user's own Chrome
//! isn't listed, being an integration of its own (`crate::ui::settings`). How
//! each server is doing is what the app's own probe last found, the same for
//! every agent (`crate::mcp_probe`, read from `ar_store::mcp::McpState`); a
//! change reaches new sessions and a thread's next resume.

use std::collections::BTreeMap;

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
    px,
};
use gpui_component::button::Button;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use crate::data::{self, Live};
use crate::ui::icons::{IconName, icon};
use crate::ui::mcp_dialog::{self, McpDialog};
use crate::ui::mcp_import;
use crate::ui::repo_settings::{list, mono, muted, name as name_label, row};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::Actor;
use ar_store::mcp::{self as store, Health, McpAction, McpServer, McpState, SignInStatus, Transport};

pub struct McpServersView {
    servers: Entity<Live<Vec<McpServer>>>,
    /// What the probe last found about each server, by id.
    states: Entity<Live<BTreeMap<String, McpState>>>,
    /// How many times the probe was asked to check: a state older than the last ask is being checked again.
    asked: Entity<Live<u64>>,
    _subscriptions: Vec<Subscription>,
}

/// How a server is doing, as the probe found.
struct Doing {
    health: Option<Health>,
    /// The probe hasn't answered since the screen last asked.
    checking: bool,
    tools: u32,
    /// Why it isn't connected.
    error: Option<String>,
    sign_in: Option<SignInStatus>,
}

impl McpServersView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let servers = Live::new(store::KINDS, store::all, cx);
        let states = Live::new(store::KINDS, store::states, cx);
        let asked = Live::new(store::KINDS, store::asked, cx);
        let found = crate::mcp::changes(cx);
        let subscriptions = vec![
            cx.observe(&servers, |_, _, cx| cx.notify()),
            cx.observe(&states, |_, _, cx| cx.notify()),
            cx.observe(&asked, |_, _, cx| cx.notify()),
            cx.observe(&found, |_, _, cx| cx.notify()),
        ];
        let view = Self { servers, states, asked, _subscriptions: subscriptions };
        // How many of the agents' own servers are new, for the dialog to say.
        crate::mcp::scan(mcp_dialog::repos(), cx);
        // How the servers are doing now: what the probe found before may be old.
        data::apply(Actor::App, McpAction::Check, cx);
        view
    }

    /// How `server` is doing, from what the probe last found.
    fn doing(&self, server: &McpServer, cx: &App) -> Doing {
        let asked = *self.asked.read(cx).get();
        let state = self.states.read(cx).get().get(&server.id);
        Doing {
            health: state.map(|state| state.health),
            checking: server.enabled && state.is_none_or(|state| state.answered < asked),
            tools: state.map_or(0, |state| state.tools),
            error: state.and_then(|state| state.error.clone()),
            sign_in: state.and_then(|state| state.sign_in.clone()),
        }
    }

    fn set_enabled(id: String, enabled: bool, cx: &mut App) {
        data::apply(Actor::Operator, McpAction::SetEnabled { id, enabled }, cx);
    }

    /// Signs in to `server` in the browser.
    fn sign_in(server: String, cx: &mut App) {
        data::apply(Actor::Operator, McpAction::SignIn { server }, cx);
    }

    fn render_server(&self, index: usize, server: &McpServer, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let doing = self.doing(server, cx);
        let (status, color) = match (server.enabled, doing.health) {
            (false, _) => ("Off", theme.muted_foreground),
            (true, _) if doing.checking => ("Checking", theme.muted_foreground),
            (true, Some(Health::Connected)) => ("Connected", theme.success),
            (true, Some(Health::NeedsSignIn)) => ("Needs sign-in", theme.warning),
            (true, Some(Health::Failed)) => ("Failed", theme.danger),
            (true, None) => ("On", theme.muted_foreground),
        };
        let signing_in = doing.sign_in == Some(SignInStatus::Pending);
        // One Sign in for a server that needs it; a remote one that failed may only need a new one
        // (an expired token answers 401 to some servers).
        let remote = matches!(server.transport, Transport::Remote { .. });
        let needs = doing.health == Some(Health::NeedsSignIn) || remote && doing.health == Some(Health::Failed);
        let sign_in = (server.enabled && !doing.checking && needs || signing_in).then_some(signing_in);
        let tools =
            Some(doing.tools).filter(|count| *count > 0 && server.enabled && doing.health == Some(Health::Connected));
        let edited = server.clone();
        // Why it isn't connected: a tooltip, and in the row's name.
        let reason = if server.enabled && !doing.checking {
            doing.error.clone().filter(|_| doing.health != Some(Health::Connected))
        } else {
            None
        };
        let named = match &reason {
            Some(reason) => format!("{} · {status} · {reason}", server.name),
            None => format!("{} · {status}", server.name),
        };
        let tip = SharedString::from(reason.unwrap_or_default());
        row(cx)
            .id(("server", index))
            .role(gpui::Role::ListItem)
            // Its name and how it's doing, to find it by.
            .aria_label(SharedString::from(named))
            .cursor_pointer()
            .hover(|this| this.bg(theme.secondary.opacity(0.5)))
            .on_click(move |_, window, cx| McpDialog::edit(edited.clone(), window, cx))
            .child(div().size(px(8.)).flex_none().rounded_full().bg(color))
            .child(name_label(&server.name))
            .child(div().flex_1().min_w_0().child(mono(server.transport.summary(), cx)))
            .when_some(tools, |this, tools| {
                this.child(muted(if tools == 1 { "1 tool".into() } else { format!("{tools} tools") }, cx))
            })
            .child(div().id(("server-status", index)).flex_none().text_color(color).child(status).when(
                !tip.is_empty(),
                |this| {
                    this.tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                },
            ))
            .when_some(sign_in, |this, busy| {
                let id = server.id.clone();
                this.child(
                    Button::new(("sign-in", index))
                        .label(if busy { "Signing in" } else { "Sign in" })
                        .small()
                        .disabled(busy)
                        .tooltip("In your browser")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            // Otherwise the row opens its form too.
                            cx.stop_propagation();
                            Self::sign_in(id.clone(), cx);
                        })),
                )
            })
            .child({
                let id = server.id.clone();
                Switch::new(("server-on", index))
                    .checked(server.enabled)
                    .tooltip("For new sessions")
                    .accessibility_label(SharedString::from(format!("Use {}", server.name)))
                    .on_click(cx.listener(move |_, on: &bool, _, cx| {
                        // Otherwise the row opens its form too.
                        cx.stop_propagation();
                        Self::set_enabled(id.clone(), *on, cx);
                        cx.notify();
                    }))
            })
            .into_any_element()
    }
}

impl Render for McpServersView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut servers = self.servers.read(cx).get().clone();
        // The Browser row's; another one like it stays here.
        let browser = crate::mcp::browser(&servers).map(|server| server.id.clone());
        servers.retain(|server| Some(&server.id) != browser.as_ref());
        let rows: Vec<AnyElement> =
            servers.iter().enumerate().map(|(index, server)| self.render_server(index, server, cx)).collect();
        // Why a sign-in failed, while the server still needs one.
        let failed = servers.iter().filter(|server| server.enabled).find_map(|server| {
            let state = self.states.read(cx).get().get(&server.id)?;
            match &state.sign_in {
                Some(SignInStatus::Failed { message }) if state.health != Health::Connected => {
                    Some(format!("{}: {message}", server.name))
                }
                _ => None,
            }
        });
        let applies = if crate::mcp::kept() == crate::mcp::Kept::File {
            "Changes apply to new sessions and a thread's next resume. No keyring was found: secret values are in a file only you can read."
        } else {
            "Changes apply to new sessions and a thread's next resume."
        };
        v_flex()
            .gap_2()
            .text(Text::Sm, cx)
            .child(
                h_flex()
                    .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).text(Text::Base, cx).child("MCP servers"))
                    .child(
                        Button::new("open-add")
                            .icon(icon(IconName::Plus, IconSize::Sm))
                            .label("Add MCP")
                            .small()
                            .outline()
                            .on_click(|_, window, cx| McpDialog::add(window, cx)),
                    ),
            )
            .when_some(failed, |this, error| {
                this.child(div().text_color(theme.danger).child(SharedString::from(error)))
            })
            .child(list(rows.is_empty(), rows.into_iter(), cx))
            .child(mcp_import::connectors_note(cx))
            .child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).child(applies))
    }
}
