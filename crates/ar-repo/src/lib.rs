//! Git repositories, diffs and workspaces, through the `git` command-line
//! tool, with `--no-optional-locks` so reading never touches the index.

pub mod align;
pub mod changes;
pub mod checks;
pub mod commit;
pub mod diff;
pub mod fetch;
pub mod files;
pub mod fuzzy;
pub mod git;
pub mod graph;
pub mod grep;
pub mod hash;
pub mod links;
pub mod makers;
pub mod pinned;
pub mod push;
pub mod refs;
pub mod review;
pub mod search;
pub mod split;
pub mod start;
pub mod watcher;
pub mod working;
pub mod worktree;

/// `path` in full with its links followed, as [`std::fs::canonicalize`] says, but on Windows
/// without the `\\?\` it puts first, which git and `cmd` don't take.
pub fn canonical(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    dunce::canonicalize(path)
}

/// A path git printed: with `/` everywhere, also on Windows, where the rest of the app has `\`.
fn printed_path(path: &str) -> std::path::PathBuf {
    if cfg!(windows) { path.replace('/', "\\").into() } else { path.into() }
}

#[cfg(test)]
mod testing {
    use std::path::Path;
    use std::process::Command;

    /// Runs git in `dir` as a test author: what it wrote.
    pub fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
            .args(["-c", "tag.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Commits a change to `a.txt` in `dir`: the commit's id.
    pub fn commit(dir: &Path, subject: &str) -> String {
        std::fs::write(dir.join("a.txt"), subject).unwrap();
        git(dir, &["add", "a.txt"]);
        git(dir, &["commit", "-qm", subject]);
        git(dir, &["rev-parse", "HEAD"])
    }
}
