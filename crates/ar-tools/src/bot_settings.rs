//! The tools a bot has for its own settings: `bot_settings_get` and `bot_settings_set`. Only a bot
//! has them, and they act on that bot alone. Today the one setting is `avatar`.

use std::path::{Component, Path};

use anyhow::{Result, bail};
use serde_json::{Value, json};

pub const NAMES: [&str; 2] = ["bot_settings_get", "bot_settings_set"];

/// The setting that is the bot's avatar.
pub const AVATAR: &str = "avatar";

/// A bot settings tool's call, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Get,
    /// Back to the avatar drawn from its id.
    DefaultAvatar,
    /// The next generated look.
    Shuffle,
    /// A picture, by its path in the bot's home.
    Image(String),
}

/// Reads a call of the bot settings tool `tool`.
///
/// # Errors
/// What's wrong with the call: an unknown setting or value, or a path that isn't inside the
/// bot's home.
pub fn parse(tool: &str, arguments: &Value) -> Result<Call> {
    if tool == "bot_settings_get" {
        return Ok(Call::Get);
    }
    let id = arguments.get("id").and_then(Value::as_str).map_or_default(str::trim);
    if id != AVATAR {
        bail!("There's no bot setting {id:?}; the setting is {AVATAR}");
    }
    let value = arguments.get("value");
    match value.and_then(Value::as_str) {
        Some("default") => return Ok(Call::DefaultAvatar),
        Some("shuffle") => return Ok(Call::Shuffle),
        _ => {}
    }
    let Some(path) = value.and_then(|value| value.get("image")).and_then(Value::as_str).map(str::trim) else {
        bail!("{AVATAR} is \"default\", \"shuffle\" or {{\"image\": \"<path in your home>\"}}");
    };
    let inside = Path::new(path).components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if path.is_empty() || !inside {
        bail!("Give the image's path relative to your home, inside it: {path:?} isn't one");
    }
    Ok(Call::Image(path.to_owned()))
}

/// What `bot_settings_get` answers: `avatar` is `default`, `generated` or `image`.
pub fn get(avatar: &str) -> String {
    json!({ AVATAR: avatar }).to_string()
}

pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "bot_settings_get",
            "description": "Your own settings, as JSON: avatar, the face the user sees you by, which is \"default\" (drawn from your id), \"generated\" (another generated one) or \"image\" (a picture). Use it before you change your avatar, to see what you have.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true },
        }),
        json!({
            "name": "bot_settings_set",
            "description": "Changes one of your own settings. avatar is the face the user sees you by, everywhere you appear: \"default\", \"shuffle\" for the next generated one, or {\"image\": \"<path>\"} for a PNG, JPEG, WebP or GIF in your home, given relative to it, which is cropped to its centre square. The user is told when you change it. Use it when the user asks you to change your face, or you want one that says what you do.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "enum": [AVATAR], "description": "The setting." },
                    "value": {
                        "description": "\"default\", \"shuffle\" or {\"image\": \"<path in your home>\"}.",
                        "anyOf": [
                            { "type": "string", "enum": ["default", "shuffle"] },
                            { "type": "object", "properties": { "image": { "type": "string" } }, "required": ["image"] },
                        ],
                    },
                },
                "required": ["id", "value"],
            },
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::ToolRole;

    fn set(value: &Value) -> Result<Call> {
        parse("bot_settings_set", &json!({"id": "avatar", "value": value}))
    }

    #[test]
    fn the_values_are_read_and_others_refused() {
        assert_eq!(set(&json!("default")).unwrap(), Call::DefaultAvatar);
        assert_eq!(set(&json!("shuffle")).unwrap(), Call::Shuffle);
        assert_eq!(set(&json!({"image": " art/me.png "})).unwrap(), Call::Image("art/me.png".into()));
        assert_eq!(parse("bot_settings_get", &json!({})).unwrap(), Call::Get);
        for bad in [
            json!("other"),
            json!(1),
            json!({}),
            json!({"image": ""}),
            json!({"image": "/etc/passwd"}),
            json!({"image": "../secret.png"}),
            json!({"image": "a/../../b.png"}),
        ] {
            assert!(set(&bad).is_err(), "{bad}");
        }
        assert!(parse("bot_settings_set", &json!({"id": "mcp_allow", "value": "default"})).is_err());
        assert!(parse("bot_settings_set", &json!({"value": "default"})).is_err());
    }

    #[test]
    fn only_bots_have_the_tools() {
        for name in NAMES {
            assert!(ToolRole::Bot.tools().contains(&name));
            assert!(!ToolRole::Agent.tools().contains(&name) && !ToolRole::Worker.tools().contains(&name));
        }
    }

    #[test]
    fn the_tools_are_defined() {
        let names: Vec<_> = definitions().iter().map(|tool| tool["name"].as_str().unwrap().to_owned()).collect();
        assert_eq!(names, NAMES);
    }
}
