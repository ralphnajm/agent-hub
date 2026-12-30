//! The `bot_delete` tool, shared by every role. A bot's scripts don't have it ([`crate::keys::resolve`]
//! refuses it to a bot's key): deleting a bot shouldn't run unattended.

use ar_store::bots::{Bot, TRASH_DAYS};
use serde_json::{Value, json};

pub const TOOL: &str = "bot_delete";

#[derive(Debug, PartialEq, Eq)]
pub struct Call {
    /// The bot's id, `bot:<id>` or exact name.
    pub bot: String,
    /// Whether the agents at work on its tickets go on.
    pub let_workers_finish: bool,
}

/// Reads the request; [`find`] settles which bot it means.
///
/// # Errors
/// No bot named, or a field of another type.
pub fn parse(arguments: &Value) -> Result<Call, String> {
    // Some models send null for what they leave out.
    let given = |key| arguments.get(key).filter(|value| !value.is_null());
    let bot =
        given("bot").map(|value| value.as_str().ok_or("Give bot as text.")).transpose()?.map_or_default(str::trim);
    if bot.is_empty() {
        return Err("Say which bot: its id or exact name.".into());
    }
    let let_workers_finish = given("let_workers_finish")
        .map(|value| value.as_bool().ok_or("Give let_workers_finish as true or false."))
        .transpose()?
        .unwrap_or(true);
    Ok(Call { bot: bot.to_owned(), let_workers_finish })
}

/// The one of `bots` that `target` names, for the agent of the bot `caller` (none for another agent).
///
/// # Errors
/// No bot or several go by it, which lists the bots, or it's the caller itself.
pub fn find<'a>(bots: &'a [Bot], caller: Option<&str>, target: &str) -> Result<&'a Bot, String> {
    let by_id = target.strip_prefix("bot:").map(str::trim);
    let mut named = bots.iter().filter(|bot| match by_id {
        Some(id) => bot.id == id,
        None => bot.id == target || bot.name.trim() == target,
    });
    let bot = match (named.next(), named.next()) {
        (Some(bot), None) => bot,
        (found, _) => {
            let what = if found.is_some() {
                format!("Several bots go by {target:?}: give one as bot:<id>.")
            } else {
                format!("There's no bot {target:?}.")
            };
            let list: Vec<_> = bots.iter().map(|bot| format!("{} (bot:{})", bot.name, bot.id)).collect();
            return Err(format!("{what} The bots: {}", list.join(", ")));
        }
    };
    if caller == Some(bot.id.as_str()) {
        return Err("That's you: a bot can't delete itself. The user can, from your row in the sidebar.".into());
    }
    Ok(bot)
}

/// What the tool answers once `bot` is gone, which had `workers` agents at work.
pub fn answer(bot: &Bot, workers: usize, let_workers_finish: bool) -> String {
    let work = match (workers, let_workers_finish) {
        (0, _) => String::new(),
        (1, true) => " Its running worker finishes its ticket.".into(),
        (1, false) => " Its running worker was stopped.".into(),
        (count, true) => format!(" Its {count} running workers finish their tickets."),
        (count, false) => format!(" Its {count} running workers were stopped."),
    };
    format!(
        "Deleted the bot {} (bot:{}).{work} The user can restore it from Settings › Storage within {TRASH_DAYS} days.",
        bot.name, bot.id
    )
}

pub fn definition() -> Value {
    json!({
        "name": TOOL,
        "description": format!("Deletes another bot, as Delete in the app does. Use it only when the user asked for that bot to go. The bot stops and its automations and scripts with it, its open tickets with an agent go to the user and its others become unassigned, and its chats stay. The user is told who deleted it, and can restore it from Settings › Storage for {TRASH_DAYS} days, its automations paused. You can't delete yourself, and scripts can't call this."),
        "inputSchema": {
            "type": "object",
            "properties": {
                "bot": { "type": "string", "description": "The bot's id (trial or bot:trial) or its exact name." },
                "let_workers_finish": { "type": "boolean", "description": "Whether the agents running on its tickets now finish them. Defaults to true; false stops them." },
            },
            "required": ["bot"],
        },
        "annotations": { "destructiveHint": true },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(id: &str, name: &str) -> Bot {
        serde_json::from_value(
            json!({"version": 3, "id": id, "name": name, "agent": "hub", "thread": format!("{id}-thread"), "created": 0}),
        )
        .unwrap()
    }

    #[test]
    fn workers_finish_unless_told_otherwise() {
        let call = |let_workers_finish| Ok(Call { bot: "Trial".into(), let_workers_finish });
        assert_eq!(parse(&json!({"bot": " Trial "})), call(true));
        assert_eq!(parse(&json!({"bot": "Trial", "let_workers_finish": null})), call(true));
        assert_eq!(parse(&json!({"bot": "Trial", "let_workers_finish": false})), call(false));
        for (arguments, message) in [
            (json!({}), "Say which bot: its id or exact name."),
            (json!({"bot": " "}), "Say which bot: its id or exact name."),
            (json!({"bot": 4}), "Give bot as text."),
            (json!({"bot": "Trial", "let_workers_finish": "no"}), "Give let_workers_finish as true or false."),
        ] {
            assert_eq!(parse(&arguments).unwrap_err(), message);
        }
    }

    #[test]
    fn a_bot_goes_by_its_id_or_exact_name() {
        let bots = [bot("hubie", "Hubie"), bot("trial", "Trial run")];
        for target in ["trial", "bot:trial", "Trial run"] {
            assert_eq!(find(&bots, Some("hubie"), target).unwrap().id, "trial", "{target}");
        }
        for target in ["Trial", "trial run", "bot:Trial run", "gone"] {
            let err = find(&bots, Some("hubie"), target).unwrap_err();
            assert_eq!(err, format!("There's no bot {target:?}. The bots: Hubie (bot:hubie), Trial run (bot:trial)"));
        }
    }

    #[test]
    fn a_name_several_bots_have_is_refused_and_an_id_settles_it() {
        // The second's name is the first's id too.
        let bots = [bot("trial", "Trial"), bot("trial-2", "Trial"), bot("other", "trial")];
        for target in ["Trial", "trial"] {
            let err = find(&bots, None, target).unwrap_err();
            assert!(err.starts_with("Several bots go by") && err.contains("Trial (bot:trial-2)"), "{err}");
        }
        assert_eq!(find(&bots, None, "bot:trial").unwrap().id, "trial");
        assert_eq!(find(&bots, None, "trial-2").unwrap().id, "trial-2");
    }

    #[test]
    fn a_bot_cant_delete_itself() {
        let bots = [bot("hubie", "Hubie"), bot("trial", "Trial")];
        for target in ["hubie", "bot:hubie", "Hubie"] {
            assert!(find(&bots, Some("hubie"), target).unwrap_err().contains("can't delete itself"), "{target}");
            // Another agent may.
            assert!(find(&bots, None, target).is_ok());
        }
    }
}
