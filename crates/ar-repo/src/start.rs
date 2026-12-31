//! The commands that start a repo's app, found in what the repo says of itself: its package.json,
//! Makefile, Cargo.toml, Compose file and Procfile. They're only read, never run here: from a folder ([`find`]), or
//! from a commit that isn't checked out ([`find_at`]).

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::Path;

use crate::git::Repo;

/// The most of a file that's read.
const READ: u64 = 1024 * 1024;

/// A package's scripts that start it, best first; those named after one (`dev:web`) come after it.
const SCRIPTS: [&str; 4] = ["dev", "start", "serve", "develop"];
/// A Makefile's targets that do.
const TARGETS: [&str; 7] = ["dev", "start", "run", "serve", "server", "watch", "up"];

const MAKEFILES: [&str; 3] = ["GNUmakefile", "makefile", "Makefile"];
const COMPOSE: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"];
const PROCFILES: [&str; 2] = ["Procfile.dev", "Procfile"];
const LOCKS: [(&str, &str); 4] =
    [("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "yarn"), ("bun.lock", "bun"), ("bun.lockb", "bun")];

/// A command found, with the name its file gives it where that says more than the command.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Found {
    pub name: Option<String>,
    pub command: String,
}

impl Found {
    fn new(command: impl Into<String>) -> Self {
        Self { name: None, command: command.into() }
    }
}

/// Where the files are read from. Their paths are relative to its top, with `/` between folders.
enum Tree<'a> {
    Folder(&'a Path),
    Commit { repo: &'a Repo, id: &'a str, paths: BTreeSet<String> },
}

impl Tree<'_> {
    fn is_file(&self, path: &str) -> bool {
        match self {
            Self::Folder(folder) => folder.join(path).is_file(),
            Self::Commit { paths, .. } => paths.contains(path),
        }
    }

    fn is_dir(&self, path: &str) -> bool {
        match self {
            Self::Folder(folder) => folder.join(path).is_dir(),
            Self::Commit { paths, .. } => {
                let within = format!("{path}/");
                paths.range(within.clone()..).next().is_some_and(|first| first.starts_with(&within))
            }
        }
    }

    /// What's in folder `path`, in order.
    fn list(&self, path: &str) -> Vec<String> {
        let mut found: Vec<String> = match self {
            Self::Folder(folder) => std::fs::read_dir(folder.join(path)).map_or_default(|entries| {
                entries.flatten().filter_map(|entry| Some(format!("{path}/{}", entry.file_name().to_str()?))).collect()
            }),
            Self::Commit { paths, .. } => {
                let within = format!("{path}/");
                let inside = paths.range(within.clone()..).map_while(|one| one.strip_prefix(&within));
                inside.filter_map(|one| Some(format!("{path}/{}", one.split('/').next()?))).collect()
            }
        };
        found.sort();
        found.dedup();
        found
    }

    /// The first of `names` that's a file, as text.
    fn read(&self, names: &[&str]) -> Option<String> {
        // Not a pipe or a device, which would never end.
        let name = names.iter().find(|name| self.is_file(name))?;
        match self {
            Self::Folder(folder) => {
                let mut bytes = Vec::new();
                std::fs::File::open(folder.join(name)).ok()?.take(READ).read_to_end(&mut bytes).ok()?;
                Some(String::from_utf8_lossy(&bytes).into_owned())
            }
            Self::Commit { repo, id, .. } => repo.commit_text(id, name).ok()?,
        }
    }
}

/// The commands that start what's in `folder`, the likeliest first.
pub fn find(folder: &Path) -> Vec<Found> {
    find_in(&Tree::Folder(folder))
}

/// The commands that start what commit `id` has, the likeliest first.
pub fn find_at(repo: &Repo, id: &str) -> Vec<Found> {
    let paths = repo.paths_at(id).unwrap_or_default();
    find_in(&Tree::Commit { repo, id, paths })
}

/// Whether the file at `path` is one that says what runs as an app starts.
pub fn decides(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let known = ["package.json", "Cargo.toml", "build.rs"];
    known.iter().chain(&MAKEFILES).chain(&COMPOSE).chain(&PROCFILES).any(|one| *one == name)
}

fn find_in(tree: &Tree<'_>) -> Vec<Found> {
    let mut found: Vec<Found> = Vec::new();
    let all = [scripts(tree), targets(tree), cargo(tree), compose(tree), procfile(tree)];
    for one in all.into_iter().flatten() {
        if !found.iter().any(|known| known.command == one.command) {
            found.push(one);
        }
    }
    found
}

/// Whether `name` needs no quotes in a shell, nor could be taken for an option.
fn is_plain(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':' | '.' | '/' | '@'))
}

fn scripts(tree: &Tree<'_>) -> Vec<Found> {
    let Some(package) =
        tree.read(&["package.json"]).and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    else {
        return Vec::new();
    };
    let Some(scripts) = package["scripts"].as_object() else { return Vec::new() };
    let run = package_manager(tree, &package);
    let named = |wanted: &'static str| {
        let prefix = format!("{wanted}:");
        let own = scripts.keys().filter(move |name| name.as_str() == wanted);
        own.chain(scripts.keys().filter(move |name| name.starts_with(&prefix)))
    };
    SCRIPTS
        .into_iter()
        .flat_map(named)
        .filter(|name| is_plain(name))
        .map(|name| Found::new(format!("{run} run {name}")))
        .collect()
}

/// The package manager the package names, else the one whose lock file is there.
fn package_manager(tree: &Tree<'_>, package: &serde_json::Value) -> &'static str {
    let named = package["packageManager"].as_str().and_then(|named| named.split('@').next());
    if let Some(known) = named.and_then(|named| ["npm", "pnpm", "yarn", "bun"].into_iter().find(|one| *one == named)) {
        return known;
    }
    LOCKS.into_iter().find(|(lock, _)| tree.is_file(lock)).map_or("npm", |(_, name)| name)
}

fn targets(tree: &Tree<'_>) -> Vec<Found> {
    // In the order make looks for them.
    let Some(text) = tree.read(&MAKEFILES) else { return Vec::new() };
    let defined: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with(['\t', ' ', '#', '.']))
        .filter_map(|line| {
            let (names, rest) = line.split_once(':')?;
            // `A := b` sets a variable, as `A ::= b` does.
            (!rest.starts_with('=') && !rest.starts_with(":=") && !names.contains('=')).then_some(names)
        })
        .flat_map(str::split_whitespace)
        .collect();
    TARGETS.iter().filter(|name| defined.contains(name)).map(|name| Found::new(format!("make {name}"))).collect()
}

fn cargo(tree: &Tree<'_>) -> Vec<Found> {
    // Each folder with the slash after it, none for the top.
    let manifest = |within: &str| tree.read(&[&format!("{within}Cargo.toml")])?.parse::<toml_edit::DocumentMut>().ok();
    let name = |manifest: &toml_edit::DocumentMut| Some(manifest.get("package")?.get("name")?.as_str()?.to_owned());
    let runs = |within: &str, manifest: &toml_edit::DocumentMut| {
        manifest.contains_key("bin")
            || tree.is_file(&format!("{within}src/main.rs"))
            || tree.is_dir(&format!("{within}src/bin"))
    };
    let Some(root) = manifest("") else { return Vec::new() };
    if name(&root).is_some() && runs("", &root) {
        return vec![Found::new("cargo run")];
    }
    let members = root.get("workspace").and_then(|workspace| workspace.get("members")?.as_array());
    let mut found = Vec::new();
    for member in members.into_iter().flatten().filter_map(|member| member.as_str()) {
        let folders = match member.strip_suffix("/*") {
            Some(parent) => tree.list(parent),
            None => vec![member.to_owned()],
        };
        for folder in folders {
            let within = format!("{folder}/");
            let Some(manifest) = manifest(&within).filter(|manifest| runs(&within, manifest)) else { continue };
            if let Some(name) = name(&manifest).filter(|name| is_plain(name)) {
                found.push(Found::new(format!("cargo run -p {name}")));
            }
        }
    }
    found
}

fn compose(tree: &Tree<'_>) -> Vec<Found> {
    // Its containers aren't its children: it has to stop them itself, within the time a stopped process is given.
    let there = COMPOSE.iter().any(|file| tree.is_file(file));
    there.then(|| Found::new("docker compose up --timeout 2")).into_iter().collect()
}

fn procfile(tree: &Tree<'_>) -> Vec<Found> {
    let Some(text) = tree.read(&PROCFILES) else { return Vec::new() };
    let mut found: Vec<Found> = text
        .lines()
        .filter_map(|line| {
            let (name, command) = line.split_once(':')?;
            let (name, command) = (name.trim(), command.trim());
            // A release runs once, as it's deployed.
            let is_app = is_plain(name) && !command.is_empty() && name != "release";
            is_app.then(|| Found { name: Some(name.to_owned()), command: command.to_owned() })
        })
        .collect();
    found.sort_by_key(|found| found.name.as_deref() != Some("web"));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    /// What's found in a folder with `files`.
    fn found(files: &[(&str, &str)]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let there: Vec<_> = find(dir.path()).into_iter().map(|found| found.command).collect();
        // The same as a commit has them.
        testing::git(dir.path(), &["init", "-q", "-b", "main"]);
        testing::git(dir.path(), &["add", "-A"]);
        testing::git(dir.path(), &["commit", "-qm", "All"]);
        let repo = Repo::discover(dir.path()).unwrap();
        let at = repo.head().unwrap();
        let committed: Vec<_> = find_at(&repo, &at).into_iter().map(|found| found.command).collect();
        assert_eq!(committed, there);
        there
    }

    #[test]
    fn a_packages_scripts_run_with_its_package_manager() {
        let package = r#"{"scripts": {"test": "x", "start": "x", "dev:web": "x", "dev": "x", "dev; rm": "x"}}"#;
        assert_eq!(found(&[("package.json", package)]), ["npm run dev", "npm run dev:web", "npm run start"]);
        let locked = found(&[("package.json", package), ("pnpm-lock.yaml", "")]);
        assert_eq!(locked[0], "pnpm run dev");
        let named = r#"{"packageManager": "yarn@4.1.0", "scripts": {"dev": "x"}}"#;
        assert_eq!(found(&[("package.json", named), ("bun.lock", "")]), ["yarn run dev"]);
        assert_eq!(found(&[("package.json", "{not json")]), [""; 0]);
        assert_eq!(found(&[("package.json", r#"{"scripts": {"test": "x"}}"#)]), [""; 0]);
    }

    #[test]
    fn the_files_that_say_what_runs_are_told_from_others() {
        for path in ["package.json", "web/package.json", "Makefile", "docker-compose.yml", "Procfile"] {
            assert!(decides(path), "{path}");
        }
        assert!(!decides("src/main.rs") && !decides("package.json.md"));
    }

    #[test]
    fn a_makefiles_targets_are_told_from_its_variables() {
        let makefile = "run := x\nserve ::= x\n.PHONY: up\nbuild run: deps\n\tstart: no\ndev:\n\techo\n# watch: no\n";
        assert_eq!(found(&[("Makefile", makefile)]), ["make dev", "make run"]);
    }

    #[test]
    fn a_crate_runs_and_so_do_the_binaries_of_a_workspace() {
        let package = |name: &str| format!("[package]\nname = \"{name}\"\n");
        assert_eq!(found(&[("Cargo.toml", &package("a")), ("src/main.rs", "")]), ["cargo run"]);
        assert_eq!(found(&[("Cargo.toml", &package("a")), ("src/lib.rs", "")]), [""; 0]);
        let workspace = [
            ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\", \"tool\"]\n"),
            ("crates/web/Cargo.toml", &package("web")),
            ("crates/web/src/main.rs", ""),
            ("crates/core/Cargo.toml", &package("core")),
            ("crates/core/src/lib.rs", ""),
            ("tool/Cargo.toml", &format!("{}[[bin]]\nname = \"t\"\npath = \"t.rs\"\n", package("tool"))),
        ];
        assert_eq!(found(&workspace), ["cargo run -p web", "cargo run -p tool"]);
    }

    #[test]
    fn a_procfiles_processes_keep_their_names_and_its_web_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Procfile"), "worker: rake jobs\nrelease: migrate\nweb: puma -p $PORT\n")
            .unwrap();
        let found = find(dir.path());
        let shown: Vec<_> = found.iter().map(|one| (one.name.as_deref().unwrap(), one.command.as_str())).collect();
        assert_eq!(shown, [("web", "puma -p $PORT"), ("worker", "rake jobs")]);
    }

    #[test]
    fn the_files_are_looked_at_in_order_and_nothing_is_found_in_none() {
        let files = [
            ("compose.yaml", "services: {}"),
            ("Makefile", "dev:\n\tnpm run dev\n"),
            ("package.json", r#"{"scripts": {"dev": "vite"}}"#),
            ("Procfile", "web: npm run dev\n"),
        ];
        assert_eq!(found(&files), ["npm run dev", "make dev", "docker compose up --timeout 2"]);
        assert_eq!(found(&[("README.md", "dev: x")]), [""; 0]);
    }
}
