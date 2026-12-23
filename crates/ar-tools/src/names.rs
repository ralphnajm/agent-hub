//! What the pull request tools were called: a call by an old name is turned into today's before
//! anything looks at it (the role check included), so older sessions, bots' scripts and saved
//! transcripts keep working. Only today's names are listed.

use serde_json::Value;

/// Each pull request tool: the name it had, and its name now.
const TOOLS: [(&str, &str); 7] = [
    ("request_review", "pull_request_open"),
    ("review_list", "pull_request_list"),
    ("review_get", "pull_request_get"),
    ("review_comment", "pull_request_comment"),
    ("review_update", "pull_request_update"),
    ("review_answer", "pull_request_review"),
    ("review_add_reviewer", "pull_request_add_reviewer"),
];
/// The argument naming a pull request: what it was, and what it is.
const ARGUMENT: (&str, &str) = ("review", "pull_request");

/// Today's name for the tool called `tool`.
pub fn tool(tool: &str) -> &str {
    TOOLS.iter().find(|(old, _)| *old == tool).map_or(tool, |(_, name)| name)
}

/// The call of `tool` with `arguments`, in today's names. Another tool's arguments are left
/// alone: `task_create` has a `review` of its own.
pub fn call<'a>(name: &'a str, arguments: &Value) -> (&'a str, Value) {
    let name = tool(name);
    let mut arguments = arguments.clone();
    if TOOLS.iter().any(|(_, current)| *current == name)
        && let Some(object) = arguments.as_object_mut()
        && !object.contains_key(ARGUMENT.1)
        && let Some(value) = object.remove(ARGUMENT.0)
    {
        object.insert(ARGUMENT.1.to_owned(), value);
    }
    (name, arguments)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_call_by_either_name_is_the_same_call() {
        for (old, name) in TOOLS {
            let before = json!({"review": "CR-3", "verdict": "approve"});
            let after = json!({"pull_request": "CR-3", "verdict": "approve"});
            assert_eq!(call(old, &before), (name, after.clone()));
            assert_eq!(call(name, &after), (name, after));
        }
    }

    #[test]
    fn other_tools_keep_their_arguments() {
        let arguments = json!({"pull_request": "x", "review": "operator"});
        assert_eq!(call("task_create", &arguments), ("task_create", arguments.clone()));
    }
}
