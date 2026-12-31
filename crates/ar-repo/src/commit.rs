//! One commit in full: its message, who made it, its parents and the files it
//! changed ([`info`]), and what it changed in one of them ([`file`]), without
//! the patch of the rest. A merge is compared with its first parent. Files too
//! large to show are never read for their lines.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _};
use std::process::Stdio;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::changes::ChangeKind;
use crate::diff::{self, MAX_TEXT_BYTES};
use crate::git::{EMPTY_TREE, Repo, WHOLE_FILE, check_id};

/// The most files listed of a commit; the rest are counted.
pub const MOST_FILES: usize = 3000;

/// The most of a message that's kept, in bytes.
const MOST_MESSAGE: usize = 64 * 1024;

/// A file that changed, and by how much.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStat {
    pub path: String,
    /// The path it had before, when it was renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub kind: ChangeKind,
    /// The lines added and removed; none for one that's binary or too large, or one of too many to count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<(u32, u32)>,
}

/// Files that changed, the first of them where there are too many.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Listed {
    pub files: Vec<FileStat>,
    /// How many aren't listed.
    pub more: usize,
}

impl Listed {
    /// How many there are, listed or not.
    pub fn count(&self) -> usize {
        self.files.len() + self.more
    }

    /// The lines added and removed in those listed.
    pub fn lines(&self) -> (u32, u32) {
        let lines = self.files.iter().filter_map(|file| file.lines);
        lines.fold((0, 0), |(all, gone), (added, removed)| (all.saturating_add(added), gone.saturating_add(removed)))
    }
}

/// Who wrote or committed a commit, and when.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub name: String,
    pub email: String,
    /// Unix seconds.
    pub time: i64,
}

/// A commit, with the files it changed since its first parent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitInfo {
    pub id: String,
    pub parents: Vec<String>,
    pub author: Signature,
    pub committer: Signature,
    pub subject: String,
    /// The rest of the message.
    pub body: String,
    pub changed: Listed,
}

/// Why a diff has no lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftOut {
    Binary,
    TooLarge,
}

/// What changed in one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePatch {
    pub path: String,
    /// As `git diff` writes it, the file whole; empty when nothing changed.
    pub patch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_out: Option<LeftOut>,
}

/// `git diff` as the app reads it, whatever the user's configuration says, with paths taken literally.
/// What's larger than the app shows counts as binary, so its lines are never read.
pub(crate) fn diff_command(repo: &Repo) -> std::process::Command {
    let mut command = repo.command();
    command
        .args(["--literal-pathspecs", "-c", &format!("core.bigFileThreshold={MAX_TEXT_BYTES}")])
        .args(["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--find-renames"])
        .args(["--src-prefix=a/", "--dst-prefix=b/", "--submodule=short", "--ignore-submodules=dirty"]);
    command
}

/// Runs `command`, handing each of the NUL-ended fields it writes to `each`, so none has to be kept.
pub(crate) fn each_field(mut command: std::process::Command, mut each: impl FnMut(&[u8])) -> Result<()> {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("Could not run git")?;
    let mut output = BufReader::new(child.stdout.take().context("git has no output")?);
    // Read beside it, so a git with a lot to say isn't left waiting.
    let said = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut said = Vec::new();
            let _ = stderr.read_to_end(&mut said);
            said
        })
    });
    let mut field = Vec::new();
    while output.read_until(0, &mut field)? > 0 {
        each(field.strip_suffix(&[0]).unwrap_or(&field));
        field.clear();
    }
    let said = said.and_then(|said| said.join().ok()).unwrap_or_default();
    if !child.wait()?.success() {
        bail!("git failed: {}", String::from_utf8_lossy(&said).trim());
    }
    Ok(())
}

/// The files a comparison finds changed, and those in conflict.
#[derive(Debug, Default)]
pub(crate) struct Compared {
    pub changed: Listed,
    pub conflicted: Vec<String>,
}

/// Lists what `git diff` with `args` finds changed, the first `most` of them, with their counts unless
/// there are more.
pub(crate) fn compare(repo: &Repo, args: &[&str], most: usize) -> Result<Compared> {
    let mut found = Compared::default();
    // An entry's `:mode mode id id status`, then its path, or for a rename the one before and the one now.
    let (mut status, mut from) = (None::<u8>, None::<String>);
    let mut command = diff_command(repo);
    command.args(["--raw", "-z"]).args(args);
    each_field(command, |field| {
        let Some(letter) = status else {
            status = field.rsplit(|byte| *byte == b' ').next().and_then(|status| status.first()).copied();
            return;
        };
        let path = String::from_utf8_lossy(field).into_owned();
        if letter == b'R' && from.is_none() {
            from = Some(path);
            return;
        }
        status = None;
        let from = from.take();
        let kind = match letter {
            b'A' => ChangeKind::Added,
            b'D' => ChangeKind::Deleted,
            b'R' => ChangeKind::Renamed,
            b'U' => return found.conflicted.push(path),
            _ => ChangeKind::Modified,
        };
        if found.changed.files.len() < most {
            found.changed.files.push(FileStat { path, from, kind, lines: None });
        } else {
            found.changed.more += 1;
        }
    })?;
    // One in conflict is also listed as changed from the version on this branch.
    let Compared { changed, conflicted } = &mut found;
    changed.files.retain(|file| !conflicted.contains(&file.path));
    if changed.files.is_empty() || changed.more > 0 {
        return Ok(found);
    }
    let mut counts = HashMap::new();
    let mut pending = None;
    let mut before = false;
    let mut command = diff_command(repo);
    command.args(["--numstat", "-z"]).args(args);
    each_field(command, |field| {
        let text = String::from_utf8_lossy(field);
        let Some(lines) = pending else {
            let mut parts = text.splitn(3, '\t');
            let mut number = || parts.next()?.parse::<u32>().ok();
            let lines = number().zip(number());
            match parts.next() {
                // A rename's two paths follow.
                Some("") => pending = Some(lines),
                Some(path) => drop(counts.insert(path.to_owned(), lines)),
                None => {}
            }
            return;
        };
        before = !before;
        if !before {
            counts.insert(text.into_owned(), lines);
            pending = None;
        }
    })?;
    for file in &mut found.changed.files {
        file.lines = counts.get(&file.path).copied().flatten();
    }
    Ok(found)
}

/// What `git diff` with `args` finds changed in `paths`, the file whole.
pub(crate) fn patch(repo: &Repo, args: &[&str], paths: &[&str]) -> Result<String> {
    let output = diff_command(repo).arg(WHOLE_FILE).args(args).arg("--").args(paths).output()?;
    if !output.status.success() {
        bail!("git diff failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // For a file in conflict git says so first.
    Ok(text.find("diff --git ").map_or_default(|at| text[at..].to_owned()))
}

/// How large the version of a file that `name` says (`HEAD:a.txt`) is; none when there's none.
pub(crate) fn size(repo: &Repo, name: &str) -> Option<u64> {
    let output = repo.command().args(["cat-file", "-s", name]).output().ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// The patch `text`, of the file at `path`, noting why it has no lines; `large` says whether a version of it is too large.
pub(crate) fn file_patch(path: &str, text: String, large: impl FnOnce() -> bool) -> FilePatch {
    let binary = diff::parse(&text).iter().any(|file| file.is_binary);
    let left_out = binary.then(|| if large() { LeftOut::TooLarge } else { LeftOut::Binary });
    FilePatch { path: path.to_owned(), patch: text, left_out }
}

const FORMAT: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%cn%x1f%ce%x1f%ct%x1f%s%x1f%b";

fn header(repo: &Repo, id: &str) -> Result<CommitInfo> {
    check_id(id)?;
    let output =
        repo.command().args(["show", "--no-patch", "--no-show-signature", "--encoding=UTF-8", FORMAT, id]).output()?;
    if !output.status.success() {
        bail!("Commit {id} no longer exists");
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut fields = text.splitn(10, '\u{1f}').map(str::to_owned);
    let mut next = || fields.next().with_context(|| format!("Could not read commit {id}"));
    let (id, parents) = (next()?, next()?);
    let mut signature = || -> Result<Signature> {
        Ok(Signature { name: next()?, email: next()?, time: next()?.parse().unwrap_or_default() })
    };
    let (author, committer) = (signature()?, signature()?);
    let (subject, mut body) = (next()?, next()?.trim().to_owned());
    body.truncate(body.floor_char_boundary(MOST_MESSAGE));
    let parents = parents.split(' ').filter(|parent| !parent.is_empty()).map(str::to_owned).collect();
    Ok(CommitInfo { id, parents, author, committer, subject, body, changed: Listed::default() })
}

/// Commit `id` of `repo`, with the files it changed.
pub fn info(repo: &Repo, id: &str) -> Result<CommitInfo> {
    let info = header(repo, id)?;
    let base = info.parents.first().map_or(EMPTY_TREE, String::as_str);
    let changed = compare(repo, &[base, id], MOST_FILES)?.changed;
    Ok(CommitInfo { changed, ..info })
}

/// What commit `id` changed in the file at `path`.
pub fn file(repo: &Repo, id: &str, path: &str) -> Result<FilePatch> {
    check_id(id)?;
    let base = repo.parent_or_empty(id);
    let mut paths = vec![path];
    let own = compare(repo, &[&base, id, "--", path], 1)?.changed;
    // On its own, one that was renamed looks new: only then is the rest of the commit gone through.
    let from = if own.files.iter().any(|file| file.kind == ChangeKind::Added) {
        renamed_from(repo, &base, id, path)?
    } else {
        None
    };
    paths.extend(from.as_deref());
    let text = patch(repo, &[&base, id], &paths)?;
    let large = || {
        let versions = [format!("{base}:{}", paths[paths.len() - 1]), format!("{id}:{path}")];
        versions.iter().any(|name| size(repo, name).is_some_and(|size| size > MAX_TEXT_BYTES))
    };
    Ok(file_patch(path, text, large))
}

/// The path that the file at `path` had in `base`, when it was renamed on the way to `id`.
fn renamed_from(repo: &Repo, base: &str, id: &str, path: &str) -> Result<Option<String>> {
    let (mut before, mut found) = (None::<String>, None);
    let mut command = diff_command(repo);
    command.args(["--name-status", "-z", "--diff-filter=R", base, id]);
    // Each is `R100`, the path before and the path now.
    let mut at = 0;
    each_field(command, |field| {
        match at % 3 {
            1 => before = Some(String::from_utf8_lossy(field).into_owned()),
            2 if field == path.as_bytes() => found = before.take(),
            _ => {}
        }
        at += 1;
    })?;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::git;

    /// A name git writes quoted. Windows allows no quotes in one.
    const ODD: &str = if cfg!(windows) { "café b.txt" } else { "café \"b\".txt" };
    /// A name git could take for a pattern, of characters the system allows.
    const PATTERN: &str = if cfg!(windows) { "[a-z].txt" } else { ":(glob)*" };

    #[test]
    fn a_commit_is_read_in_full_and_a_file_of_it_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
        git(root, &["init", "-q", "-b", "main"]);
        // What a user may have set changes nothing.
        git(root, &["config", "diff.noprefix", "true"]);
        git(root, &["config", "diff.renames", "false"]);
        git(root, &["config", "core.quotePath", "true"]);
        write("a.txt", "one\ntwo\nthree\nfour\n");
        write("gone.txt", "x\n");
        write("data.bin", "a\0b");
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "Start"]);
        let start = git(root, &["rev-parse", "HEAD"]);
        git(root, &["mv", "a.txt", ODD]);
        write(ODD, "one\ntwo\nthree\nfour\nfive\n");
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        write("data.bin", "a\0c");
        write("large.txt", &"line\n".repeat(1_000_000));
        write(PATTERN, "odd\n");
        git(root, &["add", "-A"]);
        let message = ["-m", "Rename a", "-m", "Because.\nOf it.", "-m", "Done."];
        git(root, &[&["commit", "-q", "--author=Ada <ada@example.com>"][..], &message].concat());
        let id = git(root, &["rev-parse", "HEAD"]);

        let repo = Repo::discover(root).unwrap();
        let read = info(&repo, &id).unwrap();
        assert_eq!((read.subject.as_str(), read.body.as_str()), ("Rename a", "Because.\nOf it.\n\nDone."));
        assert_eq!((read.author.name.as_str(), read.committer.name.as_str()), ("Ada", "Test"));
        assert_eq!(read.parents, std::slice::from_ref(&start));
        let changed = |path: &str, from: Option<&str>, kind, lines| FileStat {
            path: path.into(),
            from: from.map(str::to_owned),
            kind,
            lines,
        };
        assert_eq!(
            read.changed.files,
            [
                changed(PATTERN, None, ChangeKind::Added, Some((1, 0))),
                changed(ODD, Some("a.txt"), ChangeKind::Renamed, Some((1, 0))),
                changed("data.bin", None, ChangeKind::Modified, None),
                changed("gone.txt", None, ChangeKind::Deleted, Some((0, 1))),
                changed("large.txt", None, ChangeKind::Added, None),
            ]
        );
        assert_eq!((read.changed.count(), read.changed.lines()), (5, (2, 1)));
        // The first commit is compared with nothing.
        assert_eq!(info(&repo, &start).unwrap().changed.count(), 3);
        assert!(info(&repo, "HEAD").is_err());

        let renamed = file(&repo, &id, ODD).unwrap();
        let parsed = diff::parse(&renamed.patch);
        assert_eq!((parsed.len(), parsed[0].renamed_from()), (1, Some("a.txt")));
        assert_eq!((parsed[0].additions, parsed[0].deletions, renamed.left_out), (1, 0, None));
        assert!(diff::parse(&file(&repo, &id, "gone.txt").unwrap().patch)[0].is_deleted);
        assert_eq!(diff::parse(&file(&repo, &id, PATTERN).unwrap().patch).len(), 1);
        assert_eq!(file(&repo, &id, "data.bin").unwrap().left_out, Some(LeftOut::Binary));
        let large = file(&repo, &id, "large.txt").unwrap();
        assert_eq!((large.left_out, large.patch.len() < 1000), (Some(LeftOut::TooLarge), true));
        assert_eq!(file(&repo, &id, "nothing.txt").unwrap().patch, "");
    }

    #[test]
    fn a_merge_is_compared_with_its_first_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        crate::testing::commit(root, "Start");
        git(root, &["checkout", "-q", "-b", "side"]);
        std::fs::write(root.join("side.txt"), "side\n").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "Aside"]);
        git(root, &["checkout", "-q", "main"]);
        crate::testing::commit(root, "Go on");
        git(root, &["merge", "-q", "--no-ff", "-m", "Merge side", "side"]);
        let repo = Repo::discover(root).unwrap();
        let merge = info(&repo, &repo.head().unwrap()).unwrap();
        let paths: Vec<_> = merge.changed.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!((merge.parents.len(), paths), (2, vec!["side.txt"]));
        assert!(file(&repo, &merge.id, "side.txt").unwrap().patch.contains("+side"));
    }

    #[test]
    fn of_too_many_files_the_first_are_listed_and_the_rest_counted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        for n in 0..5 {
            std::fs::write(root.join(format!("{n}.txt")), "x\n").unwrap();
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "Start"]);
        let repo = Repo::discover(root).unwrap();
        let listed = compare(&repo, &[EMPTY_TREE, "HEAD"], 3).unwrap().changed;
        assert_eq!((listed.files.len(), listed.more, listed.count()), (3, 2, 5));
        assert_eq!(listed.files[0].lines, None);
    }
}
