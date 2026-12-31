//! The `inbox_send` tool: what a bot writes to the user's inbox ([`ar_tasks::bot_posts`]). For bots only, from a
//! turn or from a script.

use ar_data::Hub;
use ar_tasks::Role;
use ar_tasks::bot_posts::{BotPostAction, Op, PostKind};
use serde_json::{Value, json};

pub const TOOL: &str = "inbox_send";

/// Carries out the call by `role`; what the tool answers.
///
/// # Errors
/// A caller that isn't a bot, or arguments that aren't there or make no sense.
pub fn send(hub: &Hub, role: &Role, arguments: &Value) -> Result<String, String> {
    if !matches!(role, Role::Bot { .. }) {
        return Err("Only bots write to the user's inbox".into());
    }
    let text = |key: &str| arguments.get(key).and_then(Value::as_str).ok_or_else(|| format!("Give the {key} as text"));
    let kind = match text("kind")? {
        "update" => PostKind::Update,
        "message" => PostKind::Message,
        other => return Err(format!("kind is update or message, not {other:?}")),
    };
    let op = Op::Send { kind, title: text("title")?.to_owned(), text: text("text")?.to_owned() };
    let action = BotPostAction::new(op);
    hub.apply(&ar_tasks::data::actor(role), &action).map_err(|err| err.to_string())?;
    let id = action.take().ok_or("It wasn't sent")?;
    Ok(format!("Sent to the user's inbox as {id}"))
}

pub fn definition() -> Value {
    json!({
        "name": TOOL,
        "description": "Writes to the user's inbox: an entry of its own that they read on its own and can reply to; the reply comes to you. Use it for what belongs to no ticket or pull request. Don't use it for a question or news about a ticket (task_comment there, with @you), for a review (pull_request_add_reviewer) or for how a project is doing (project_update_post), nor to answer what they write in your chat or under something you sent: the last words of that turn are the answer. kind update is for what can be read later, such as a report on a schedule: it's unread in their inbox, without a desktop notification, and holds what's new since the last one. kind message is for what can't wait for the next update: it also makes a desktop notification. Answers with its id.",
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ar_agents::AgentKind;
    use ar_store::bots::{BotStore, NewBot};
    use ar_tasks::bot_posts;

    use super::*;
    use crate::mcp;
    use crate::tasks::ToolRole;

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
        for (role, has) in [(ToolRole::Bot, true), (ToolRole::Worker, false), (ToolRole::Agent, false)] {
            assert_eq!(mcp::tool_names(role).contains(&TOOL), has);
        }
    }
}
