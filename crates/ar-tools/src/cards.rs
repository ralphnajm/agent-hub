//! `show_cards`, which shows tickets and pull requests in the conversation as
//! cards ([`ar_tasks::widgets`]). The chat draws a call's cards from its
//! input, kept with it in the transcript, so a card is stored nowhere else.
//! A bot's scripts don't have it ([`crate::keys::resolve`] refuses it to a
//! bot's key): they're in no conversation.

use ar_agents::transcript::{Tool, ToolStatus};
use ar_tasks::hosted_keys::HostedKeys;
use ar_tasks::widgets::{self, MOST_ACTIONS, WorkItems};
use serde_json::{Value, json};

use crate::{mcp, names};

/// The tool's name.
pub const TOOL: &str = "show_cards";

/// What the call answers once the cards show.
const SHOWN: &str = "The user sees the cards.";

/// Reads the cards of a call with `arguments`, which may name tickets and
/// pull requests by their hosts' `keys`; what the call answers.
///
/// # Errors
/// What can't be drawn, and why.
pub fn show(arguments: &Value, keys: &HostedKeys) -> Result<String, String> {
    widgets::work_items(arguments.clone(), keys).map(|_| SHOWN.to_owned())
}

/// The cards the call `tool` shows, or why they can't be drawn any more;
/// `None` for any other call, and for one that shows none.
pub fn of(tool: &Tool, keys: &HostedKeys) -> Option<Result<WorkItems, String>> {
    let shows = tool.server.as_deref() == Some(mcp::SERVER_NAME)
        && names::tool(tool.label()) == TOOL
        && tool.status == ToolStatus::Done;
    shows.then(|| {
        let input = serde_json::from_str(&tool.input).map_err(|err| format!("Not JSON: {err}"))?;
        widgets::work_items(input, keys)
    })
}

/// The text the cards of the call `tool` stand for, where they can't show.
pub fn text(tool: &Tool, keys: &HostedKeys) -> Option<String> {
    of(tool, keys).map(|cards| cards.map_or_else(|_| tool.input.clone(), |cards| cards.fallback_text(None)))
}

pub fn definition() -> Value {
    let text = |what: &str| json!({ "type": "string", "description": what });
    let actions = |what: String, field: &dyn Fn(&str) -> Value| {
        let mut does = field("open: a url, a thread, a ticket or a pull request; start, continue: a ticket's work.");
        does["enum"] = json!(["open", "start", "continue", "reply"]);
        json!({
            "type": "array",
            "description": what,
            "items": {
                "type": "object",
                "properties": {
                    "do": does,
                    "label": field("The button's words."),
                    "ticket": field("When it isn't the card's."),
                    "pull_request": field("When it isn't the card's."),
                    "url": field("For open."),
                    "thread": field("For open: its id."),
                    "message": field("For reply: what the user sends you by clicking it."),
                },
                "required": ["do"],
            },
        })
    };
    // Said once.
    let bare = |_: &str| json!({ "type": "string" });
    json!({
        "name": TOOL,
        "description": "Shows tickets and pull requests in this conversation as cards the user can open and act on. Use it when you'd list them, such as to say where work stands, rather than writing the list out; don't repeat in words what the cards say. Each card reads its title and status live, so give only what Agent Hub doesn't know: facts, a note, and what the user can do next.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": text("A heading over the cards."),
                "items": {
                    "type": "array",
                    "minItems": 1,
                    "description": "A card each: a ticket, a pull request or both, or else something with a title of its own.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "ticket": text("Its key, such as AH-154."),
                            "pull_request": text("Its key, such as PR-12. A ticket's own shows without it."),
                            "title": text("Only for a card with neither."),
                            "facts": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": text("What it is, such as Preview."),
                                        "value": text("Its value; a web address is a link."),
                                    },
                                    "required": ["label", "value"],
                                },
                            },
                            "note": text("A few words, such as not deployed."),
                            "actions": actions(format!("Buttons, {MOST_ACTIONS} at most, on its ticket or pull request. A click on the card opens that already."), &text),
                        },
                    },
                },
                "actions": actions("Buttons under the cards, such as a reply that starts them all.".to_owned(), &bare),
            },
            "required": ["items"],
        },
        // Showing changes nothing: an agent that reviews its calls lets it through.
        "annotations": { "readOnlyHint": true },
    })
}

#[cfg(test)]
mod tests {
    use ar_agents::ToolKind;

    use super::*;

    fn call(server: &str, label: &str, status: ToolStatus, input: &Value) -> Tool {
        Tool {
            id: String::new(),
            name: format!("mcp__{server}__{label}"),
            kind: ToolKind::Other,
            summary: String::new(),
            status,
            output: None,
            label: label.into(),
            server: Some(server.into()),
            input: input.to_string(),
            subagent: None,
            asked: None,
        }
    }

    #[test]
    fn a_calls_cards_are_those_of_a_block() {
        let keys = HostedKeys::default();
        let input = json!({
            "title": "Where things stand",
            // Some models send null for what they leave out.
            "items": [
                { "ticket": "AH-154", "pull_request": "PR-12", "facts": [{ "label": "Preview", "value": "https://a.example.com" }] },
                { "ticket": "AH-160", "facts": null, "note": null, "actions": [{ "do": "start", "label": null }] },
            ],
            "actions": [{ "do": "reply", "label": "Start the rest", "message": "Start AH-157" }],
        });
        assert_eq!(show(&input, &keys), Ok(SHOWN.to_owned()));
        let shown = call(mcp::SERVER_NAME, TOOL, ToolStatus::Done, &input);
        let mut block = input.clone();
        block["kind"] = json!(WorkItems::KIND);
        let widgets::Block::Widget(widgets::Widget::WorkItems(same)) = widgets::parse(&block.to_string(), &keys) else {
            panic!("not cards")
        };
        assert_eq!(of(&shown, &keys), Some(Ok(same)));
        assert!(text(&shown, &keys).unwrap().contains("- AH-154 · PR-12 · Preview: https://a.example.com"));

        // Not while it runs, nor when it failed, nor another server's.
        for other in [
            call(mcp::SERVER_NAME, TOOL, ToolStatus::Running, &input),
            call(mcp::SERVER_NAME, TOOL, ToolStatus::Failed, &input),
            call(mcp::SERVER_NAME, "task_get", ToolStatus::Done, &input),
            call("notes", TOOL, ToolStatus::Done, &input),
        ] {
            assert_eq!(of(&other, &keys), None);
        }
        // One whose ticket's host is gone shows as it was sent.
        let gone = json!({ "items": [{ "ticket": "WW-1" }] });
        let gone = call(mcp::SERVER_NAME, TOOL, ToolStatus::Done, &gone);
        assert!(of(&gone, &keys).unwrap().is_err());
        assert_eq!(text(&gone, &keys), Some(gone.input.clone()));
    }

    #[test]
    fn what_cant_be_drawn_is_refused_with_why() {
        for (wrong, why) in [
            (json!({}), "No items"),
            (json!({ "items": [{}] }), "Item 1: needs a ticket"),
            (json!({ "items": [{ "ticket": "154" }] }), "isn't a ticket Agent Hub has"),
            (json!({ "items": [{ "title": "x", "actions": [{ "do": "deploy" }] }] }), "deploy isn't an action"),
            (json!({ "items": "AH-1" }), "expected a sequence"),
        ] {
            let said = show(&wrong, &HostedKeys::default()).unwrap_err();
            assert!(said.contains(why), "{said}");
        }
    }
}
