//! The agent's questions: a form (`elicitation/create`) with a field for
//! each answer, which the app shows as a [`Prompt`].

use agent_client_protocol_schema::IndexMap;
use agent_client_protocol_schema::v2::{
    ElicitationContentValue as Content, ElicitationPropertySchema as Schema, ElicitationSchema, EnumOption,
    MultiSelectItems,
};
use ar_agents::{Answer, Choice, Prompt, Question};

/// What a field with options has beside it on Claude Code: another, for an answer in one's own words.
const CUSTOM: &str = "_custom";

/// A form waiting for its answers: its fields, in the order of the questions shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Form(Vec<Field>);

#[derive(Debug, Clone, PartialEq)]
struct Field {
    key: String,
    takes: Takes,
    /// The value of each option, by the label shown.
    values: Vec<(String, String)>,
    /// The field that takes the user's own words.
    custom: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Takes {
    Text,
    Several,
    Integer,
    Number,
    Boolean,
}

/// What a field shows: its title, its description, its options with their values.
type Shown = (Option<String>, Option<String>, Takes, Vec<(Choice, String)>);

fn choices(options: &[EnumOption]) -> Vec<(Choice, String)> {
    let choice = |option: &EnumOption| {
        let description = option.description.clone().unwrap_or_default();
        (Choice { label: option.title.clone(), description }, option.value.clone())
    };
    options.iter().map(choice).collect()
}

fn plain(values: &[String]) -> Vec<(Choice, String)> {
    let choice = |value: &String| (Choice { label: value.clone(), description: String::new() }, value.clone());
    values.iter().map(choice).collect()
}

fn shown(schema: &Schema) -> Shown {
    match schema {
        Schema::String(text) => {
            let options = match (&text.one_of, &text.enum_values) {
                (Some(options), _) => choices(options),
                (None, Some(values)) => plain(values),
                (None, None) => Vec::new(),
            };
            (text.title.clone(), text.description.clone(), Takes::Text, options)
        }
        Schema::Array(several) => {
            let options = match &several.items {
                MultiSelectItems::Titled(items) => choices(&items.options),
                MultiSelectItems::String(items) => plain(&items.values),
                _ => Vec::new(),
            };
            (several.title.clone(), several.description.clone(), Takes::Several, options)
        }
        Schema::Boolean(boolean) => {
            let options = plain(&["Yes".to_owned(), "No".to_owned()]);
            (boolean.title.clone(), boolean.description.clone(), Takes::Boolean, options)
        }
        Schema::Integer(number) => (number.title.clone(), number.description.clone(), Takes::Integer, Vec::new()),
        Schema::Number(number) => (number.title.clone(), number.description.clone(), Takes::Number, Vec::new()),
        _ => (None, None, Takes::Text, Vec::new()),
    }
}

/// The form `schema` as questions, asked with `message`, and what reads their
/// answers back; no questions for a form without fields, which asks only
/// whether to go on.
pub fn read(message: &str, schema: &ElicitationSchema) -> (Option<Prompt>, Form) {
    let own_words = |key: &str| key.strip_suffix(CUSTOM).is_some_and(|field| schema.properties.contains_key(field));
    let asked: Vec<_> = schema.properties.iter().filter(|(key, _)| !own_words(key)).collect();
    let alone = asked.len() == 1;
    let (mut questions, mut fields) = (Vec::new(), Vec::new());
    for (key, property) in asked {
        let (title, description, takes, options) = shown(property);
        questions.push(Question {
            // Alone, it's asked by the message; among others, each says what it asks itself.
            question: if alone && !message.is_empty() {
                message.to_owned()
            } else {
                description.or_else(|| title.clone()).unwrap_or_else(|| key.clone())
            },
            header: title.unwrap_or_default(),
            options: options.iter().map(|(choice, _)| choice.clone()).collect(),
            multiple: takes == Takes::Several,
        });
        fields.push(Field {
            key: key.clone(),
            takes,
            values: options.into_iter().map(|(choice, value)| (choice.label, value)).collect(),
            custom: Some(format!("{key}{CUSTOM}")).filter(|custom| schema.properties.contains_key(custom)),
        });
    }
    ((!questions.is_empty()).then_some(Prompt::Questions { questions }), Form(fields))
}

impl Form {
    /// What the form is sent back with for `answers`, in the questions' order;
    /// a question without an answer has no value.
    pub fn content(&self, answers: &[Answer]) -> IndexMap<String, Content> {
        let mut content = IndexMap::new();
        for (field, answer) in self.0.iter().zip(answers) {
            let typed = answer.typed.trim();
            let value_of = |label: &String| {
                field.values.iter().find(|(known, _)| known == label).map_or_else(|| label.clone(), |(_, v)| v.clone())
            };
            let mut picked: Vec<String> = answer.picked.iter().map(value_of).collect();
            if !typed.is_empty() {
                match &field.custom {
                    Some(custom) => drop(content.insert(custom.clone(), Content::String(typed.to_owned()))),
                    None => picked.push(typed.to_owned()),
                }
            }
            let Some(first) = picked.first().cloned() else { continue };
            let value = match field.takes {
                Takes::Several => Content::StringArray(picked),
                Takes::Boolean => Content::Boolean(first.eq_ignore_ascii_case("yes")),
                Takes::Integer => first.parse().map_or(Content::String(first), Content::Integer),
                Takes::Number => first.parse().map_or(Content::String(first), Content::Number),
                Takes::Text => Content::String(first),
            };
            content.insert(field.key.clone(), value);
        }
        content
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_servers_form_takes_text_numbers_and_yes_or_no() {
        let schema: ElicitationSchema = serde_json::from_value(json!({"type": "object", "properties": {
            "name": {"type": "string", "title": "Name", "description": "Whose is it?"},
            "count": {"type": "integer"},
            "public": {"type": "boolean", "description": "Show it to everyone?"},
            "size": {"type": "string", "enum": ["s", "l"]},
        }}))
        .unwrap();
        let (prompt, form) = read("Some details", &schema);
        let Some(Prompt::Questions { questions }) = prompt else { panic!("no questions") };
        let asked: Vec<_> = questions.iter().map(|question| question.question.as_str()).collect();
        assert_eq!(asked, ["Whose is it?", "count", "Show it to everyone?", "size"]);
        let answers = [Answer::typed("Ada"), Answer::typed("3"), Answer::picked(["No"]), Answer::default()];
        let content = serde_json::to_value(form.content(&answers)).unwrap();
        assert_eq!(content, json!({"name": "Ada", "count": 3, "public": false}));
    }

    #[test]
    fn a_form_without_fields_only_asks_whether_to_go_on() {
        let schema = serde_json::from_value(json!({"type": "object", "properties": {}})).unwrap();
        assert_eq!(read("Go on?", &schema).0, None);
    }
}
