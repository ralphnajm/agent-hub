//! A bot's scripts calling the user's MCP servers (`agent-hub call <server>.<tool>`): the app makes
//! the call through its own pool of connections (`crate::mcp::pool`), which holds every server that's on.

use gpui::Context;
use serde_json::Value;

use super::workspace::WorkspaceView;
use crate::data;
use ar_tools::ipc::Response;

impl WorkspaceView {
    /// A script's call of `tool` of the MCP server `server`, as the bot of `thread`: made on a thread of
    /// its own and answered through `answer` when the server has (none now).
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

    /// The external tools the bot of `thread` may call: those of every server that's on, or why one
    /// isn't available. Answered through `answer` once the servers have said.
    pub(super) fn mcp_tools(
        &mut self,
        thread: &str,
        answer: &async_channel::Sender<Response>,
        cx: &mut Context<Self>,
    ) -> Option<Response> {
        if self.bot_of_thread(thread).is_none() {
            return Some(Response::Refused { message: "Only a bot's scripts can call MCP servers".into() });
        }
        let pool = crate::mcp::pool(&data::hub(cx));
        let answer = answer.clone();
        let started = std::thread::Builder::new().name("bot-mcp-tools".into()).spawn(move || {
            let _ = answer.send_blocking(Response::Text { text: pool.listing().to_string() });
        });
        if let Err(err) = started {
            return Some(Response::Error { message: format!("Couldn't list the tools: {err}") });
        }
        None
    }
}
