//! Finding commits among all those a repository's graph has: by what they
//! say, who wrote them and their id, or by the files they changed. Git lists
//! them and the matching is done here, so what's searched for is only ever
//! text, never a pattern or an option of git's. That also takes no longer
//! than git's own path patterns, which leave out the commits of branches
//! whose changes came to nothing.

use std::io::{BufRead, BufReader};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::git::{Commit, Repo, parse_commit};
use crate::graph;
use crate::grep::Running;
use crate::refs::Tips;

/// The fewest characters of a commit's id that find it.
pub const MIN_ID: usize = 4;

/// What commits are searched by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    /// Their message, author or id.
    #[default]
    Text,
    /// The paths of the files they changed.
    Path,
}

/// The commits a search found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// Newest first, after those whose id it is; each with the first path that matched, if searched by path.
    pub commits: Vec<(Commit, String)>,
    /// Whether there are more than these.
    pub more: bool,
}

/// The commits `tips` reach that hold `query`, in any case, at most `limit`.
/// By text, that's in their message or their author's name (or address, for
/// a query with an `@`), or at the start of their id. By path, it's in the
/// path of a file they changed, one they removed too; a merge's own are those
/// of the commits it brought in, so merges aren't listed. Blocks until it's
/// done; none if `running` was stopped.
pub fn search(repo: &Repo, tips: &Tips, query: &str, by: By, limit: usize, running: &Running) -> Result<Option<Found>> {
    if running.is_stopped() {
        return Ok(None);
    }
    // With no commit given, git would take `HEAD`.
    if tips.commits.is_empty() || query.is_empty() {
        return Ok(Some(Found::default()));
    }
    let query = query.to_lowercase();
    let args: &[&str] = match by {
        By::Text => &["log", "--format=%H%x1f%an%x1f%ae%x1f%ct%x1f%s%x1f%B"],
        // An empty field comes before each commit, then its files. Both names of one renamed are listed.
        By::Path => &[
            "-c",
            "log.showRoot=true",
            "log",
            "--no-merges",
            "--name-only",
            "--no-renames",
            "--no-relative",
            "--format=%x00%H%x1f%an%x1f%ae%x1f%ct%x1f%s",
        ],
    };
    let (mut child, sent) = graph::log(repo, tips, args)?;
    let output = child.stdout.take();
    let id = running.hold(child);
    let mut output = BufReader::new(output.context("git has no output")?);
    let read = match by {
        By::Text => by_text(&mut output, &query, limit),
        By::Path => by_path(&mut output, &query, limit),
    };
    let child = running.take(id);
    if running.is_stopped() {
        if let Some(mut child) = child {
            let _ = child.wait();
        }
        return Ok(None);
    }
    let Some(mut child) = child else { return Ok(None) };
    match read {
        Ok((found, true)) => {
            graph::ended(child, sent)?;
            Ok(Some(found))
        }
        // Git has more to say than was needed.
        read => {
            let _ = child.kill();
            let _ = child.wait();
            Ok(Some(read?.0))
        }
    }
}

/// What git wrote up to the next NUL, without it; none at the end.
fn next<'a>(output: &mut impl BufRead, into: &'a mut Vec<u8>) -> Result<Option<&'a [u8]>> {
    into.clear();
    if output.read_until(0, into)? == 0 {
        return Ok(None);
    }
    Ok(Some(into.strip_suffix(b"\0").unwrap_or(into)))
}

/// The commits that match, and whether git's output was read to its end.
fn by_text(output: &mut impl BufRead, query: &str, limit: usize) -> Result<(Found, bool)> {
    let is_id = query.len() >= MIN_ID && query.bytes().all(|byte| byte.is_ascii_hexdigit());
    let by_address = query.contains('@');
    let (mut named, mut found) = (Vec::new(), Vec::new());
    let mut record = Vec::new();
    let mut ended = true;
    while let Some(record) = next(output, &mut record)? {
        let Some(commit) = parse_commit(record) else { continue };
        let holds = |text: &str| text.to_lowercase().contains(query);
        if is_id && commit.id.starts_with(query) {
            named.push((commit, String::new()));
        } else if found.len() <= limit
            && (holds(&commit.subject)
                || holds(&commit.body)
                || holds(&commit.author)
                || (by_address && holds(&commit.email)))
        {
            found.push((commit, String::new()));
            // A commit whose id it is may be further down.
            if found.len() > limit && !is_id {
                ended = false;
                break;
            }
        }
    }
    named.append(&mut found);
    Ok((cut(named, limit), ended))
}

fn by_path(output: &mut impl BufRead, query: &str, limit: usize) -> Result<(Found, bool)> {
    let mut found = Vec::new();
    let mut commit = None;
    let (mut header, mut first) = (false, false);
    let mut field = Vec::new();
    while let Some(field) = next(output, &mut field)? {
        if field.is_empty() {
            header = true;
        } else if header {
            commit = parse_commit(field);
            (header, first) = (false, true);
        } else if commit.is_some() {
            // Git ends the commit's line before its first path.
            let path = if first { field.strip_prefix(b"\n").unwrap_or(field) } else { field };
            first = false;
            let path = String::from_utf8_lossy(path);
            if path.to_lowercase().contains(query)
                && let Some(commit) = commit.take()
            {
                found.push((commit, path.into_owned()));
                if found.len() > limit {
                    return Ok((cut(found, limit), false));
                }
            }
        }
    }
    Ok((cut(found, limit), true))
}

fn cut(mut commits: Vec<(Commit, String)>, limit: usize) -> Found {
    let more = commits.len() > limit;
    commits.truncate(limit);
    Found { commits, more }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::refs::read_tips;
    use crate::testing::git;

    fn found_in(root: &Path, query: &str, by: By, limit: usize) -> Found {
        let repo = Repo::discover(root).unwrap();
        search(&repo, &read_tips(&repo).unwrap(), query, by, limit, &Running::default()).unwrap().unwrap()
    }

    fn subjects(root: &Path, query: &str) -> Vec<String> {
        found_in(root, query, By::Text, 500).commits.into_iter().map(|(commit, _)| commit.subject).collect()
    }

    /// The subjects and paths found by path.
    fn paths(root: &Path, query: &str) -> Vec<(String, String)> {
        let found = found_in(root, query, By::Path, 500);
        found.commits.into_iter().map(|(commit, path)| (commit.subject, path)).collect()
    }

    /// Commits what's there, each a minute after the one before.
    fn save(root: &Path, minute: u32, author: &str, message: &str) -> String {
        git(root, &["add", "-A"]);
        let at = format!("{} +0000", 1_700_000_000 + minute * 60);
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
            .args(["commit", "-q", "--allow-empty", "--author", author, "-m", message])
            .env("GIT_COMMITTER_DATE", &at)
            .env("GIT_AUTHOR_DATE", &at)
            .status()
            .unwrap();
        assert!(status.success());
        git(root, &["rev-parse", "HEAD"])
    }

    #[test]
    fn text_is_taken_literally_in_the_message_or_the_author() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        assert_eq!(found_in(root, "anything", By::Text, 500), Found::default());
        let ada = "Ada Example <ada@example.com>";
        let bo = "Émile [bot] <bo@example.com>";
        save(root, 1, ada, "Read a.b");
        save(root, 2, ada, "Read axb");
        save(root, 3, bo, "Take -x and --all too");
        save(root, 4, ada, "Fix the list\n\nIt ended at [ and a \\ before.");
        save(root, 5, bo, "Thank Ada for ÉTÉ");
        // One on a branch that was never merged.
        git(root, &["checkout", "-q", "-b", "side", "HEAD~3"]);
        save(root, 6, ada, "Aside");
        git(root, &["checkout", "-q", "main"]);

        assert_eq!(subjects(root, "a.b"), ["Read a.b"]);
        assert_eq!(subjects(root, "-x"), ["Take -x and --all too"]);
        assert_eq!(subjects(root, "--all"), ["Take -x and --all too"]);
        assert_eq!(subjects(root, "["), ["Thank Ada for ÉTÉ", "Fix the list", "Take -x and --all too"]);
        assert_eq!(subjects(root, "\\"), ["Fix the list"]);
        assert_eq!(subjects(root, ".*"), [""; 0]);
        // In any case, and once where both the message and the author match.
        assert_eq!(subjects(root, "READ A"), ["Read axb", "Read a.b"]);
        assert_eq!(subjects(root, "été"), ["Thank Ada for ÉTÉ"]);
        let all = ["Aside", "Thank Ada for ÉTÉ", "Fix the list", "Read axb", "Read a.b"];
        assert_eq!(subjects(root, "ada"), all);
        // An address only for one: every commit here has the same domain.
        assert_eq!(subjects(root, "example.com"), [""; 0]);
        assert_eq!(subjects(root, "bo@example"), ["Thank Ada for ÉTÉ", "Take -x and --all too"]);

        let some = found_in(root, "ada", By::Text, 2);
        assert_eq!((some.commits.len(), some.more), (2, true));
        let exact = found_in(root, "ada", By::Text, 5);
        assert_eq!((exact.commits.len(), exact.more), (5, false));
    }

    #[test]
    fn an_id_matches_from_four_characters_and_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        let id = save(root, 1, "Ada <a@example.com>", "Start");
        save(root, 2, "Ada <a@example.com>", &format!("Revert {id}"));
        save(root, 3, "Ada <a@example.com>", &format!("Mention {id}"));
        let revert = format!("Revert {id}");
        let mention = format!("Mention {id}");
        assert_eq!(subjects(root, &id), ["Start", &mention, &revert]);
        assert_eq!(subjects(root, &id[..4].to_uppercase())[0], "Start");
        // Also where there are more than are listed.
        let first = found_in(root, &id[..7], By::Text, 1);
        assert_eq!((first.commits[0].0.id.as_str(), first.commits.len(), first.more), (id.as_str(), 1, true));
        // Too short for an id, it's only text.
        assert!(!subjects(root, &id[..3]).contains(&"Start".to_owned()));
        let unknown = if id.starts_with('0') { "1111111111" } else { "0000000000" };
        assert_eq!(subjects(root, unknown), [""; 0]);
    }

    #[test]
    fn a_path_matches_in_part_and_after_the_file_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        // What the user set changes nothing here.
        git(root, &["config", "log.showRoot", "false"]);
        git(root, &["config", "diff.relative", "true"]);
        let write = |path: &str, text: &str| {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
        };
        let ada = "Ada <a@example.com>";
        write("src/Login[1].rs", "one\n");
        write("src/other.rs", "one\n");
        write("-x.txt", "one\n");
        save(root, 1, ada, "Start");
        save(root, 2, ada, "Nothing changed");
        std::fs::remove_file(root.join("src/Login[1].rs")).unwrap();
        save(root, 3, ada, "Remove it");
        // The same change on two branches, both listed; and a merge, which isn't.
        git(root, &["checkout", "-q", "-b", "side"]);
        write("src/other.rs", "two\n");
        save(root, 4, ada, "Aside");
        git(root, &["checkout", "-q", "main"]);
        write("src/other.rs", "two\n");
        save(root, 5, ada, "Here");
        git(root, &["merge", "-q", "--no-ff", "-m", "Merge other.rs", "side"]);
        git(root, &["mv", "src/other.rs", "src/renamed.rs"]);
        save(root, 6, ada, "Rename");

        let pairs = |all: &[(&str, &str)]| -> Vec<(String, String)> {
            all.iter().map(|(subject, path)| ((*subject).to_owned(), (*path).to_owned())).collect()
        };
        let login = "src/Login[1].rs";
        assert_eq!(paths(root, "c/login"), pairs(&[("Remove it", login), ("Start", login)]));
        assert_eq!(paths(root, "n[1]"), paths(root, "login"));
        assert_eq!(paths(root, "logi*"), []);
        assert_eq!(paths(root, "-x"), pairs(&[("Start", "-x.txt")]));
        let other = "src/other.rs";
        assert_eq!(
            paths(root, "other"),
            pairs(&[("Rename", other), ("Here", other), ("Aside", other), ("Start", other)])
        );
        // Only paths, and each commit once however many match.
        assert_eq!(paths(root, "Ada"), []);
        assert_eq!(paths(root, "src/").len(), 5);
        let some = found_in(root, "src/", By::Path, 2);
        assert_eq!((some.commits.len(), some.more), (2, true));
    }

    #[test]
    fn a_search_stopped_ends_at_once_with_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        let first = save(root, 1, "Ada <a@example.com>", "Start");
        save(root, 2, "Ada <a@example.com>", "Go on");
        let repo = Repo::discover(root).unwrap();
        let tips = read_tips(&repo).unwrap();
        let running = Running::default();
        running.stop();
        assert_eq!(search(&repo, &tips, "Start", By::Text, 500, &running).unwrap(), None);
        // A failure isn't nothing found.
        std::fs::remove_file(root.join(".git/objects").join(&first[..2]).join(&first[2..])).unwrap();
        assert!(search(&repo, &tips, "Start", By::Text, 500, &Running::default()).is_err());
    }
}
