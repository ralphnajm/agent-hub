//! What the user's "Always allow" rules cover. The rules are in the words of
//! the agent they were made with, and stay in use over ACP: a command prefix
//! (`git status *` from Claude Code, `git status` from Codex), a file or
//! folder (`//src/**`), a site (`domain:docs.rs`).

use std::path::{Component, Path, PathBuf};

use ar_agents::PermissionRequest;
use ar_agents::policy::AllowRule;
use serde_json::Value;

use crate::calls::{BASH, SHELL};

/// Whether `rest`, what follows a command's allowed start, could run another
/// command or write a file. The shell isn't parsed: one of these inside
/// quotes counts too, and the user is asked once too often.
fn does_more(rest: &str) -> bool {
    rest.contains([';', '&', '|', '\n', '\r', '`', '<', '>']) || rest.contains("$(")
}

/// Whether `rule` covers `request`.
pub fn covers(rule: &AllowRule, request: &PermissionRequest) -> bool {
    if rule.tool != request.tool {
        return false;
    }
    let Some(content) = &rule.content else { return true };
    let input: Value = serde_json::from_str(&request.input).unwrap_or_default();
    let field = |name: &str| input.get(name).and_then(Value::as_str).unwrap_or_default();
    if request.tool == BASH || request.tool == SHELL {
        let command = field("command").trim();
        let prefix = content.strip_suffix(" *").or_else(|| content.strip_suffix(":*"));
        // Codex's rules are always the start of a command.
        let prefix = prefix.or_else(|| (request.tool == SHELL).then_some(content.as_str()));
        return command == content
            || prefix.is_some_and(|prefix| {
                command == prefix
                    || command
                        .strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with(char::is_whitespace) && !does_more(rest))
            });
    }
    if let Some(domain) = content.strip_prefix("domain:") {
        let url = field("url");
        let host = url.split("://").nth(1).unwrap_or(url).split(['/', ':', '?']).next().unwrap_or_default();
        return host == domain || host.ends_with(&format!(".{domain}"));
    }
    let path = ["file_path", "notebook_path", "path"].into_iter().map(field).find(|path| !path.is_empty());
    let Some(path) = path else { return false };
    // One that goes up again can lead out of the folder allowed.
    if Path::new(path).components().any(|part| part == Component::ParentDir) {
        return false;
    }
    // Claude Code's absolute paths start with `//`.
    let pattern = content.strip_prefix('/').filter(|rest| rest.starts_with('/')).unwrap_or(content);
    match pattern.strip_suffix("/**") {
        Some(folder) => path.starts_with(&format!("{folder}/")),
        None => path == pattern,
    }
}

/// Whether `request` is only to read or write a file in one of `folders`, which are the agent's to use:
/// the thread's scratch pad, say.
pub fn in_own_folder(folders: &[PathBuf], request: &PermissionRequest) -> bool {
    matches!(request.tool.as_str(), "Read" | "Edit" | "Write")
        && folders.iter().any(|folder| {
            let content = Some(format!("/{}/**", folder.display()));
            covers(&AllowRule { tool: request.tool.clone(), content }, request)
        })
}

#[cfg(test)]
mod tests {
    use ar_agents::ToolKind;
    use serde_json::json;

    use super::*;

    #[test]
    fn rules_made_before_acp_cover_what_they_did() {
        let covered = |tool: &str, content: Option<&str>, input: Value| {
            let rule = AllowRule { tool: tool.into(), content: content.map(str::to_owned) };
            let request = PermissionRequest {
                id: "1".into(),
                tool_call_id: None,
                tool: tool.into(),
                kind: ToolKind::Other,
                summary: String::new(),
                input: input.to_string(),
                always: None,
                prompt: None,
            };
            covers(&rule, &request)
        };
        let command = |command: &str| json!({ "command": command });
        assert!(covered("Bash", Some("git status *"), command("git status -s")));
        assert!(covered("Bash", Some("git status:*"), command("git status")));
        assert!(!covered("Bash", Some("git status *"), command("git stash")));
        assert!(!covered("Bash", Some("git status"), command("git status -s")));
        assert!(covered("Shell", Some("cargo test"), command("cargo test -p x")));
        assert!(!covered("Shell", Some("cargo test"), command("cargo tests")));
        // The start allows its own arguments, not what else a shell is told after it.
        for more in [
            "; rm -rf x",
            " ; rm -rf x",
            " && rm x",
            " & rm x",
            " || rm x",
            " | sh",
            "\nrm x",
            " \n rm x",
            " `rm x`",
            " $(rm x)",
            " \"$(rm x)\"",
            " <(rm x)",
            " > file",
            " 2>file",
            " < file",
        ] {
            for (tool, rule) in [("Bash", "git status *"), ("Bash", "git status:*"), ("Shell", "git status")] {
                let line = format!("git status{more}");
                assert!(!covered(tool, Some(rule), command(&line)), "{tool} {rule}: {line:?}");
                // Allowed as a whole, it's what the user read.
                assert!(covered(tool, Some(&line), command(&line)), "{tool}: {line:?}");
            }
        }
        assert!(covered("Shell", Some("git status"), command("git status -s \"$HOME\"")));
        assert!(covered("Edit", Some("//src/**"), json!({"file_path": "/src/a.rs"})));
        assert!(!covered("Edit", Some("//src/**"), json!({"file_path": "/srcs/a.rs"})));
        assert!(!covered("Edit", Some("//src/**"), json!({"file_path": "/src/../etc/a.rs"})));
        assert!(covered("WebFetch", Some("domain:docs.rs"), json!({"url": "https://docs.rs/serde"})));
        assert!(!covered("WebFetch", Some("domain:docs.rs"), json!({"url": "https://notdocs.rs/"})));
        assert!(covered("mcp__mail__send", None, json!({})));
    }
}
