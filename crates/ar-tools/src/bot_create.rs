//! The `bot_create` tool, shared by every role and by bot scripts.

use ar_agents::AgentKind;
use serde_json::{Value, json};

pub const TOOL: &str = "bot_create";

#[derive(Debug, PartialEq, Eq)]
pub struct Call {
    pub name: String,
    pub instructions: String,
    pub agent: Option<AgentKind>,
    pub model: Option<String>,
}

/// Reads the request, leaving agent availability and model selection to the app.
///
/// # Errors
/// A missing name, an unknown agent or a field that isn't text.
pub fn parse(arguments: &Value) -> Result<Call, String> {
    // Some models send null for what they leave out.
    let given = |key| arguments.get(key).filter(|value| !value.is_null());
    let text = |key| given(key).map(|value| value.as_str().ok_or_else(|| format!("Give {key} as text."))).transpose();
    let name = text("name")?.map_or_default(str::trim);
    if name.is_empty() {
        return Err("A bot needs a name.".into());
    }
    let agent = text("agent")?
        .map(|id| {
            AgentKind::ALL
                .into_iter()
                .find(|kind| kind.id() == id.trim())
                .ok_or_else(|| format!("There is no agent {id:?}: name a model instead."))
        })
        .transpose()?;
    let model = text("model")?.map(str::trim);
    if model == Some("") {
        return Err("Give a model name or leave model out.".into());
    }
    Ok(Call {
        name: name.to_owned(),
        instructions: text("instructions")?.unwrap_or_default().to_owned(),
        agent,
        model: model.map(str::to_owned),
    })
}

pub fn definition() -> Value {
    json!({
        "name": TOOL,
        "description": "Makes a new bot with its own home and thread. It starts on the instructions if given, and the user is told who made it. Answers with the bot's id, name, agent, model, home and thread (the id for thread_send).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The bot's name." },
                "instructions": { "type": "string", "description": "Starting instructions, kept in its home and sent as its first message." },
                "model": { "type": "string", "description": "The model it runs on: a full id (claude-code/claude-opus-5-6) or a short name (opus, gpt-6.2-sol). Omit for the default model." },
                "agent": { "type": "string", "enum": ["claude", "codex", "hub"], "description": "In place of model: claude for Claude's default, codex for ChatGPT's newest Sol, hub for the default model." },
            },
            "required": ["name"],
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_name_with_or_without_options() {
        assert_eq!(
            parse(&json!({"name": " Trial ", "instructions": null, "agent": null, "model": null})),
            Ok(Call { name: "Trial".into(), instructions: String::new(), agent: None, model: None })
        );
        assert_eq!(
            parse(&json!({"name": "Trial", "instructions": "Read this.\n", "agent": "hub", "model": " gpt "})),
            Ok(Call {
                name: "Trial".into(),
                instructions: "Read this.\n".into(),
                agent: Some(AgentKind::Hub),
                model: Some("gpt".into()),
            })
        );
    }

    #[test]
    fn refuses_bad_arguments() {
        for (arguments, message) in [
            (json!({}), "A bot needs a name."),
            (json!({"name": " \n"}), "A bot needs a name."),
            (json!({"name": 42}), "Give name as text."),
            (json!({"name": "Trial", "agent": "other"}), "There is no agent \"other\": name a model instead."),
            (json!({"name": "Trial", "instructions": ["Watch."]}), "Give instructions as text."),
            (json!({"name": "Trial", "model": " "}), "Give a model name or leave model out."),
        ] {
            assert_eq!(parse(&arguments).unwrap_err(), message);
        }
    }
}
