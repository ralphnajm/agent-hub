//! What the pull request tools are called, and were: a call by another name than the app's own
//! is turned into the app's before anything looks at it (the role check included), so older
//! sessions, bots' scripts and saved transcripts keep working. Only the app's own names are listed.

use serde_json::Value;

/// Each pull request tool: the name read, and the one the app goes by.
const TOOLS: [(&str, &str); 7] = [
    ("pull_request_open", "request_review"),
    ("pull_request_list", "review_list"),
    ("pull_request_get", "review_get"),
    ("pull_request_comment", "review_comment"),
    ("pull_request_update", "review_update"),
    ("pull_request_review", "review_answer"),
    ("pull_request_add_reviewer", "review_add_reviewer"),
];
/// The argument naming a pull request: the one read, and the one the app goes by.
const ARGUMENT: (&str, &str) = ("pull_request", "review");

/// The app's name for the tool called `tool`.
pub fn tool(tool: &str) -> &str {
    TOOLS.iter().find(|(read, _)| *read == tool).map_or(tool, |(_, own)| own)
}

/// The call of `tool` with `arguments`, in the app's names. Another tool's arguments are left
/// alone: `task_create` has a `review` of its own.
pub fn call<'a>(name: &'a str, arguments: &Value) -> (&'a str, Value) {
    let name = tool(name);
    let mut arguments = arguments.clone();
    if TOOLS.iter().any(|(_, own)| *own == name)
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
        for (read, own) in TOOLS {
            let named = json!({"pull_request": "PR-3", "verdict": "approve"});
            let expected = json!({"review": "PR-3", "verdict": "approve"});
            assert_eq!(call(read, &named), (own, expected.clone()));
            assert_eq!(call(own, &expected), (own, expected));
        }
    }

    #[test]
    fn other_tools_keep_their_arguments() {
        let arguments = json!({"pull_request": "x", "review": "operator"});
        assert_eq!(call("task_create", &arguments), ("task_create", arguments.clone()));
    }
}
