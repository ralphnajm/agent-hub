//! A bot's scripts calling the user's MCP servers (`agent-hub call <server>.<tool>`), and the bot's
//! own settings tools: the app makes the call through its own pool of connections
//! (`crate::mcp::pool`) once the bot's `mcp_allow` setting allows it, and tells the user when the
//! bot changes that setting.

use gpui::Context;
use gpui_component::notification::Notification;
use serde_json::{Value, json};

use super::notifications::toast;
use super::workspace::WorkspaceView;
use crate::data;
use ar_agents::delivery::Origin;
use ar_store::bots::Bot;
use ar_tools::bot_settings::{self, Call, Change};
use ar_tools::ipc::Response;

/// The text a refusal of `server.tool` gives, which tells the bot how to ask for it.
fn not_allowed(server: &str, tool: &str) -> String {
    format!(
        "`{server}.{tool}` isn't allowed for this bot's scripts. Add `{server}` (or `{server}.{tool}`) with \
         `bot_settings_set` (`mcp_allow`)."
    )
}

impl WorkspaceView {
    /// A script's call of `tool` of the MCP server `server`, as the bot of `thread`: refused unless the
    /// bot's settings allow it, else made on a thread of its own and answered through `answer` when
    /// the server has (none now).
    pub(super) fn mcp_call(
        &mut self,
        thread: &str,
        (server, tool, arguments): (String, String, Value),
        from: Option<&str>,
        answer: &async_channel::Sender<Response>,
        cx: &mut Context<Self>,
    ) -> Option<Response> {
        let Some(bot) = self.bot_of_thread(thread).cloned() else {
            return Some(Response::Refused { message: "Only a bot's scripts can call MCP servers".into() });
        };
        let run = ar_tools::keys::script_name(from);
        let called = format!("{server}.{tool}");
        if ar_store::mcp::reserved(&server) {
            return Some(Response::Error {
                message: format!("{server} is Agent Hub's own tools: call it as `agent-hub call {tool}`"),
            });
        }
        if !bot.may_call(&server, &tool) {
            tracing::info!(bot = %bot.id, %run, call = %called, "A script's MCP call was refused: not allowed");
            let message = not_allowed(&server, &tool);
            if crate::bot_keys::refusal_notice_due(&bot.id) {
                self.tell_refusal(&bot.id, &message, cx);
            }
            return Some(Response::Refused { message });
        }
        let pool = crate::mcp::pool(&data::hub(cx));
        let (answer, bot_id) = (answer.clone(), bot.id.clone());
        let started = std::thread::Builder::new().name("bot-mcp-call".into()).spawn(move || {
            let result = pool.call(&server, &tool, &arguments);
            // A bot paused meanwhile has its scripts stopped: nobody is waiting for the answer.
            if crate::bot_keys::is_suspended(&bot_id) {
                tracing::info!(bot = %bot_id, %run, call = %called, "A script's MCP call ended after its bot was paused");
                return;
            }
            let (outcome, response) = match result {
                Ok(raw) if raw["isError"].as_bool().unwrap_or(false) => {
                    ("the tool failed", Response::Text { text: raw.to_string() })
                }
                Ok(raw) => ("done", Response::Text { text: raw.to_string() }),
                Err(message) => ("the server couldn't be used", Response::Error { message }),
            };
            tracing::info!(bot = %bot_id, %run, call = %called, outcome, "A script called an MCP server");
            let _ = answer.send_blocking(response);
        });
        if let Err(err) = started {
            return Some(Response::Error { message: format!("Couldn't start the call: {err}") });
        }
        None
    }

    /// The external tools the bot of `thread` may call: each allowed server's tools that the list
    /// allows, or why the server isn't available. Answered through `answer` once the servers have said.
    pub(super) fn mcp_tools(
        &mut self,
        thread: &str,
        answer: &async_channel::Sender<Response>,
        cx: &mut Context<Self>,
    ) -> Option<Response> {
        let Some(bot) = self.bot_of_thread(thread).cloned() else {
            return Some(Response::Refused { message: "Only a bot's scripts can call MCP servers".into() });
        };
        if bot.mcp_allow.is_empty() {
            return Some(Response::Text { text: json!({ "servers": [] }).to_string() });
        }
        let pool = crate::mcp::pool(&data::hub(cx));
        let answer = answer.clone();
        let started = std::thread::Builder::new().name("bot-mcp-tools".into()).spawn(move || {
            let servers: Vec<Value> = bot
                .mcp_servers()
                .into_iter()
                .map(|server| match pool.tools(server) {
                    Ok(tools) => {
                        let tools: Vec<Value> = tools
                            .into_iter()
                            .filter(|tool| bot.may_call(server, &tool.name))
                            .map(|tool| {
                                json!({ "name": tool.name, "description": tool.description, "input_schema": tool.schema })
                            })
                            .collect();
                        json!({ "server": server, "tools": tools })
                    }
                    Err(reason) => json!({ "server": server, "unavailable": reason }),
                })
                .collect();
            let _ = answer.send_blocking(Response::Text { text: json!({ "servers": servers }).to_string() });
        });
        if let Err(err) = started {
            return Some(Response::Error { message: format!("Couldn't list the tools: {err}") });
        }
        None
    }

    /// A bot's call of one of its settings tools: `bot_settings_get`, or `bot_settings_set`, which
    /// tells the user what the bot changed.
    pub(super) fn bot_settings_tool(
        &mut self,
        thread: &str,
        tool: &str,
        arguments: &Value,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let bot = self.bot_of_thread(thread).cloned().ok_or("Only a bot has settings of its own")?;
        match bot_settings::parse(tool, arguments).map_err(|err| format!("{err:#}"))? {
            Call::Get => Ok(bot_settings::get(&bot)),
            Call::SetMcpAllow(list) => {
                let said = bot_settings::changed(&bot.mcp_allow, &list);
                if let Some(change) = Change::between(&bot.mcp_allow, &list) {
                    self.set_mcp_allow(&bot, list, cx)?;
                    // Told once per change: setting the same list again changes nothing.
                    self.tell_operator_of_allowlist(&bot, &change.notice(&bot.name), cx);
                }
                Ok(said)
            }
        }
    }

    /// Saves `list` as the MCP allowlist of `bot` (no notice: the caller says who changed it).
    pub(super) fn set_mcp_allow(&mut self, bot: &Bot, list: Vec<String>, cx: &mut Context<Self>) -> Result<(), String> {
        let saved = Bot { mcp_allow: list, ..bot.clone() };
        self.bot_store.save(&saved).map_err(|err| format!("Couldn't save the setting: {err}"))?;
        self.bots = self.bot_store.list();
        cx.notify();
        Ok(())
    }

    /// Tells the user that a bot changed what its scripts may call.
    fn tell_operator_of_allowlist(&mut self, bot: &Bot, text: &str, cx: &mut Context<Self>) {
        tracing::info!(bot = %bot.id, "A bot changed its MCP allowlist: {text}");
        toast(Notification::info(text.to_owned()), cx);
        let home = self.bot_store.home(&bot.id);
        self.notify_bot_change(bot, home, text, cx);
    }

    /// Tells `bot` once a minute that a script's call was refused, so it knows it needs the setting.
    fn tell_refusal(&mut self, bot: &str, text: &str, cx: &mut Context<Self>) {
        let notice = ar_agents::delivery::BotNotice {
            group: "script refusals".into(),
            origin: Origin::App,
            card: ar_agents::delivery::MessageCard {
                title: "A script's call was refused".into(),
                text: text.to_owned(),
                source: None,
            },
            kind: ar_agents::delivery::NoticeKind::Message(format!("A script of yours was refused: {text}")),
        };
        self.queue_bot_notice(bot, notice, cx);
    }
}
