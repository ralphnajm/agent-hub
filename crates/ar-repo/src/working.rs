//! What isn't committed in a checkout: the files in conflict, staged and
//! changed since, those git doesn't know yet among them ([`read`]), and what
//! changed in one ([`diff_of`]). It only reads, and never writes the index.
//! Files too large to show aren't read for their lines, and long lists are cut
//! short, as this is read again whenever files change.

use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::changes::ChangeKind;
use crate::commit::{FilePatch, FileStat, LeftOut, Listed, compare, each_field, file_patch, patch, size};
use crate::diff::{self, MAX_TEXT_BYTES};
use crate::git::Repo;

/// The most files listed of each kind; the rest are counted.
pub const MOST: usize = 1000;

/// How much of the files git doesn't know is read, at most, to count their lines.
const COUNTED_BYTES: u64 = 16 * 1024 * 1024;

/// A kind of change that isn't committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Conflicted,
    Staged,
    Unstaged,
}

/// What isn't committed in a checkout. A file can be both staged and changed since.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Working {
    /// How many files there are in all, each once.
    pub files: usize,
    pub conflicted: Listed,
    pub staged: Listed,
    /// With the files git doesn't know yet, which are new.
    pub unstaged: Listed,
}

/// What isn't committed in `repo`, the first `most` files of each kind.
pub fn read(repo: &Repo, most: usize) -> Result<Working> {
    let (repo, _index) = &repo.apart()?;
    let staged = compare(repo, &["--cached"], most)?;
    let mut unstaged = compare(repo, &[], most)?.changed;
    let mut conflicted = Listed::default();
    for path in staged.conflicted {
        if conflicted.files.len() < most {
            conflicted.files.push(FileStat { path, from: None, kind: ChangeKind::Modified, lines: None });
        } else {
            conflicted.more += 1;
        }
    }
    let staged = staged.changed;

    let mut command = repo.command();
    command.args(["ls-files", "-z", "--others", "--exclude-standard"]);
    let mut left = COUNTED_BYTES;
    each_field(command, |field| {
        if unstaged.files.len() >= most {
            unstaged.more += 1;
            return;
        }
        let path = String::from_utf8_lossy(field).into_owned();
        let file = untracked(&repo.root, &path, left);
        left -= file.read;
        let lines = file.content.filter(|diff| !diff.is_binary).map(|diff| (diff.additions, 0));
        unstaged.files.push(FileStat { path, from: None, kind: ChangeKind::Added, lines });
    })?;
    unstaged.files.sort_by(|a, b| a.path.cmp(&b.path));

    let known: HashSet<&str> = staged.files.iter().map(|file| file.path.as_str()).collect();
    let both = unstaged.files.iter().filter(|file| known.contains(file.path.as_str())).count();
    let files = conflicted.count() + staged.count() + unstaged.count() - both;
    Ok(Working { files, conflicted, staged, unstaged })
}

/// A file git doesn't know, as a diff that adds it.
struct Untracked {
    /// None when it's larger than it may be, or no file (a repository inside this one, a socket).
    content: Option<diff::FileDiff>,
    large: bool,
    read: u64,
}

fn untracked(root: &Path, path: &str, most: u64) -> Untracked {
    let full = root.join(path);
    let nothing = |large| Untracked { content: None, large, read: 0 };
    let Ok(meta) = std::fs::symlink_metadata(&full) else { return nothing(false) };
    // A link is what it points at, as git keeps it: never what's there.
    let bytes = if meta.is_symlink() {
        std::fs::read_link(&full).ok().map(|to| to.to_string_lossy().into_owned().into_bytes())
    } else if !meta.is_file() {
        None
    } else if meta.len() > most.min(MAX_TEXT_BYTES) {
        return nothing(true);
    } else {
        std::fs::read(&full).ok()
    };
    let Some(bytes) = bytes else { return nothing(false) };
    Untracked { content: Some(diff::untracked(path, &bytes)), large: false, read: meta.len().min(most) }
}

/// What changed in the file at `path`, in its part of what isn't committed; none when nothing did.
pub fn diff_of(repo: &Repo, part: Part, path: &str) -> Result<Option<FilePatch>> {
    let (repo, _index) = &repo.apart()?;
    let (text, before) = match part {
        Part::Staged => {
            let (text, from) = staged(repo, path)?;
            (text, format!("HEAD:{}", from.as_deref().unwrap_or(path)))
        }
        // Against the version on this branch; or the other's or the one before both, for one deleted here.
        Part::Conflicted => {
            let mut text = String::new();
            for version in ["--ours", "--theirs", "--base"] {
                text = patch(repo, &[version], &[path])?;
                if !text.is_empty() {
                    break;
                }
            }
            (text, format!(":2:{path}"))
        }
        Part::Unstaged => (patch(repo, &[], &[path])?, format!(":0:{path}")),
    };
    if text.is_empty() {
        return if part == Part::Unstaged { new_file(repo, path) } else { Ok(None) };
    }
    let large = || {
        let now = match part {
            Part::Staged => size(repo, &format!(":0:{path}")),
            _ => std::fs::symlink_metadata(repo.root.join(path)).ok().map(|meta| meta.len()),
        };
        [size(repo, &before), now].into_iter().flatten().any(|size| size > MAX_TEXT_BYTES)
    };
    Ok(Some(file_patch(path, text, large)))
}

/// What's staged of the file at `path`, and the path it had before when it was renamed.
fn staged(repo: &Repo, path: &str) -> Result<(String, Option<String>)> {
    let text = patch(repo, &["--cached"], &[path])?;
    if !diff::parse(&text).iter().any(|file| file.is_new) {
        return Ok((text, None));
    }
    // On its own, one that was renamed looks new.
    let all = compare(repo, &["--cached", "--diff-filter=R"], usize::MAX)?.changed.files;
    let Some(from) = all.into_iter().find(|file| file.path == path).and_then(|file| file.from) else {
        return Ok((text, None));
    };
    Ok((patch(repo, &["--cached"], &[path, &from])?, Some(from)))
}

fn new_file(repo: &Repo, path: &str) -> Result<Option<FilePatch>> {
    let mut command = repo.command();
    command.args(["--literal-pathspecs", "ls-files", "-z", "--others", "--exclude-standard", "--", path]);
    let mut there = false;
    each_field(command, |field| there |= field == path.as_bytes())?;
    if !there {
        return Ok(None);
    }
    let file = untracked(&repo.root, path, u64::MAX);
    let left_out = match &file.content {
        _ if file.large => Some(LeftOut::TooLarge),
        Some(diff) if diff.is_binary => Some(LeftOut::Binary),
        _ => None,
    };
    let content = file.content.map_or_default(|diff| diff.to_patch());
    Ok(Some(FilePatch { path: path.to_owned(), patch: content, left_out }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{commit, git};

    /// A name git writes quoted. Windows allows no quotes in one.
    const ODD: &str = if cfg!(windows) { "fresh é.txt" } else { "fresh \"é\".txt" };

    type Row<'a> = (&'a str, ChangeKind, Option<(u32, u32)>);

    fn paths(listed: &Listed) -> Vec<Row<'_>> {
        listed.files.iter().map(|file| (file.path.as_str(), file.kind, file.lines)).collect()
    }

    fn lines(repo: &Repo, part: Part, path: &str) -> (u32, u32) {
        let text = diff_of(repo, part, path).unwrap().unwrap().patch;
        let files = diff::parse(&text);
        assert_eq!(files.len(), 1, "{text}");
        (files[0].additions, files[0].deletions)
    }

    #[test]
    fn each_kind_of_change_is_listed_with_its_diff_and_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
        git(root, &["init", "-q", "-b", "main"]);
        for name in ["both.txt", "old.txt", "deleted.txt"] {
            write(name, &format!("{name}\ntwo\nthree\nfour\n"));
        }
        write("data.bin", "a\0b");
        write("touched.txt", "same\n");
        write(".gitignore", "ignored/\n");
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "Start"]);
        let repo = Repo::discover(root).unwrap();
        assert_eq!(read(&repo, MOST).unwrap(), Working::default());

        write("both.txt", "both.txt\ntwo\nthree\nfour\nstaged\n");
        git(root, &["add", "both.txt"]);
        write("both.txt", "both.txt\ntwo\nthree\nfour\nstaged\nsince\nagain\n");
        git(root, &["mv", "old.txt", "new.txt"]);
        std::fs::remove_file(root.join("deleted.txt")).unwrap();
        write("data.bin", "a\0c");
        write(ODD, "one\ntwo\n");
        write("large.txt", &"line\n".repeat(1_000_000));
        std::fs::create_dir(root.join("ignored")).unwrap();
        write("ignored/x.txt", "x\n");
        // Its time differs from the index's, which `git status` and `git diff` would write there.
        let touched = std::fs::File::options().write(true).open(root.join("touched.txt")).unwrap();
        touched.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
        let index = || std::fs::read(repo.git_dir.join("index")).unwrap();
        let before = index();

        let now = read(&repo, MOST).unwrap();
        assert_eq!(now.files, 6);
        assert_eq!(
            paths(&now.staged),
            [("both.txt", ChangeKind::Modified, Some((1, 0))), ("new.txt", ChangeKind::Renamed, Some((0, 0)))]
        );
        assert_eq!(
            paths(&now.unstaged),
            [
                ("both.txt", ChangeKind::Modified, Some((2, 0))),
                ("data.bin", ChangeKind::Modified, None),
                ("deleted.txt", ChangeKind::Deleted, Some((0, 4))),
                (ODD, ChangeKind::Added, Some((2, 0))),
                ("large.txt", ChangeKind::Added, None),
            ]
        );
        assert_eq!(lines(&repo, Part::Staged, "both.txt"), (1, 0));
        assert_eq!(lines(&repo, Part::Unstaged, "both.txt"), (2, 0));
        assert_eq!(lines(&repo, Part::Unstaged, "deleted.txt"), (0, 4));
        assert_eq!(lines(&repo, Part::Unstaged, ODD), (2, 0));
        let renamed = diff_of(&repo, Part::Staged, "new.txt").unwrap().unwrap().patch;
        assert_eq!(diff::parse(&renamed)[0].renamed_from(), Some("old.txt"));
        let left_out = |path| diff_of(&repo, Part::Unstaged, path).unwrap().unwrap().left_out;
        assert_eq!((left_out("data.bin"), left_out("large.txt")), (Some(LeftOut::Binary), Some(LeftOut::TooLarge)));
        assert_eq!(diff_of(&repo, Part::Unstaged, "new.txt").unwrap(), None);
        assert_eq!(diff_of(&repo, Part::Unstaged, "ignored/x.txt").unwrap(), None);
        assert_eq!(index(), before);

        // Only so many are listed; the rest are counted.
        let few = read(&repo, 2).unwrap();
        assert_eq!((few.files, few.unstaged.files.len(), few.unstaged.more), (6, 2, 3));
    }

    #[test]
    fn before_the_first_commit_what_is_staged_is_new() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(root, &["add", "a.txt"]);
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        let repo = Repo::discover(root).unwrap();
        let now = read(&repo, MOST).unwrap();
        assert_eq!((now.files, paths(&now.staged)), (2, vec![("a.txt", ChangeKind::Added, Some((1, 0)))]));
        assert_eq!(paths(&now.unstaged), [("b.txt", ChangeKind::Added, Some((1, 0)))]);
        assert_eq!(lines(&repo, Part::Staged, "a.txt"), (1, 0));
    }

    #[test]
    fn a_file_in_conflict_is_only_that_and_shows_both_sides() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("kept.txt"), "old\n").unwrap();
        git(root, &["add", "-A"]);
        commit(root, "Start\n");
        git(root, &["checkout", "-q", "-b", "side"]);
        git(root, &["rm", "-q", "kept.txt"]);
        commit(root, "Theirs\n");
        git(root, &["checkout", "-q", "main"]);
        std::fs::write(root.join("kept.txt"), "new\n").unwrap();
        git(root, &["add", "-A"]);
        commit(root, "Ours\n");
        let merged = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "merge", "-q", "side"])
            .output();
        assert!(!merged.unwrap().status.success());

        let repo = Repo::discover(root).unwrap();
        let now = read(&repo, MOST).unwrap();
        let conflicted: Vec<_> = paths(&now.conflicted).into_iter().map(|(path, ..)| path).collect();
        assert_eq!(conflicted, ["a.txt", "kept.txt"]);
        assert_eq!((now.files, now.staged.count(), now.unstaged.count()), (2, 0, 0));
        let text = diff_of(&repo, Part::Conflicted, "a.txt").unwrap().unwrap().patch;
        assert!(text.starts_with("diff --git ") && text.contains("+Theirs"), "{text}");
        // Deleted on the other branch: what was there before both.
        assert_eq!(lines(&repo, Part::Conflicted, "kept.txt"), (1, 1));
    }

    #[test]
    #[cfg(unix)]
    fn a_new_link_is_where_it_leads_not_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::os::unix::fs::symlink("/etc/passwd", root.join("link")).unwrap();
        let repo = Repo::discover(root).unwrap();
        let text = diff_of(&repo, Part::Unstaged, "link").unwrap().unwrap().patch;
        assert!(text.contains("+/etc/passwd") && !text.contains("root:"), "{text}");
    }
}
