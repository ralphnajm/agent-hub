//! The `inbox_send` tool: what's written to the user's inbox ([`ar_tasks::bot_posts`]). A bot sends updates and
//! messages, from a turn or from a script; the agent of a chat of the user's, a request it can't go on without.

use ar_data::Hub;
use ar_tasks::Role;
use ar_tasks::bot_posts::{BotPostAction, Op, PostKind};
use serde_json::{Value, json};

use crate::tasks::ToolRole;

pub const TOOL: &str = "inbox_send";

/// Carries out the call by `role`; what the tool answers.
///
/// # Errors
/// A caller that may not, a request while another is open, or arguments that aren't there or make no sense.
pub fn send(hub: &Hub, role: &Role, arguments: &Value) -> Result<String, String> {
    let text = |key: &str| arguments.get(key).and_then(Value::as_str).ok_or_else(|| format!("Give the {key} as text"));
    let op = match role {
        Role::Bot { .. } => {
            let kind = match text("kind")? {
                "update" => PostKind::Update,
                "message" => PostKind::Message,
                other => return Err(format!("kind is update or message, not {other:?}")),
            };
            Op::Send { kind, title: text("title")?.to_owned(), text: text("text")?.to_owned() }
        }
        Role::Agent { thread } => {
            Op::Request { thread: thread.clone(), title: text("title")?.to_owned(), text: text("text")?.to_owned() }
        }
        Role::Operator | Role::App => return Err("Only bots and agents write to the user's inbox".into()),
    };
    let action = BotPostAction::new(op);
    hub.apply(&ar_tasks::data::actor(role), &action).map_err(|err| err.to_string())?;
    let id = action.take().ok_or("It wasn't sent")?;
    Ok(match role {
        Role::Agent { .. } => format!(
            "Sent to the user's inbox as {id}. Do what doesn't need the answer, if anything is left, then end your \
             turn: it comes to you as their message in this chat, which may take hours."
        ),
        _ => format!("Sent to the user's inbox as {id}"),
    })
}

/// The tool as `role` has it. An agent has no kind to pick: what it sends is a request.
pub fn definition(role: ToolRole) -> Value {
    if role != ToolRole::Bot {
        return request_definition();
    }
    json!({
        "name": TOOL,
        "description": "Writes to the user's inbox: an entry of its own that they read on its own and can reply to; the reply comes to you. Use it for what belongs to no ticket or pull request. Don't use it for a question or news about a ticket (task_comment there, with @you), for a review (pull_request_add_reviewer) or for how a project is doing (project_update_post), nor to answer what they write in your chat or under something you sent: the last words of that turn are the answer. kind update is for what can be read later, such as a report on a schedule: it's unread in their inbox, without a desktop notification, and holds what's new since the last one. kind message is for what can't wait for the next update, also when you need something from them to go on: it also makes a desktop notification. Answers with its id.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["update", "message"] },
                "title": { "type": "string", "description": "What it's about, in a few words: the entry's name in the list." },
                "text": { "type": "string", "description": "The text, in Markdown. It stands on its own: nothing before it is shown with it." },
            },
            "required": ["kind", "title", "text"],
        },
    })
}

fn request_definition() -> Value {
    json!({
        "name": TOOL,
        "description": "Sends the user a request in their inbox, with a desktop notification: they read it there on its own and answer it. Use it only for what blocks your work, not for news or for being done. Ask in the chat while the user is likely still there, such as soon after they wrote; when you've worked on alone and nothing is left that you can do without them, send one request here instead, never both for the same thing. Put everything they need to answer in it, all in one request. What's about a ticket or pull request goes there, as a comment with @you (task_comment, pull_request_comment). Afterwards, do what doesn't need the answer, then end your turn: the answer comes to you as their message in this chat. Answers with its id.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "What you need, in a few words: the entry's name in the list." },
                "text": { "type": "string", "description": "The request, in Markdown: what you're working on, what you need to know or have done, and what you'd pick. It stands on its own: nothing of the chat is shown with it." },
            },
            "required": ["title", "text"],
        },
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ar_agents::AgentKind;
    use ar_store::bots::{BotStore, NewBot};
    use ar_tasks::bot_posts;

    use super::*;
    use crate::mcp;

    #[test]
    fn only_a_bot_writes_to_the_inbox_and_each_time_a_post_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(Hub::in_memory().unwrap());
        let bots = BotStore::new(hub.clone(), dir.path().join("bots"), dir.path().join("trash"));
        let new = NewBot { name: "Maily".into(), ..NewBot::default() };
        bots.create(&new, AgentKind::Hub, "t1".into(), 0).unwrap();
        let maily = Role::Bot { id: "maily".into() };
        let call = |role: &Role, arguments: &Value| send(&hub, role, arguments);
        let mail = json!({"kind": "update", "title": " Mail\ntoday ", "text": "Two *invoices*."});
        assert_eq!(call(&maily, &mail).unwrap(), "Sent to the user's inbox as bp1");
        assert_eq!(call(&maily, &mail).unwrap(), "Sent to the user's inbox as bp2");
        let post = hub.read(|read| bot_posts::get(read, ar_tasks::BotPostId(1))).unwrap().unwrap();
        assert_eq!(
            (post.title.as_str(), post.text.as_str(), post.kind),
            ("Mail today", "Two *invoices*.", PostKind::Update)
        );
        assert_eq!((post.bot.as_str(), post.bot_name.as_str()), ("maily", "Maily"));
        for (arguments, why) in [
            (json!({"kind": "alarm", "title": "a", "text": "b"}), "kind is update or message"),
            (json!({"title": "a", "text": "b"}), "Give the kind"),
            (json!({"kind": "message", "title": " ", "text": "b"}), "Give it a title"),
            (json!({"kind": "message", "title": "a", "text": " "}), "nothing written"),
        ] {
            assert!(call(&maily, &arguments).unwrap_err().contains(why), "{arguments}");
        }
        assert!(call(&Role::Operator, &mail).is_err());
        assert!(call(&Role::Bot { id: "gone".into() }, &mail).is_err());
    }

    #[test]
    fn an_agent_has_it_for_a_request_from_the_start_and_one_that_works_for_a_bot_hasnt() {
        for (role, has) in [(ToolRole::Bot, true), (ToolRole::Worker, false), (ToolRole::Agent, true)] {
            assert_eq!(mcp::tool_names(role).contains(&TOOL), has);
            let listed = mcp::catalog(role).into_iter().find(|tool| tool.name.ends_with(TOOL));
            assert_eq!(listed.as_ref().map(|tool| tool.searched), has.then_some(false), "{role:?}");
            let kind = listed.is_some_and(|tool| tool.input_schema["properties"].get("kind").is_some());
            assert_eq!(kind, role == ToolRole::Bot);
        }
        let hub = Hub::in_memory().unwrap();
        ar_tasks::inbox::observe(&hub);
        let meta = json!({"id": "t1", "agent": "codex", "title": "Paint", "created": 1, "updated": 1});
        let meta = serde_json::from_value(meta).unwrap();
        let save = ar_store::thread_data::ThreadAction::Save { repo: "/work".into(), meta };
        hub.apply(&ar_data::Actor::App, &save).unwrap();
        let agent = Role::Agent { thread: ar_tasks::ThreadRef { repo: "/work".into(), id: "t1".into() } };
        let ask = json!({"title": "Which color?", "text": "Red or blue?"});
        let sent = send(&hub, &agent, &ask).unwrap();
        assert!(sent.starts_with("Sent to the user's inbox as bp1. ") && sent.contains("end your turn"), "{sent}");
        assert!(send(&hub, &agent, &ask).unwrap_err().contains("still in their inbox"));
        let post = hub.read(|read| bot_posts::get(read, ar_tasks::BotPostId(1))).unwrap().unwrap();
        assert_eq!((post.bot_name.as_str(), post.label()), ("Codex", "Request"));
    }
}
