//! Tools for the app itself: settings, integrations and making a bot.
//!
//! They're open to every agent and bot. The settings and integration tools never reach a key.
//! What an agent changes is said to the user as a toast, and in the log with who made it.

use gpui::{App, Context};
use gpui_component::Sizable as _;
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::notification::Notification;

use super::bots::BotStart;
use super::notifications::toast;
use super::workspace::WorkspaceView;
use ar_agents::{AgentKind, DetectedAgent};
use ar_data::Actor;
use ar_store::bots::NewBot;
use ar_tasks::{Host, ThreadRef};
use ar_tools::bot_create;
use ar_tools::integrations::{self, Call as IntegrationCall, Effects};
use ar_tools::settings::{self, Call as SettingsCall, Options};

/// The form's default, or an explicit pick from the agents that are on.
fn bot_agent(agents: &[DetectedAgent], requested: Option<AgentKind>) -> Result<AgentKind, String> {
    match requested {
        Some(agent) if agents.iter().any(|enabled| enabled.kind == agent) => Ok(agent),
        Some(agent) => Err(format!("{} isn't on. Choose an agent that's on.", agent.name())),
        None => crate::agents::bot_default(agents).ok_or_else(|| "Choose an agent that's on.".into()),
    }
}

/// What the integration tools do outside the data layer, in the app.
struct AppEffects<'a>(&'a mut App);

impl Effects for AppEffects<'_> {
    fn sync_now(&mut self, host: Host, actor: &Actor) {
        crate::integrations::sync_now_as(host, actor, self.0);
    }

    fn disconnect(&mut self, host: Host, actor: &Actor) {
        let task = crate::integrations::disconnect_as(host, actor, self.0);
        self.0
            .spawn(async move |_| {
                if let Err(err) = task.await {
                    tracing::warn!("Could not disconnect from {host}: {err:#}");
                }
            })
            .detach();
    }
}

impl WorkspaceView {
    /// The answer of settings or integration tool `tool` called by the agent of `caller`.
    pub(super) fn app_tool(
        &mut self,
        caller: &ThreadRef,
        tool: &str,
        arguments: &serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let role = self.caller_role(caller);
        let actor = ar_tasks::data::actor(&role);
        let who = self.caller_name(caller);
        let changed = if settings::NAMES.contains(&tool) {
            let call = settings::parse(tool, arguments).map_err(|err| format!("{err}"))?;
            Self::settings_call(&actor, call, cx)?
        } else {
            let call = integrations::parse(tool, arguments).map_err(|err| format!("{err}"))?;
            self.integration_call(&actor, call, cx)?
        };
        let (text, what) = changed;
        if let Some(what) = what {
            // The setting's id or the action, never a value.
            let target = arguments.get("id").or_else(|| arguments.get("action")).and_then(|id| id.as_str());
            tracing::info!(%who, thread = %caller.id, tool, target = target.unwrap_or(""), "Changed {what}");
            toast(Notification::info(format!("{who} changed {what}")), cx);
        }
        Ok(text)
    }

    /// Makes a bot on behalf of the caller, without opening it.
    pub(super) fn bot_create_tool(
        &mut self,
        caller: &ThreadRef,
        arguments: &serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let call = bot_create::parse(arguments)?;
        let agent = bot_agent(&self.agents, call.agent)?;
        let model = if let Some(choice) = &call.model {
            let runner = self.runners.get(&caller.id).ok_or("This conversation isn't running in Agent Hub")?;
            let option = runner.read(cx).model_of(agent, Some(choice), cx)?.ok_or_else(|| {
                format!("No models are known for {} yet. Leave model out or try again later.", agent.name())
            })?;
            Some(option.id)
        } else {
            None
        };
        let new = NewBot { name: call.name, instructions: call.instructions, model };
        let bot = self.make_bot(&new, agent, BotStart::Tool(caller), cx)?;
        let who = self.caller_name(caller);
        tracing::info!(%who, thread = %caller.id, bot = %bot.id, "Made a bot");
        let id = bot.id.clone();
        let view = cx.weak_entity();
        let note = Notification::success(format!("{who} made the bot {}", bot.name)).action(move |_, _, _| {
            let (id, view) = (id.clone(), view.clone());
            Button::new("new-bot-open").label("Open").small().ghost().on_click(move |_, window, cx| {
                let _ = view.update(cx, |this, cx| this.open_bot(&id, window, cx));
                window.clear_notifications(cx);
            })
        });
        toast(note.autohide(true), cx);
        Ok(serde_json::json!({
            "id": bot.id,
            "name": bot.name,
            "agent": bot.agent.id(),
            "home": self.bot_store.home(&bot.id),
            "thread": bot.thread,
        })
        .to_string())
    }

    fn settings_call(actor: &Actor, call: SettingsCall, cx: &App) -> Result<(String, Option<String>), String> {
        let store = crate::data::settings();
        match call {
            SettingsCall::SettingsGet { id, search } => {
                let options = Self::setting_options(cx);
                Ok((settings::get(store, &options, id.as_deref(), search.as_deref())?, None))
            }
            SettingsCall::SettingsSet { id, value } => {
                let done = settings::set(store, actor, &id, value)?;
                Ok((done.text, done.what))
            }
        }
    }

    fn integration_call(
        &mut self,
        actor: &Actor,
        call: IntegrationCall,
        cx: &mut Context<Self>,
    ) -> Result<(String, Option<String>), String> {
        let hub = self.tasks.hub();
        match call {
            IntegrationCall::IntegrationList => Ok((integrations::list(hub)?, None)),
            IntegrationCall::IntegrationGet { service } => Ok((integrations::get(hub, &service)?, None)),
            IntegrationCall::IntegrationUpdate(update) => {
                let done = integrations::update(hub, actor, &update, &mut AppEffects(cx))?;
                Ok((done.text, done.what))
            }
        }
    }

    /// The repos and themes the settings that pick one offer, as the Settings page lists them.
    fn setting_options(cx: &App) -> Options {
        let repos = crate::data::settings()
            .read(|settings| settings.repos.clone())
            .into_iter()
            .map(|path| path.display().to_string())
            .collect();
        let mut themes: Vec<String> = gpui_component::ThemeRegistry::global(cx)
            .themes()
            .keys()
            .filter(|name| ![super::theme::DEFAULT, super::theme::LIGHT].contains(&name.as_ref()))
            .map(ToString::to_string)
            .collect();
        themes.sort();
        Options { repos, themes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_agent_defaults_like_the_form_and_refuses_an_agent_that_isnt_on() {
        let detected = |kind: AgentKind| DetectedAgent { kind, path: kind.id().into(), version: None };
        let agents = [detected(AgentKind::Claude), detected(AgentKind::Hub)];
        assert_eq!(bot_agent(&agents, None), Ok(AgentKind::Claude));
        assert_eq!(bot_agent(&agents, Some(AgentKind::Hub)), Ok(AgentKind::Hub));
        assert_eq!(
            bot_agent(&agents, Some(AgentKind::Codex)).unwrap_err(),
            "Codex isn't on. Choose an agent that's on."
        );
        assert!(bot_agent(&agents[1..], None).is_err());
    }
}
