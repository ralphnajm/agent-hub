//! `ask_user`, the question tool for the agents that have none of their own
//! (`ar_agents::Adapter::asks_questions`).
//!
//! It answers at once, and the user's answer comes as a message: no agent
//! waits for as long as a user takes. Codex 0.180.0 hands a call that's still
//! open back to its model after 30 seconds, and fails it after 300.

use std::fmt::Write as _;

use anyhow::{Context as _, Result, bail};
use ar_agents::prompts::{ANSWERED, SKIPPED};
use ar_agents::transcript::Asked;
use ar_agents::{ASK_USER, Choice, PermissionRequest, Prompt, Question, ToolKind};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tasks::ToolRole;

/// The tool's name.
pub const TOOL: &str = "ask_user";
/// The most questions a call asks, and options a question has.
const MOST_QUESTIONS: usize = 4;
const MOST_OPTIONS: usize = 4;

/// What the call answers once the questions are asked.
pub const ASKED: &str = "Asked. Nothing waits for the answer here: end your turn now. The answer comes to you as a \
     message, which may take hours. If the user writes something else instead, that takes its place.";

/// What an agent that can write to the user's inbox is told besides: that's for when they aren't there.
const AWAY: &str = " If the user has likely left, see inbox_send.";

pub fn definition(role: ToolRole) -> Value {
    let away = if role == ToolRole::Agent { AWAY } else { "" };
    let description = format!(
        "Asks the user up to 4 questions, each with options to pick from. The user can always answer in \
            their own words too, so don't add an option for that. Use it for a decision that's theirs and that you \
            can't settle from the request, the code or sensible defaults, and to have an approach approved before you \
            build it when they asked for that. It doesn't wait: end your turn once you've asked, and the answer comes \
            to you as a message. Ask everything you need to know in one call.{away}"
    );
    json!({
        "name": TOOL,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MOST_QUESTIONS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": { "type": "string", "description": "The whole question; it stands on its own." },
                            "header": { "type": "string", "description": "A word or two naming it, such as Library." },
                            "options": {
                                "type": "array",
                                "minItems": 2,
                                "maxItems": MOST_OPTIONS,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": { "type": "string", "description": "A few words." },
                                        "description": { "type": "string", "description": "What picking it means." },
                                    },
                                    "required": ["label"],
                                },
                            },
                            "multiple": { "type": "boolean", "description": "Whether several can be picked." },
                        },
                        "required": ["question", "options"],
                    },
                },
            },
            "required": ["questions"],
        },
        // Asking changes nothing: an agent that reviews its calls lets it through.
        "annotations": { "readOnlyHint": true },
    })
}

/// A call's arguments, as an agent may send them.
#[derive(Deserialize)]
struct Call {
    questions: Vec<AskedQuestion>,
}

#[derive(Deserialize)]
struct AskedQuestion {
    question: String,
    #[serde(default)]
    header: Option<String>,
    options: Vec<AskedOption>,
    #[serde(default)]
    multiple: Option<bool>,
}

#[derive(Deserialize)]
struct AskedOption {
    label: String,
    #[serde(default)]
    description: Option<String>,
}

/// Reads the questions of a call with `arguments`.
///
/// # Errors
/// When there are none or too many, or one can't be answered as it is.
pub fn parse(arguments: &Value) -> Result<Vec<Question>> {
    let call = Call::deserialize(arguments)
        .context("questions is a list, each with a question and its options (each with a label)")?;
    if call.questions.is_empty() || call.questions.len() > MOST_QUESTIONS {
        bail!("Ask 1 to {MOST_QUESTIONS} questions in a call");
    }
    let trimmed = |text: Option<String>| text.map_or_default(|text| text.trim().to_owned());
    let read = |asked: AskedQuestion| {
        let question = asked.question.trim().to_owned();
        if question.is_empty() {
            bail!("A question has no words");
        }
        if !(2..=MOST_OPTIONS).contains(&asked.options.len()) {
            bail!("\"{question}\" needs 2 to {MOST_OPTIONS} options");
        }
        let mut options: Vec<Choice> = Vec::new();
        for option in asked.options {
            let label = option.label.trim().to_owned();
            if label.is_empty() || options.iter().any(|other| other.label.eq_ignore_ascii_case(&label)) {
                bail!("\"{question}\" needs options with a label each, all different");
            }
            options.push(Choice { label, description: trimmed(option.description) });
        }
        Ok(Question { question, header: trimmed(asked.header), options, multiple: asked.multiple.unwrap_or(false) })
    };
    call.questions.into_iter().map(read).collect()
}

/// `questions` as the request `id` of the agent that asks them.
pub fn request(id: String, questions: Vec<Question>) -> PermissionRequest {
    PermissionRequest {
        id,
        tool_call_id: None,
        tool: ASK_USER.to_owned(),
        kind: ToolKind::Other,
        summary: questions.first().map_or_default(|first| first.question.clone()),
        input: "{}".to_owned(),
        always: None,
        prompt: Some(Prompt::Questions { questions }),
    }
}

/// The message that brings the agent what was decided on its questions: each
/// with the options picked and the answer typed, as given.
pub fn answer(asked: &Asked) -> String {
    let mut text = if asked.answers.is_some() { ANSWERED } else { SKIPPED }.to_owned();
    for (at, question) in asked.questions.iter().enumerate() {
        let _ = write!(text, "\n- {}", question.question);
        let Some(answer) = asked.answers.as_ref().and_then(|answers| answers.get(at)) else { continue };
        if !answer.picked.is_empty() {
            let _ = write!(text, "\n  Picked: {}", answer.picked.join("; "));
        }
        let typed = answer.typed.trim();
        if !typed.is_empty() {
            let _ = write!(text, "\n  In their own words: {}", typed.replace('\n', "\n  "));
        }
    }
    text.push_str(if asked.answers.is_some() {
        "\n\nCarry on with that."
    } else {
        "\n\nDon't ask them again. Carry on with what you think is best, or say what you can't do without an answer."
    });
    text
}

#[cfg(test)]
mod tests {
    use ar_agents::Answer;
    use ar_agents::prompts::is_answer;

    use super::*;

    fn questions() -> Value {
        json!({ "questions": [
            { "question": " Which colour? ", "header": "Colour", "options": [{ "label": "Red" }, { "label": "Blue", "description": "As now" }] },
            { "question": "Which platforms?", "options": [{ "label": "Linux" }, { "label": "macOS", "description": null }], "multiple": true },
        ] })
    }

    #[test]
    fn an_agent_that_works_for_a_bot_isnt_pointed_to_the_inbox() {
        let says = |role| definition(role)["description"].as_str().unwrap().contains("inbox_send");
        assert!(says(ToolRole::Agent) && !says(ToolRole::Worker) && !says(ToolRole::Bot));
    }

    #[test]
    fn reads_the_questions_and_refuses_what_cant_be_answered() {
        let read = parse(&questions()).unwrap();
        assert_eq!((read[0].question.as_str(), read[0].multiple, read[1].multiple), ("Which colour?", false, true));
        assert_eq!(read[0].options[1], Choice { label: "Blue".into(), description: "As now".into() });
        assert!(request("a".into(), read).is_posted());

        let one = |options: Value| json!({ "questions": [{ "question": "Which?", "options": options }] });
        let five = vec![json!({ "question": "Which?", "options": [{ "label": "a" }, { "label": "b" }] }); 5];
        for (wrong, why) in [
            (json!({}), "questions is a list"),
            (json!({ "questions": [] }), "Ask 1 to 4"),
            (json!({ "questions": five }), "Ask 1 to 4"),
            (one(json!([{ "label": "a" }])), "needs 2 to 4 options"),
            (one(json!([{ "label": "a" }, { "label": "A " }])), "all different"),
            (one(json!([{ "label": "a" }, { "label": " " }])), "a label each"),
        ] {
            let said = parse(&wrong).unwrap_err().to_string();
            assert!(said.contains(why), "{said}");
        }
    }

    #[test]
    fn the_answer_says_what_was_picked_and_typed_or_that_it_was_skipped() {
        let questions = parse(&questions()).unwrap();
        let answers = vec![
            Answer::picked(["Blue"]),
            Answer { picked: vec!["Linux".into(), "macOS".into()], typed: "and FreeBSD".into() },
        ];
        let answered = answer(&Asked { questions: questions.clone(), answers: Some(answers) });
        assert_eq!(
            answered,
            "Your questions were answered:\n- Which colour?\n  Picked: Blue\n- Which platforms?\n  Picked: Linux; \
             macOS\n  In their own words: and FreeBSD\n\nCarry on with that."
        );
        let skipped = answer(&Asked { questions, answers: None });
        assert!(skipped.starts_with("Your questions were skipped, without an answer:\n- Which colour?\n- Which"));
        assert!(is_answer(&answered) && is_answer(&skipped) && !is_answer("Your background command p1 ended"));
    }
}
