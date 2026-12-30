//! Tools for the app itself: settings, integrations, and making and deleting a bot.
//!
//! They're open to every agent and bot. The settings and integration tools never reach a key.
//! What an agent changes is said to the user in the status bar, and in the log with who made it.

use gpui::{App, Context};

use super::bots::BotStart;
use super::outcomes::{Outcome, say};
use super::workspace::WorkspaceView;
use crate::agents::{self, Use};
use ar_agents::AgentKind;
use ar_data::Actor;
use ar_store::bots::NewBot;
use ar_tasks::{AgentSpec, Host, ThreadRef};
use ar_tools::app_usage;
use ar_tools::bot_create;
use ar_tools::bot_delete;
use ar_tools::integrations::{self, Call as IntegrationCall, Effects};
use ar_tools::settings::{self, Call as SettingsCall, Options};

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
            self.settings_call(&actor, call, cx)?
        } else {
            let call = integrations::parse(tool, arguments).map_err(|err| format!("{err}"))?;
            self.integration_call(&actor, call, cx)?
        };
        let (text, what) = changed;
        if let Some(what) = what {
            // The setting's id or the action, never a value.
            let target = arguments.get("id").or_else(|| arguments.get("action")).and_then(|id| id.as_str());
            tracing::info!(%who, thread = %caller.id, tool, target = target.unwrap_or(""), "Changed {what}");
            say(Outcome::info(format!("{who} changed {what}")), cx);
        }
        Ok(text)
    }

    /// How the app is used over the days asked for, up to now.
    pub(super) fn app_usage_tool(&self, arguments: &serde_json::Value) -> Result<String, String> {
        let (from, to) = app_usage::parse(arguments, crate::clock::today())?;
        let hub = self.tasks.hub();
        crate::app_usage::write(hub);
        hub.read(|read| app_usage::report(read, from, to)).map_err(|err| err.to_string())
    }

    /// Makes a bot on behalf of the caller, without opening it.
    pub(super) fn bot_create_tool(
        &mut self,
        caller: &ThreadRef,
        arguments: &serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let call = bot_create::parse(arguments)?;
        let asked = AgentSpec { kind: call.agent.unwrap_or_else(agents::for_bots), model: call.model, effort: None };
        let (spec, note) = match agents::old_agent_hook() {
            Some(_) => (asked, None),
            // Whoever's model it is, a bot runs it on Agent Hub's own agent.
            None => self.asked_on_hub(&asked, Use::Chat, cx)?,
        };
        let new = NewBot { name: call.name, instructions: call.instructions, model: spec.model };
        let bot = self.make_bot(&new, spec.kind, BotStart::Tool(caller), cx)?;
        let who = self.caller_name(caller);
        tracing::info!(%who, thread = %caller.id, bot = %bot.id, "Made a bot");
        let id = bot.id.clone();
        let view = cx.weak_entity();
        let made = Outcome::success(format!("{who} made the bot {}", bot.name)).action("Open", move |window, cx| {
            let _ = view.update(cx, |this, cx| this.open_bot(&id, window, cx));
        });
        say(made, cx);
        Ok(serde_json::json!({
            "id": bot.id,
            "name": bot.name,
            "agent": bot.agent.id(),
            "model": bot.model,
            "note": note,
            "home": self.bot_store.home(&bot.id),
            "thread": bot.thread,
        })
        .to_string())
    }

    /// Deletes a bot on behalf of the caller, as the app's Delete does.
    pub(super) fn bot_delete_tool(
        &mut self,
        caller: &ThreadRef,
        arguments: &serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let call = bot_delete::parse(arguments)?;
        let itself = self.bot_of_thread(&caller.id).map(|bot| bot.id.as_str());
        let bot = bot_delete::find(&self.bots, itself, &call.bot)?.clone();
        let who = self.caller_name(caller);
        let workers = self.running_workers(&bot).len();
        self.delete_bot(&bot.id, call.let_workers_finish, cx)?;
        tracing::info!(%who, thread = %caller.id, bot = %bot.id, "Deleted a bot for an agent");
        say(Outcome::success(format!("{who} deleted the bot {}", bot.name)), cx);
        Ok(bot_delete::answer(&bot, workers, call.let_workers_finish))
    }

    fn settings_call(&self, actor: &Actor, call: SettingsCall, cx: &App) -> Result<(String, Option<String>), String> {
        let store = crate::data::settings();
        match call {
            SettingsCall::SettingsGet { id, search } => {
                let options = self.setting_options(cx);
                Ok((settings::get(store, &options, id.as_deref(), search.as_deref())?, None))
            }
            SettingsCall::SettingsSet { id, mut value } => {
                // A model goes by its short name too, as for the other tools.
                if id.trim() == "default_model"
                    && let Some(model) = value.as_str().filter(|model| !model.trim().is_empty())
                {
                    let models = self.catalog.read(cx).models_of(AgentKind::Hub);
                    value = agents::asked(None, Some(model), None, models, Use::Chat)?.0.model.into();
                }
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

    /// The repos, themes and models the settings that pick one offer, as the Settings page lists them.
    fn setting_options(&self, cx: &App) -> Options {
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
        let models = self.catalog.read(cx).models_of(AgentKind::Hub).iter().map(|model| model.id.clone()).collect();
        Options { repos, themes, models }
    }

    /// What the agent and model a tool named for a chat or ticket come to, with
    /// what to say when it's another model: Claude Code and Codex are themselves
    /// where they're installed, else the nearest there is on Agent Hub's own agent.
    pub(super) fn asked_model(
        &self,
        asked: &AgentSpec,
        work: Use,
        cx: &App,
    ) -> Result<(AgentSpec, Option<String>), String> {
        if asked.kind == AgentKind::Hub || !self.agents.iter().any(|agent| agent.kind == asked.kind) {
            return self.asked_on_hub(asked, work, cx);
        }
        let models = self.catalog.read(cx).models_of(asked.kind);
        agents::asked_itself(asked.kind, asked.model.as_deref(), asked.effort.as_deref(), models)
    }

    /// [`Self::asked_model`] on Agent Hub's own agent alone ([`agents::asked`]).
    pub(super) fn asked_on_hub(
        &self,
        asked: &AgentSpec,
        work: Use,
        cx: &App,
    ) -> Result<(AgentSpec, Option<String>), String> {
        let models = self.catalog.read(cx).models_of(AgentKind::Hub);
        agents::asked(Some(asked.kind), asked.model.as_deref(), asked.effort.as_deref(), models, work)
    }
}
