//! MCP tools for a repo's checks file (`.agent-hub/checks.json`): read it, and write it validated
//! against its schema, so an agent can set a repo up ("convert this repo's GitHub workflows into
//! the checks file"). Both work on the repository of the checkout the caller works in, so what's
//! written lands on the caller's own branch, to be committed with its work.

use std::path::Path;

use ar_repo::checks::{self, ChecksFile};
use ar_repo::git::Repo;
use serde_json::{Value, json};

pub const NAMES: &[&str] = &["repo_checks_get", "repo_checks_set"];

/// The checks file of the repository `folder` is in, as the tool answers.
pub fn get(folder: &Path) -> Result<String, String> {
    let repo = Repo::discover(folder).map_err(|err| format!("Not in a git repository: {err:#}"))?;
    let (file, problems) = match checks::read(&repo.root) {
        Ok(file) => (file, Vec::new()),
        Err(problems) => (None, problems),
    };
    let answer = json!({
        "path": repo.root.join(checks::FILE).display().to_string(),
        "exists": file.is_some() || !problems.is_empty(),
        "file": file,
        "problems": problems,
        "schema": checks::schema(),
        "note": "A pull request runs the file as it is on its base branch's tip, so a change takes effect once the branch that changes it has merged.",
    });
    serde_json::to_string_pretty(&answer).map_err(|err| err.to_string())
}

/// Writes the checks file of the repository `folder` is in from `arguments` (`gate`, `checks`).
pub fn set(folder: &Path, arguments: &Value) -> Result<String, String> {
    let repo = Repo::discover(folder).map_err(|err| format!("Not in a git repository: {err:#}"))?;
    let mut file = json!({"version": checks::VERSION});
    for key in ["gate", "checks"] {
        if let Some(value) = arguments.get(key) {
            file[key] = value.clone();
        }
    }
    if let Some(other) =
        arguments.as_object().and_then(|map| map.keys().find(|key| !["gate", "checks"].contains(&key.as_str())))
    {
        return Err(format!("Unknown argument {other}: give gate and checks"));
    }
    let file: ChecksFile = checks::parse(&file.to_string())
        .map_err(|problems| format!("The checks file is invalid, nothing was written:\n- {}", problems.join("\n- ")))?;
    checks::write(&repo.root, &file).map_err(|err| format!("Couldn't write the checks file: {err:#}"))?;
    Ok(format!(
        "Wrote {} ({} checks). It's in your checkout: commit it with your work. Pull requests run the file as it is on \
         their base branch, so it takes effect once the branch that has it has merged.",
        repo.root.join(checks::FILE).display(),
        file.checks.len()
    ))
}

const FORMAT: &str = r#"The checks file is JSON: {"version": 1, "gate": {"fetch_base": true, "require_rebased": true}, "checks": [ ... ]}.
`gate` (both default true): a merge waits for the base branch to have been fetched just now (fetch_base) and for the branch to have all the base's newest commits (require_rebased). Each check has `name` (unique, at most 60 characters), `command` (run by the shell in a plain copy of the pull request's head, without .git; it passes when it exits 0), and optionally `paths` (globs ** * ? of changed files; a leading ! excludes; with none the check always runs, otherwise it's skipped when the pull request changes no file one matches, as a workflow's path filters do), `dir` (relative to the repository's top, no ..), `env` (strings; the file is committed, so no secrets), `timeout_minutes` (1 to 240, default 15) and `required` (default true: a merge waits for it to pass). Checks run one at a time per repository, when a pull request is opened and again for each new head, an approval is refused until every required check passed on the pull request's current head, and a merge (the Merge button, an agent's merge) also until the base was fetched and the branch is rebased on it; the operator can merge anyway, which the pull request records.
Example: {"version": 1, "checks": [{"name": "rust tests", "command": "cargo test --workspace", "paths": ["crates/**", "src/**", "Cargo.*"], "timeout_minutes": 30}, {"name": "docs", "command": "make docs-check", "paths": ["docs/**"], "required": false}]}"#;

/// The tools' definitions, as the tool server lists them.
pub fn definitions() -> Vec<Value> {
    let get_description = format!(
        "Reads the repository's checks file (.agent-hub/checks.json in the checkout you work in): the checks a pull request's work must pass before it merges. Answers its path, whether it exists, the parsed file, any problems with it, and its JSON schema.\n{FORMAT}"
    );
    let set_description = format!(
        "Writes the repository's checks file in the checkout you work in, validated against its schema (every problem is reported with where, and nothing is written when there are any). Give the whole `checks` list (and `gate` if you change it): it replaces the file's. Commit the file with your work; pull requests read it from the base branch, so it takes effect once the branch that has it has merged. To set a repo up from its GitHub workflows: read .github/workflows/*.yml, make one check per job (or per `run:` step worth its own result) with `command` set to its commands joined by && (steps that only set up the toolchain or cache are left out), map `on.pull_request.paths` (and paths-ignore as !globs) to `paths`, `env:` to `env`, `timeout-minutes` to `timeout_minutes`, and read the repo's rules (CONTRIBUTING, branch protection) for what's required; .github is never edited.\n{FORMAT}"
    );
    vec![
        json!({
            "name": "repo_checks_get",
            "description": get_description,
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true},
        }),
        json!({
            "name": "repo_checks_set",
            "description": set_description,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "gate": {"type": "object", "description": "{fetch_base, require_rebased}, both booleans defaulting to true."},
                    "checks": {"type": "array", "description": "Every check: {name, command, paths?, dir?, env?, timeout_minutes?, required?}.", "items": {"type": "object"}},
                },
                "required": ["checks"],
            },
            "annotations": {"readOnlyHint": false},
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git").args(["init", "-q"]).arg(dir.path()).status().unwrap();
        assert!(status.success());
        dir
    }

    #[test]
    fn set_writes_a_valid_file_and_get_reads_it_back() {
        let dir = repo();
        let said =
            set(dir.path(), &json!({"checks": [{"name": "t", "command": "make test", "paths": ["src/**"]}]})).unwrap();
        assert!(said.contains("1 checks"), "{said}");
        let answer: Value = serde_json::from_str(&get(dir.path()).unwrap()).unwrap();
        assert_eq!(answer["exists"], true);
        assert_eq!(answer["file"]["checks"][0]["name"], "t");
        assert_eq!(answer["file"]["gate"]["fetch_base"], true);
        assert!(answer["schema"]["properties"]["checks"].is_object());
    }

    #[test]
    fn an_invalid_file_is_refused_with_every_problem_and_nothing_is_written() {
        let dir = repo();
        let refused = set(
            dir.path(),
            &json!({"checks": [{"name": "a", "command": ""}, {"name": "a", "command": "x", "dir": "/abs"}]}),
        )
        .unwrap_err();
        assert!(refused.contains("checks[0].command"), "{refused}");
        assert!(refused.contains("checks[1].name"), "{refused}");
        assert!(refused.contains("checks[1].dir"), "{refused}");
        let answer: Value = serde_json::from_str(&get(dir.path()).unwrap()).unwrap();
        assert_eq!(answer["exists"], false);
        assert!(set(dir.path(), &json!({"checks": [], "extra": 1})).is_err());
    }

    #[test]
    fn get_reports_the_problems_of_a_file_written_by_hand() {
        let dir = repo();
        std::fs::create_dir_all(dir.path().join(".agent-hub")).unwrap();
        std::fs::write(dir.path().join(checks::FILE), r#"{"version": 3}"#).unwrap();
        let answer: Value = serde_json::from_str(&get(dir.path()).unwrap()).unwrap();
        assert_eq!(answer["exists"], true);
        assert!(answer["problems"][0].as_str().unwrap().contains("version"));
    }

    #[test]
    fn the_descriptions_explain_the_format_with_an_example() {
        for definition in definitions() {
            let description = definition["description"].as_str().unwrap();
            assert!(description.contains("\"paths\"") && description.contains("Example:"), "{definition}");
        }
    }
}
