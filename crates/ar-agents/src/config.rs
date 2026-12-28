//! How a repo sets up its agent, as the agent's files on disk say:
//! what [`crate::Adapter::repo_config`] reads, read-only, for a repo's
//! settings view and to fill in what a session doesn't say. Not its MCP
//! servers: those are the app's own to keep ([`crate::mcp`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Capabilities, SlashCommand, Source, Subagent};

/// A repo's agent setup, from the user's, the repo's and the user's
/// private repo files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoConfig {
    pub hooks: Vec<Hook>,
    pub permissions: Vec<PermissionRule>,
    /// How tool calls are approved unless a rule says otherwise, as the
    /// agent names the mode (such as `acceptEdits`).
    pub default_mode: Option<(String, Scope)>,
    /// The names of the environment variables the agent gets (never their values).
    pub env: Vec<(String, Scope)>,
    /// The model the settings choose, if they do.
    pub model: Option<(String, Scope)>,
    /// Commands and skills, from their files.
    pub commands: Vec<SlashCommand>,
    pub subagents: Vec<Subagent>,
}

/// Which file a setting comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// The user's, for every repo.
    User,
    /// The repo's, shared with everyone who works on it.
    Project,
    /// The user's own for this repo, not shared.
    Local,
}

/// A command the agent runs at a point of its work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hook {
    /// When it runs, as the agent names it (such as `PreToolUse`).
    pub event: String,
    /// Which tools it runs for, when it's about tools; `None` for all.
    pub matcher: Option<String>,
    pub command: String,
    pub scope: Scope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRule {
    pub decision: Decision,
    /// The rule, in the agent's terms (such as `Bash(cargo test:*)`).
    pub rule: String,
    pub scope: Scope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Capabilities {
    /// Fills in where the subagents and commands a session named come
    /// from, when it didn't say, from the repo's `config`. What no file
    /// defines is the agent's own, except a plugin's (`plugin:name`).
    pub fn fill_sources(&mut self, config: &RepoConfig) {
        for subagent in &mut self.subagents {
            if subagent.source == Source::Unknown {
                subagent.source = config
                    .subagents
                    .iter()
                    .find(|defined| defined.name == subagent.name)
                    .map_or_else(|| unfiled(&subagent.name), |defined| defined.source);
            }
        }
        for command in &mut self.commands {
            if command.source == Source::Unknown {
                command.source = config
                    .commands
                    .iter()
                    .find(|defined| defined.name == command.name)
                    .map_or_else(|| unfiled(&command.name), |defined| defined.source);
            }
        }
    }
}

/// Where something no file defines comes from.
fn unfiled(name: &str) -> Source {
    if name.contains(':') { Source::Plugin } else { Source::Builtin }
}

/// The skill `file` (a `SKILL.md`) describes, named after its folder when it
/// doesn't say; `None` when it can't be read.
pub fn skill(file: &Path, source: Source) -> Option<SlashCommand> {
    let front = front_matter(&std::fs::read_to_string(file).ok()?);
    let folder = file.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy().into_owned();
    Some(SlashCommand {
        name: front.get("name").filter(|name| !name.is_empty()).unwrap_or(folder),
        description: front.get("description").unwrap_or_default(),
        argument_hint: None,
        skill: true,
        source,
    })
}

/// What's in `dir`, in order of its name.
pub fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).collect();
    entries.sort();
    entries
}

/// The `key: value` lines of a Markdown file's front matter, with folded
/// (`>`) and literal (`|`) values joined into one line.
pub struct FrontMatter(Vec<(String, String)>);

impl FrontMatter {
    pub fn get(&self, key: &str) -> Option<String> {
        self.0.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone())
    }
}

/// The front matter `text` starts with, empty without one.
pub fn front_matter(text: &str) -> FrontMatter {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return FrontMatter(fields);
    }
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        // An indented line continues the value before it.
        if line.starts_with([' ', '\t']) {
            if let Some((_, value)) = fields.last_mut() {
                if !value.is_empty() {
                    value.push(' ');
                }
                value.push_str(line.trim());
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        let value = if matches!(value, ">" | "|" | ">-" | "|-") { "" } else { value };
        let unquoted = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|value| value.strip_suffix('\'')))
            .unwrap_or(value);
        fields.push((key.trim().to_owned(), unquoted.to_owned()));
    }
    FrontMatter(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_the_session_left_out_come_from_the_files() {
        let unknown = |name: &str| Subagent { name: name.into(), description: String::new(), source: Source::Unknown };
        let mut capabilities = Capabilities {
            subagents: vec![unknown("reviewer"), unknown("Explore"), unknown("tools:helper")],
            ..Capabilities::default()
        };
        let config = RepoConfig {
            subagents: vec![Subagent {
                name: "reviewer".into(),
                description: "Reviews".into(),
                source: Source::Project,
            }],
            ..RepoConfig::default()
        };
        capabilities.fill_sources(&config);
        let sources: Vec<Source> = capabilities.subagents.iter().map(|subagent| subagent.source).collect();
        assert_eq!(sources, [Source::Project, Source::Builtin, Source::Plugin]);
    }
}
