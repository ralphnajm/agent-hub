//! The tools a bot has for its own settings: `bot_settings_get` and `bot_settings_set`. Only a bot
//! has them, and they act on that bot alone. Today the one setting is `mcp_allow`: the MCP servers
//! and tools its scripts may call (`agent-hub call <server>.<tool>`, see [`crate::cli`]). The
//! operator sees a change as a notice, and sees and edits the list in the bot's settings.

use anyhow::{Result, bail};
use serde_json::{Value, json};

use ar_store::bots::{Bot, check_mcp_entry};

pub const NAMES: [&str; 2] = ["bot_settings_get", "bot_settings_set"];

/// The setting that lists what the bot's scripts may call.
pub const MCP_ALLOW: &str = "mcp_allow";

/// A bot settings tool's call, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Get,
    /// Sets the list of allowed servers and tools.
    SetMcpAllow(Vec<String>),
}

/// Reads a call of the bot settings tool `tool`.
///
/// # Errors
/// What's wrong with the call: an unknown setting, or a value that isn't a list of `server` or
/// `server.tool` entries.
pub fn parse(tool: &str, arguments: &Value) -> Result<Call> {
    if tool == "bot_settings_get" {
        return Ok(Call::Get);
    }
    let id = arguments.get("id").and_then(Value::as_str).map_or_default(str::trim);
    if id != MCP_ALLOW {
        bail!("There's no bot setting {id:?}; the setting is {MCP_ALLOW}");
    }
    let Some(entries) = arguments.get("value").and_then(Value::as_array) else {
        bail!("{MCP_ALLOW} is a list of servers and tools, such as [\"thunderbird.search_messages\"]");
    };
    let mut list: Vec<String> = Vec::new();
    for entry in entries {
        let Some(entry) = entry.as_str().map(str::trim) else { bail!("{MCP_ALLOW}'s entries are strings") };
        check_mcp_entry(entry).map_err(anyhow::Error::msg)?;
        if !list.iter().any(|known| known == entry) {
            list.push(entry.to_owned());
        }
    }
    Ok(Call::SetMcpAllow(list))
}

/// What `bot_settings_get` answers: the settings the bot may see.
pub fn get(bot: &Bot) -> String {
    json!({ MCP_ALLOW: bot.mcp_allow }).to_string()
}

/// What changed between two lists of allowed entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

impl Change {
    /// What changed from `before` to `after`; none if the same entries are there.
    pub fn between(before: &[String], after: &[String]) -> Option<Self> {
        let added: Vec<String> = after.iter().filter(|entry| !before.contains(entry)).cloned().collect();
        let removed: Vec<String> = before.iter().filter(|entry| !after.contains(entry)).cloned().collect();
        (!added.is_empty() || !removed.is_empty()).then_some(Self { added, removed })
    }

    /// What the operator is told when the bot `name` made the change.
    pub fn notice(&self, name: &str) -> String {
        let mut parts = Vec::new();
        if !self.added.is_empty() {
            parts.push(format!("{name} can now call {} from its scripts", self.added.join(", ")));
        }
        if !self.removed.is_empty() {
            let verb = if self.added.is_empty() { format!("{name} can no longer") } else { "can no longer".into() };
            parts.push(format!("{verb} call {} from its scripts", self.removed.join(", ")));
        }
        parts.join("; ")
    }
}

/// What `bot_settings_set` answers.
pub fn changed(before: &[String], after: &[String]) -> String {
    let list = |entries: &[String]| format!("[{}]", entries.join(", "));
    if Change::between(before, after).is_none() {
        return format!("{MCP_ALLOW} is already {}: nothing changed", list(after));
    }
    format!("Changed {MCP_ALLOW}: {} → {}", list(before), list(after))
}

pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "bot_settings_get",
            "description": "Your own settings, as JSON: mcp_allow, the MCP servers and tools your scripts may call with `agent-hub call <server>.<tool>`. Empty means none. Use it before you write a script that calls a server, to see what's allowed.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true },
        }),
        json!({
            "name": "bot_settings_set",
            "description": "Changes one of your own settings. mcp_allow is the list of the user's MCP servers and tools your scripts may call with `agent-hub call <server>.<tool> '<json>'` (so a routine check needs no turn): each entry is `server` (all its tools) or `server.tool`, such as [\"thunderbird.search_messages\"]. Give the whole list; [] allows none. Allow only what a script needs, as narrowly as you can: the user is told when you change it, and sees it in your settings. Use it when a script needs a server's tool you can't call yet.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "enum": [MCP_ALLOW], "description": "The setting." },
                    "value": { "type": "array", "items": { "type": "string" }, "description": "The whole list of allowed entries, each `server` or `server.tool`." },
                },
                "required": ["id", "value"],
            },
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    #[test]
    fn a_set_reads_a_list_of_valid_entries_once_each() {
        let call = parse("bot_settings_set", &json!({"id": "mcp_allow", "value": [" a.b ", "c", "a.b"]})).unwrap();
        assert_eq!(call, Call::SetMcpAllow(list(&["a.b", "c"])));
        assert_eq!(
            parse("bot_settings_set", &json!({"id": "mcp_allow", "value": []})).unwrap(),
            Call::SetMcpAllow(vec![])
        );
        assert_eq!(parse("bot_settings_get", &json!({})).unwrap(), Call::Get);
        for bad in [
            json!({"id": "other", "value": []}),
            json!({"value": []}),
            json!({"id": "mcp_allow"}),
            json!({"id": "mcp_allow", "value": "a.b"}),
            json!({"id": "mcp_allow", "value": [1]}),
            json!({"id": "mcp_allow", "value": ["a b"]}),
            json!({"id": "mcp_allow", "value": ["a.b.c"]}),
        ] {
            assert!(parse("bot_settings_set", &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_change_is_what_was_added_and_removed_and_none_if_the_same() {
        let before = list(&["a.x", "b"]);
        assert_eq!(Change::between(&before, &list(&["b", "a.x"])), None);
        let change = Change::between(&before, &list(&["b", "c.y"])).unwrap();
        assert_eq!((change.added.clone(), change.removed.clone()), (list(&["c.y"]), list(&["a.x"])));
        assert_eq!(
            change.notice("Maily"),
            "Maily can now call c.y from its scripts; can no longer call a.x from its scripts"
        );
        let only = Change::between(&before, &list(&["a.x"])).unwrap();
        assert_eq!(only.notice("Maily"), "Maily can no longer call b from its scripts");
        assert_eq!(changed(&[], &list(&["t.s"])), "Changed mcp_allow: [] → [t.s]");
        assert!(changed(&before, &before).contains("nothing changed"));
    }

    #[test]
    fn the_tools_are_defined() {
        let names: Vec<_> = definitions().iter().map(|tool| tool["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(names, NAMES);
    }
}
