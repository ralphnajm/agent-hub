//! What a repo sets up for Agent Hub's own agent, from its files: the skills
//! the helper finds there and in the user's home (`skillFolders` in
//! `helper/src/instructions.ts`), read here as pi reads them, for the `/` menu
//! and the repo's settings.

use std::collections::HashSet;
use std::path::Path;

use ar_agents::config::{RepoConfig, skill, sorted_entries};
use ar_agents::{SlashCommand, Source};

/// Where the agents share their skills, in a repo and in the home folder.
const FOLDERS: [&str; 2] = [".agents/skills", ".claude/skills"];
/// How deep skills are looked for, so a link that loops ends.
const DEPTH: usize = 8;

pub fn repo_config(repo: &Path, home: &Path) -> RepoConfig {
    RepoConfig { commands: skills(repo, home), ..RepoConfig::default() }
}

/// The skills of a turn in `folder`: its repo's, then the user's in `home`.
/// The first of a name is the one used.
pub fn skills(folder: &Path, home: &Path) -> Vec<SlashCommand> {
    let repo = folder.ancestors().find(|at| at.join(".git").exists()).unwrap_or(folder);
    let mut found = Vec::new();
    for (root, source) in [(repo, Source::Project), (home, Source::User)] {
        for skills in FOLDERS {
            collect(&root.join(skills), source, 0, &mut found);
        }
    }
    let mut names = HashSet::new();
    found.retain(|skill| names.insert(skill.name.clone()));
    found
}

/// Adds the skills under `dir`. A folder with a `SKILL.md` is one skill; at
/// the top, a Markdown file with a description is one too. One without a
/// description is none: the model couldn't tell when to use it.
fn collect(dir: &Path, source: Source, depth: usize, found: &mut Vec<SlashCommand>) {
    let described = |file: &Path| skill(file, source).filter(|skill| !skill.description.is_empty());
    let own = dir.join("SKILL.md");
    if own.is_file() {
        found.extend(described(&own));
        return;
    }
    for path in sorted_entries(dir) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        if path.is_dir() {
            if depth < DEPTH {
                collect(&path, source, depth + 1, found);
            }
        } else if depth == 0 && path.extension().is_some_and(|extension| extension == "md") {
            found.extend(described(&path));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repos_skills_come_before_the_users_and_a_name_once() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, home) = (dir.path().join("repo"), dir.path().join("home"));
        let write = |path: std::path::PathBuf, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let described = |text: &str| format!("---\ndescription: {text}\n---\nDo it.\n");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        write(repo.join(".agents/skills/ship/SKILL.md"), &described("Ships it here"));
        write(repo.join(".claude/skills/lint/SKILL.md"), "---\nname: tidy\ndescription: Tidies\n---\n");
        write(repo.join(".claude/skills/silent/SKILL.md"), "Says nothing of itself.");
        write(home.join(".claude/skills/ship/SKILL.md"), &described("Ships it anywhere"));
        write(home.join(".claude/skills/synced/one/plan/SKILL.md"), &described("Plans it"));
        write(home.join(".claude/skills/ship/more/SKILL.md"), &described("Inside another"));
        write(home.join(".agents/skills/node_modules/x/SKILL.md"), &described("Not ours"));
        write(home.join(".agents/skills/README.md"), "No skill.");
        let found = skills(&repo.join("sub"), &home);
        let found: Vec<_> = found.iter().map(|s| (s.name.as_str(), s.description.as_str(), s.source)).collect();
        assert_eq!(
            found,
            [
                ("ship", "Ships it here", Source::Project),
                ("tidy", "Tidies", Source::Project),
                ("plan", "Plans it", Source::User)
            ]
        );
        assert_eq!(repo_config(&repo, &home).commands.len(), 3);
        assert_eq!(skills(&dir.path().join("none"), &dir.path().join("none")), []);
    }
}
