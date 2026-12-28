//! A repository's checks file: the checks a review's work must pass before
//! it merges (`.agent-hub/checks.json`, committed in the repository so it's
//! shared), the gate options, validation and the path filters.
//!
//! The file is read from the base branch's tip, never from the branch under
//! review, so a branch can't weaken its own gate: a change to the file is
//! enforced once it lands.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};

use crate::git::Repo;

/// Where the file is, from the repository's top folder.
pub const FILE: &str = ".agent-hub/checks.json";
/// The format's version.
pub const VERSION: u32 = 1;
/// How long a check may run when it says nothing (minutes).
pub const DEFAULT_TIMEOUT_MINUTES: u32 = 15;
/// The longest a check may be given (minutes).
pub const MAX_TIMEOUT_MINUTES: u32 = 240;
/// The longest a check's name is.
pub const MAX_NAME: usize = 60;

const fn yes() -> bool {
    true
}

/// The whole file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChecksFile {
    /// Always [`VERSION`].
    pub version: u32,
    #[serde(default)]
    pub gate: Gate,
    #[serde(default)]
    pub checks: Vec<Check>,
}

impl Default for ChecksFile {
    fn default() -> Self {
        Self { version: VERSION, gate: Gate::default(), checks: Vec::new() }
    }
}

/// What a merge also waits on, beside the checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    /// The base branch was fetched just now.
    #[serde(default = "yes")]
    pub fetch_base: bool,
    /// The branch has the base's newest commits (it's rebased on it).
    #[serde(default = "yes")]
    pub require_rebased: bool,
}

impl Default for Gate {
    fn default() -> Self {
        Self { fetch_base: true, require_rebased: true }
    }
}

/// One check: a command run in a copy of the work under review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// Names it in the review; unique within the file.
    pub name: String,
    /// The shell command; it passes when it exits with 0.
    pub command: String,
    /// Globs (`**`, `*`, `?`; a leading `!` excludes) of the files that make it
    /// run: with none, it always runs; with some, only when the review changes
    /// a file one matches, as a workflow's path filters do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// The folder it runs in, relative to the repository's top folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// Set for it, over the app's environment. The file is committed: no secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Stopped, and failed, after this many minutes ([`DEFAULT_TIMEOUT_MINUTES`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<u32>,
    /// Whether a merge waits for it to pass (default yes).
    #[serde(default = "yes")]
    pub required: bool,
}

impl Check {
    pub fn timeout_minutes(&self) -> u32 {
        self.timeout_minutes.unwrap_or(DEFAULT_TIMEOUT_MINUTES)
    }

    /// Whether it runs for a review that changes `changed` (paths from the top folder).
    pub fn applies(&self, changed: &[String]) -> bool {
        if self.paths.is_empty() {
            return true;
        }
        let Ok(filter) = PathFilter::new(&self.paths) else { return true };
        changed.iter().any(|path| filter.matches(path))
    }
}

/// A check's path globs, compiled.
struct PathFilter {
    include: Vec<GlobMatcher>,
    exclude: Vec<GlobMatcher>,
}

fn glob(pattern: &str) -> Result<GlobMatcher, globset::Error> {
    Ok(GlobBuilder::new(pattern).literal_separator(true).build()?.compile_matcher())
}

impl PathFilter {
    fn new(patterns: &[String]) -> Result<Self, globset::Error> {
        let (mut include, mut exclude) = (Vec::new(), Vec::new());
        for pattern in patterns {
            match pattern.strip_prefix('!') {
                Some(excluded) => exclude.push(glob(excluded.trim_start_matches("./"))?),
                None => include.push(glob(pattern.trim_start_matches("./"))?),
            }
        }
        Ok(Self { include, exclude })
    }

    /// A file counts when it matches an include (every file does with only excludes) and no exclude.
    fn matches(&self, path: &str) -> bool {
        (self.include.is_empty() || self.include.iter().any(|glob| glob.is_match(path)))
            && !self.exclude.iter().any(|glob| glob.is_match(path))
    }
}

impl ChecksFile {
    /// Every way the file breaks the rules, each with where (`checks[2].dir: …`); none when it's valid.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.version != VERSION {
            problems.push(format!("version: must be {VERSION}, not {}", self.version));
        }
        let mut seen = BTreeSet::new();
        for (n, check) in self.checks.iter().enumerate() {
            let at = format!("checks[{n}]");
            let name = check.name.trim();
            if name.is_empty() {
                problems.push(format!("{at}.name: can't be empty"));
            } else if name.chars().count() > MAX_NAME {
                problems.push(format!("{at}.name: at most {MAX_NAME} characters"));
            } else if !seen.insert(name.to_lowercase()) {
                problems.push(format!("{at}.name: {name:?} is used by another check"));
            }
            if check.command.trim().is_empty() {
                problems.push(format!("{at}.command: can't be empty"));
            }
            for (i, pattern) in check.paths.iter().enumerate() {
                let body = pattern.strip_prefix('!').unwrap_or(pattern);
                if body.trim().is_empty() {
                    problems.push(format!("{at}.paths[{i}]: can't be empty"));
                } else if let Err(err) = glob(body) {
                    problems.push(format!("{at}.paths[{i}]: {}", err.kind()));
                }
            }
            if let Some(dir) = &check.dir
                && let Some(why) = dir_problem(dir)
            {
                problems.push(format!("{at}.dir: {why}"));
            }
            for key in check.env.keys() {
                if key.is_empty() || key.contains('=') || key.contains('\0') {
                    problems.push(format!("{at}.env: {key:?} isn't a variable name"));
                }
            }
            if let Some(minutes) = check.timeout_minutes
                && !(1..=MAX_TIMEOUT_MINUTES).contains(&minutes)
            {
                problems.push(format!("{at}.timeout_minutes: from 1 to {MAX_TIMEOUT_MINUTES}, not {minutes}"));
            }
        }
        problems
    }

    /// The checks that merging waits for.
    pub fn required(&self) -> impl Iterator<Item = &Check> {
        self.checks.iter().filter(|check| check.required)
    }

    /// The file as it's written: indented JSON and a final newline.
    pub fn to_text(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }
}

/// Why `dir` isn't a folder inside the repository, when it isn't.
fn dir_problem(dir: &str) -> Option<&'static str> {
    let path = Path::new(dir);
    if dir.trim().is_empty() {
        return Some("can't be empty (leave it out for the top folder)");
    }
    if path.is_absolute() || dir.starts_with('/') || dir.starts_with('\\') {
        return Some("must be relative to the repository's top folder");
    }
    if path.components().any(|part| matches!(part, Component::ParentDir | Component::Prefix(_))) {
        return Some("can't leave the repository (no `..`)");
    }
    None
}

/// Reads `text` as a checks file: the file, or every problem with it.
pub fn parse(text: &str) -> Result<ChecksFile, Vec<String>> {
    let file: ChecksFile = serde_json::from_str(text).map_err(|err| vec![format!("not a valid checks file: {err}")])?;
    let problems = file.problems();
    if problems.is_empty() { Ok(file) } else { Err(problems) }
}

/// The JSON Schema of the file, for tools and documentation.
pub fn schema() -> serde_json::Value {
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Agent Hub checks file (.agent-hub/checks.json)",
        "type": "object",
        "additionalProperties": false,
        "required": ["version"],
        "properties": {
            "version": {"const": VERSION},
            "gate": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "fetch_base": {"type": "boolean", "default": true,
                        "description": "A merge waits for the base branch to have been fetched just now."},
                    "require_rebased": {"type": "boolean", "default": true,
                        "description": "A merge waits for the branch to have the base's newest commits."}
                }
            },
            "checks": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "command"],
                    "properties": {
                        "name": {"type": "string", "minLength": 1, "maxLength": MAX_NAME,
                            "description": "Unique within the file."},
                        "command": {"type": "string", "minLength": 1,
                            "description": "Run by the shell in the check's folder; passes on exit code 0."},
                        "paths": {"type": "array", "items": {"type": "string"},
                            "description": "Globs (**, *, ?) of changed files that make it run; a leading ! excludes. None: always runs."},
                        "dir": {"type": "string",
                            "description": "Relative to the repository's top folder, no `..`. Default: the top folder."},
                        "env": {"type": "object", "additionalProperties": {"type": "string"},
                            "description": "Environment variables for the command. The file is committed: no secrets."},
                        "timeout_minutes": {"type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_MINUTES,
                            "default": DEFAULT_TIMEOUT_MINUTES},
                        "required": {"type": "boolean", "default": true,
                            "description": "Whether a merge waits for it to pass."}
                    }
                }
            }
        }
    })
}

/// The file at `rev` (a branch or commit) of `repo`: none when it isn't there,
/// the problems when it's there and invalid.
pub fn at_rev(repo: &Repo, rev: &str) -> Result<Option<ChecksFile>, Vec<String>> {
    match repo.commit_text(rev, FILE) {
        Ok(Some(text)) => parse(&text).map(Some),
        Ok(None) => Ok(None),
        Err(err) => Err(vec![format!("couldn't read {FILE} at {rev}: {err:#}")]),
    }
}

/// The file in the folder `root`'s working tree: none when it isn't there.
pub fn read(root: &Path) -> Result<Option<ChecksFile>, Vec<String>> {
    match std::fs::read_to_string(root.join(FILE)) {
        Ok(text) => parse(&text).map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(vec![format!("couldn't read {FILE}: {err}")]),
    }
}

/// Writes `file` (validated first) as `root`'s checks file, all of it or nothing.
pub fn write(root: &Path, file: &ChecksFile) -> Result<()> {
    let problems = file.problems();
    if !problems.is_empty() {
        bail!("{}", problems.join("; "));
    }
    let path = root.join(FILE);
    std::fs::create_dir_all(path.parent().context("The file has a folder")?)?;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, file.to_text())?;
    std::fs::rename(&temporary, &path)?;
    Ok(())
}

impl Repo {
    /// The remote the local branch `branch` is fetched from: its upstream's,
    /// or `origin`, or none without remotes.
    pub fn remote_of(&self, branch: &str) -> Option<String> {
        let configured = self
            .command()
            .args(["config", "--get", &format!("branch.{branch}.remote")])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|remote| !remote.is_empty() && remote != ".");
        if configured.is_some() {
            return configured;
        }
        let output = self.command().arg("remote").output().ok()?;
        let remotes: Vec<String> = String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect();
        if remotes.iter().any(|remote| remote == "origin") { Some("origin".into()) } else { remotes.into_iter().next() }
    }

    /// Fetches `branch` from `remote`, updating its remote-tracking branch. `FETCH_HEAD` stays, which
    /// says when all of them were fetched.
    pub fn fetch_branch(&self, remote: &str, branch: &str) -> Result<()> {
        let output = self
            .command()
            .args(["fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--end-of-options", remote, branch])
            .output()
            .context("Could not run git")?;
        if !output.status.success() {
            bail!("git fetch {remote} {branch} failed: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(())
    }

    /// Writes the files of `commit` into the new folder `dest`: a plain copy
    /// (no `.git`), made with a temporary index so the repository is untouched.
    pub fn export_tree(&self, commit: &str, dest: &Path) -> Result<()> {
        std::fs::create_dir_all(dest)?;
        let index = tempfile::NamedTempFile::new()?;
        let index_path = index.path().to_path_buf();
        // An empty file isn't an index: git makes one.
        std::fs::remove_file(&index_path)?;
        let read = self
            .command()
            .env("GIT_INDEX_FILE", &index_path)
            .args(["read-tree", "--end-of-options", commit])
            .stderr(Stdio::piped())
            .output()?;
        if !read.status.success() {
            bail!("git read-tree failed: {}", String::from_utf8_lossy(&read.stderr).trim());
        }
        let mut prefix = dest.as_os_str().to_owned();
        prefix.push(std::path::MAIN_SEPARATOR_STR);
        let mut checkout = self.command();
        checkout.env("GIT_INDEX_FILE", &index_path).args(["checkout-index", "--all", "--force"]);
        checkout.arg(format!("--prefix={}", prefix.to_string_lossy()));
        let out = checkout.output()?;
        let _ = std::fs::remove_file(&index_path);
        if !out.status.success() {
            bail!("git checkout-index failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(json: &str) -> Result<ChecksFile, Vec<String>> {
        parse(json)
    }

    #[test]
    fn a_minimal_file_has_the_defaults() {
        let file = file(r#"{"version": 1, "checks": [{"name": "t", "command": "make test"}]}"#).unwrap();
        assert!(file.gate.fetch_base && file.gate.require_rebased);
        assert!(file.checks[0].required);
        assert_eq!(file.checks[0].timeout_minutes(), DEFAULT_TIMEOUT_MINUTES);
        assert_eq!(file.checks[0].dir, None);
    }

    #[test]
    fn an_empty_gate_section_keeps_the_defaults_and_options_turn_off() {
        let file = file(r#"{"version": 1, "gate": {"fetch_base": false}}"#).unwrap();
        assert!(!file.gate.fetch_base && file.gate.require_rebased);
    }

    #[test]
    fn every_problem_is_reported_with_where() {
        let problems = file(
            r#"{"version": 1, "checks": [
                {"name": "a", "command": "x"},
                {"name": "A", "command": " ", "dir": "../up", "timeout_minutes": 0},
                {"name": "", "command": "x", "paths": ["[", "!"], "env": {"A=B": "1"}}
            ]}"#,
        )
        .unwrap_err();
        let all = problems.join("\n");
        assert!(all.contains("checks[1].name: \"A\" is used by another check"), "{all}");
        assert!(all.contains("checks[1].command: can't be empty"), "{all}");
        assert!(all.contains("checks[1].dir: can't leave the repository"), "{all}");
        assert!(all.contains("checks[1].timeout_minutes: from 1 to 240, not 0"), "{all}");
        assert!(all.contains("checks[2].name: can't be empty"), "{all}");
        assert!(all.contains("checks[2].paths[0]"), "{all}");
        assert!(all.contains("checks[2].paths[1]: can't be empty"), "{all}");
        assert!(all.contains("checks[2].env"), "{all}");
    }

    #[test]
    fn unknown_fields_and_other_versions_are_errors() {
        assert!(file(r#"{"version": 1, "checkz": []}"#).is_err());
        assert!(file(r#"{"version": 1, "checks": [{"name": "a", "command": "b", "requierd": false}]}"#).is_err());
        assert!(file(r#"{"version": 2}"#).unwrap_err()[0].contains("version"));
        assert!(file("not json").is_err());
    }

    #[test]
    fn absolute_and_escaping_dirs_are_refused() {
        for dir in ["/etc", "a/../../b", "..", ""] {
            let json = format!(r#"{{"version": 1, "checks": [{{"name": "a", "command": "b", "dir": {dir:?}}}]}}"#);
            assert!(file(&json).is_err(), "{dir}");
        }
        let ok = r#"{"version": 1, "checks": [{"name": "a", "command": "b", "dir": "web/app"}]}"#;
        assert!(file(ok).is_ok());
    }

    fn with_paths(paths: &[&str]) -> Check {
        Check {
            name: "c".into(),
            command: "true".into(),
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            dir: None,
            env: BTreeMap::new(),
            timeout_minutes: None,
            required: true,
        }
    }

    fn changed(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_owned()).collect()
    }

    #[test]
    fn no_paths_always_runs_and_paths_filter_by_the_changed_files() {
        assert!(with_paths(&[]).applies(&changed(&["README.md"])));
        let rust = with_paths(&["crates/**", "Cargo.*"]);
        assert!(rust.applies(&changed(&["crates/ar-repo/src/lib.rs"])));
        assert!(rust.applies(&changed(&["docs/a.md", "Cargo.lock"])));
        assert!(!rust.applies(&changed(&["docs/a.md", "src/main.rs"])));
        assert!(!rust.applies(&[]));
    }

    #[test]
    fn a_star_stays_in_its_folder_and_double_star_goes_deep() {
        let shallow = with_paths(&["src/*.rs"]);
        assert!(shallow.applies(&changed(&["src/main.rs"])));
        assert!(!shallow.applies(&changed(&["src/ui/mod.rs"])));
        assert!(with_paths(&["src/**/*.rs"]).applies(&changed(&["src/ui/mod.rs"])));
    }

    #[test]
    fn a_bang_excludes() {
        let code = with_paths(&["**/*.rs", "!**/tests/**"]);
        assert!(code.applies(&changed(&["a/src/x.rs"])));
        assert!(!code.applies(&changed(&["a/tests/x.rs"])));
        // Only excludes: every other file counts.
        let not_docs = with_paths(&["!docs/**"]);
        assert!(not_docs.applies(&changed(&["src/a.rs"])));
        assert!(!not_docs.applies(&changed(&["docs/a.md"])));
    }

    #[test]
    fn the_file_round_trips_and_is_written_whole() {
        let file = file(
            r#"{"version": 1, "gate": {"require_rebased": false},
                "checks": [{"name": "t", "command": "make test", "paths": ["src/**"], "required": false,
                            "env": {"A": "1"}, "timeout_minutes": 5, "dir": "x"}]}"#,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), Ok(None));
        write(dir.path(), &file).unwrap();
        assert_eq!(read(dir.path()), Ok(Some(file.clone())));
        assert!(std::fs::read_to_string(dir.path().join(FILE)).unwrap().ends_with("}\n"));
        let mut bad = file;
        bad.checks[0].name.clear();
        assert!(write(dir.path(), &bad).is_err());
    }

    #[test]
    fn the_schema_lists_the_fields_the_types_take() {
        let schema = schema();
        let check = &schema["properties"]["checks"]["items"]["properties"];
        for field in ["name", "command", "paths", "dir", "env", "timeout_minutes", "required"] {
            assert!(check.get(field).is_some(), "{field}");
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn the_file_is_read_from_a_revision_and_a_head_is_exported_without_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), "a\n").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "Start"]);
        let repo = Repo::discover(root).unwrap();
        assert_eq!(at_rev(&repo, "main"), Ok(None));
        let written = file(r#"{"version": 1, "checks": [{"name": "t", "command": "true"}]}"#).unwrap();
        write(root, &written).unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "Add checks"]);
        assert_eq!(at_rev(&repo, "main"), Ok(Some(written)));
        // An invalid file on a revision says why.
        std::fs::write(root.join(FILE), "{").unwrap();
        git(root, &["commit", "-qam", "Break it"]);
        assert!(at_rev(&repo, "main").is_err());
        // The first commit's files, without .git or the later file.
        let first = repo.resolve("main~2").unwrap();
        let out = tempfile::tempdir().unwrap();
        let dest = out.path().join("copy");
        repo.export_tree(&first, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("src/a.txt")).unwrap(), "a\n");
        assert!(!dest.join(".git").exists() && !dest.join(FILE).exists());
        // The repository's own index is untouched.
        assert!(!repo.has_uncommitted_changes().unwrap());
    }

    #[test]
    fn the_base_is_fetched_from_its_remote_and_without_one_there_is_nothing_to_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, clone) = (dir.path().join("origin"), dir.path().join("clone"));
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("a"), "1").unwrap();
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "-qm", "One"]);
        let status =
            std::process::Command::new("git").arg("clone").arg("-q").arg(&origin).arg(&clone).status().unwrap();
        assert!(status.success());
        let repo = Repo::discover(&clone).unwrap();
        assert_eq!(repo.remote_of("main").as_deref(), Some("origin"));
        std::fs::write(origin.join("a"), "2").unwrap();
        git(&origin, &["commit", "-qam", "Two"]);
        let before = repo.resolve("refs/remotes/origin/main").unwrap();
        repo.fetch_branch("origin", "main").unwrap();
        assert_ne!(repo.resolve("refs/remotes/origin/main").unwrap(), before);
        assert!(repo.fetch_branch("origin", "nope").is_err());
        assert!(repo.fetch_branch("elsewhere", "main").is_err());
        // No remote at all.
        let alone = dir.path().join("alone");
        std::fs::create_dir_all(&alone).unwrap();
        git(&alone, &["init", "-q", "-b", "main"]);
        assert_eq!(Repo::discover(&alone).unwrap().remote_of("main"), None);
    }
}
