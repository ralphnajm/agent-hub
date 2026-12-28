//! Finding text in the files of folders, for the global search: `git grep`
//! over the files as they are on disk, tracked or not, without what's ignored.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result, bail};

use crate::git::{Repo, git_command};

/// The fewest characters searched for: fewer are in nearly every line.
pub const MIN_QUERY: usize = 2;
/// The most lines found in one file.
pub const PER_FILE: usize = 20;
/// The most folders searched at once.
const AT_ONCE: usize = 4;
/// How much of a line is kept, in bytes, before its first match and from there on: a
/// line of a generated file can be megabytes long.
const BEFORE: usize = 256;
const AFTER: usize = 1024;

/// A line that holds the text searched for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Relative to the folder searched, with `/` between parts.
    pub path: String,
    /// Its number, from 1.
    pub line: u32,
    /// The line, or the part of a long one around its first match.
    pub text: String,
    /// Which letters of `text` match (char indices).
    pub marks: Vec<usize>,
}

/// What a search found, by path and line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub matches: Vec<Match>,
    /// Whether there's more than these, left out by a limit.
    pub cut: bool,
}

/// The searches running for one query, to stop them from another thread.
#[derive(Debug, Clone, Default)]
pub struct Running(Arc<Mutex<Processes>>);

#[derive(Debug, Default)]
struct Processes {
    stopped: bool,
    /// By their process ids.
    children: HashMap<u32, Child>,
}

impl Running {
    /// Kills what runs, and lets nothing more start.
    pub fn stop(&self) {
        let mut processes = self.lock();
        processes.stopped = true;
        for child in processes.children.values_mut() {
            let _ = child.kill();
        }
    }

    fn lock(&self) -> MutexGuard<'_, Processes> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.lock().stopped
    }

    /// Holds `child` until it's taken back, killed at once if the search was stopped meanwhile.
    pub(crate) fn hold(&self, mut child: Child) -> u32 {
        let id = child.id();
        let mut processes = self.lock();
        if processes.stopped {
            let _ = child.kill();
        }
        processes.children.insert(id, child);
        id
    }

    pub(crate) fn take(&self, id: u32) -> Option<Child> {
        self.lock().children.remove(&id)
    }
}

/// Whether `query` is long enough to search for.
pub fn searchable(query: &str) -> bool {
    query.trim().chars().count() >= MIN_QUERY
}

/// The lines of `folder`'s files that hold `query` as it's written, in any
/// case unless it has a capital letter: at most `limit`, and [`PER_FILE`] of a
/// file. Blocks until it's done or `running` is stopped, which leaves what was
/// found until then.
pub fn grep(folder: &Path, query: &str, limit: usize, running: &Running) -> Result<Found> {
    // Git takes each line of a pattern as a pattern of its own.
    if !searchable(query) || query.contains(['\n', '\0']) || running.is_stopped() {
        return Ok(Found::default());
    }
    let any_case = !query.chars().any(char::is_uppercase);
    let mut command = git_command();
    command
        .arg("-C")
        .arg(folder)
        .args(["--no-optional-locks", "grep", "-I", "-n", "--column", "-z", "-F", "--no-color"])
        // One more than is shown, to know that there are more.
        .arg(format!("--max-count={}", PER_FILE + 1));
    if any_case {
        command.arg("-i");
    }
    if Repo::discover(folder).is_ok() {
        // A user's `submodule.recurse` doesn't go with `--untracked`.
        command.args(["--no-recurse-submodules", "--untracked"]);
    } else {
        command.args(["--no-index", "--exclude-standard"]);
    }
    let mut child = command
        .args(["-e", query, "--"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not run git")?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let id = running.hold(child);
    // Read beside the output: a full pipe would stop git.
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.by_ref().take(2000).read_to_end(&mut text);
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        }
        String::from_utf8_lossy(&text).trim().to_owned()
    });
    let read = stdout.map_or_else(|| Ok(Found::default()), |out| collect(BufReader::new(out), query, any_case, limit));
    let full = read.as_ref().is_ok_and(|found| found.matches.len() >= limit);
    let Some(mut child) = running.take(id) else { return read };
    if full || read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let errors = errors.join().unwrap_or_default();
    if running.is_stopped() {
        // Its output may end in the middle of a line.
        return Ok(read.unwrap_or_default());
    }
    // 1 is git's way to say that nothing was found.
    if !full && !matches!(status.code(), Some(0 | 1)) {
        bail!("git grep failed in {} ({status}): {errors}", folder.display());
    }
    read
}

/// [`grep`] in several folders, a few at once: the matches in the folders'
/// order, each with its folder's place, at most `limit` in all, and whether
/// there are more. A folder that can't be searched is passed over, and logged.
pub fn grep_all(folders: &[PathBuf], query: &str, limit: usize, running: &Running) -> (Vec<(usize, Match)>, bool) {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<Option<Found>>> = Mutex::new(vec![None; folders.len()]);
    std::thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(folders.len()) {
            scope.spawn(|| {
                while !running.is_stopped() {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(folder) = folders.get(at) else { return };
                    let found = grep(folder, query, limit, running).unwrap_or_else(|err| {
                        tracing::warn!("{err:#}");
                        Found::default()
                    });
                    let mut done = done.lock().unwrap_or_else(PoisonError::into_inner);
                    done[at] = Some(found);
                    // The folders after these wouldn't show.
                    let first = done.iter().map_while(Option::as_ref);
                    let (count, cut) =
                        first.fold((0, false), |(count, cut), found| (count + found.matches.len(), cut || found.cut));
                    if count > limit || (count == limit && cut) {
                        running.stop();
                    }
                }
            });
        }
    });
    let done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    let mut cut = false;
    let mut matches = Vec::new();
    for (at, found) in done.into_iter().enumerate() {
        let Some(found) = found else { continue };
        cut |= found.cut;
        matches.extend(found.matches.into_iter().map(|found| (at, found)));
    }
    cut |= matches.len() > limit;
    matches.truncate(limit);
    (matches, cut)
}

/// Reads git's lines, `path\0line\0column\0text\n`, until there are `limit` and one more.
fn collect(mut out: impl BufRead, query: &str, any_case: bool, limit: usize) -> Result<Found> {
    let mut found = Found::default();
    let mut in_file = 0;
    while let Some(path) = field(&mut out)? {
        let line = field(&mut out)?.and_then(|line| line.parse().ok());
        let column = field(&mut out)?.and_then(|column| column.parse::<usize>().ok());
        let (Some(line), Some(column)) = (line, column) else { bail!("git grep gave an unknown line") };
        let column = column.saturating_sub(1);
        let (before, after) = part_of_line(&mut out, column)?;
        in_file = if found.matches.last().is_some_and(|last| last.path == path) { in_file + 1 } else { 1 };
        if in_file > PER_FILE {
            found.cut = true;
            continue;
        }
        if found.matches.len() == limit {
            found.cut = true;
            break;
        }
        let before = String::from_utf8_lossy(&before).into_owned();
        let after = String::from_utf8_lossy(&after);
        let after = after.trim_end();
        let marks = marks(after, query, any_case, before.chars().count());
        found.matches.push(Match { path, line, text: before + after, marks });
    }
    Ok(found)
}

/// The text up to the next NUL; none at the end.
fn field(out: &mut impl BufRead) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    out.read_until(0, &mut bytes)?;
    if bytes.pop().is_none() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Reads to the end of the line, keeping what's near `column`: the bytes before it and those from it on.
fn part_of_line(out: &mut impl BufRead, column: usize) -> Result<(Vec<u8>, Vec<u8>)> {
    let (start, end) = (column.saturating_sub(BEFORE), column + AFTER);
    let mut kept = Vec::new();
    let mut at = 0;
    loop {
        let bytes = out.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        let newline = bytes.iter().position(|byte| *byte == b'\n');
        let line = &bytes[..newline.unwrap_or(bytes.len())];
        let (from, to) = (start.saturating_sub(at).min(line.len()), end.saturating_sub(at).min(line.len()));
        kept.extend_from_slice(&line[from..to]);
        at += line.len();
        let read = newline.map_or(line.len(), |newline| newline + 1);
        out.consume(read);
        if newline.is_some() {
            break;
        }
    }
    let after = kept.split_off((column - start).min(kept.len()));
    Ok((kept, after))
}

/// The char indices of `query` in `text`, which starts with a match, counted from `offset`.
fn marks(text: &str, query: &str, any_case: bool, offset: usize) -> Vec<usize> {
    let same = |a: char, b: char| a == b || (any_case && a.to_lowercase().eq(b.to_lowercase()));
    let (text, query): (Vec<char>, Vec<char>) = (text.chars().collect(), query.chars().collect());
    let mut marks: Vec<usize> = (0..query.len().min(text.len())).collect();
    let mut at = query.len();
    while at + query.len() <= text.len() {
        if text[at..].iter().zip(&query).all(|(a, b)| same(*a, *b)) {
            marks.extend(at..at + query.len());
            at += query.len();
        } else {
            at += 1;
        }
    }
    marks.iter().map(|mark| mark + offset).collect()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn folder(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, contents) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(dir).args(args).status().unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn repo(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let dir = folder(files);
        git(dir.path(), &["init", "-q"]);
        git(dir.path(), &["add", "."]);
        dir
    }

    fn find(dir: &tempfile::TempDir, query: &str) -> Vec<(String, u32)> {
        let found = grep(dir.path(), query, 100, &Running::default()).unwrap();
        found.matches.into_iter().map(|found| (found.path, found.line)).collect()
    }

    fn at(path: &str, line: u32) -> (String, u32) {
        (path.to_owned(), line)
    }

    #[test]
    fn a_capital_letter_makes_the_case_count() {
        let dir = repo(&[("a.txt", b"Needle\nneedle\n")]);
        assert_eq!(find(&dir, "needle"), [at("a.txt", 1), at("a.txt", 2)]);
        assert_eq!(find(&dir, "Needle"), [at("a.txt", 1)]);
        assert_eq!(find(&dir, "NEEDLE"), []);
    }

    #[test]
    fn the_query_is_literal_text() {
        let dir = repo(&[("a.txt", b"axb\na.*b [x]\n--untracked\n\\d+\n")]);
        assert_eq!(find(&dir, "a.*b"), [at("a.txt", 2)]);
        assert_eq!(find(&dir, "[x"), [at("a.txt", 2)]);
        assert_eq!(find(&dir, "--untracked"), [at("a.txt", 3)]);
        assert_eq!(find(&dir, "\\d+"), [at("a.txt", 4)]);
    }

    #[test]
    fn too_short_a_query_finds_nothing() {
        let dir = repo(&[("a.txt", b"a  b\n")]);
        for query in ["", "a", " a ", "   ", "a\nb"] {
            assert_eq!(find(&dir, query), [], "{query:?}");
        }
    }

    #[test]
    fn untracked_files_are_searched_but_not_ignored_or_binary_ones() {
        let dir = repo(&[(".gitignore", b"target/\n"), ("kept.txt", b"old\n"), ("bin.dat", b"needle\0\n")]);
        std::fs::write(dir.path().join("kept.txt"), "needle, not staged\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "needle\n").unwrap();
        std::fs::create_dir(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("target/out.txt"), "needle\n").unwrap();
        assert_eq!(find(&dir, "needle"), [at("kept.txt", 1), at("new.txt", 1)]);
    }

    #[test]
    fn a_users_submodule_setting_doesnt_stop_the_search() {
        let dir = repo(&[("a.txt", b"needle\n")]);
        git(dir.path(), &["config", "submodule.recurse", "true"]);
        assert_eq!(find(&dir, "needle"), [at("a.txt", 1)]);
    }

    #[test]
    fn a_folder_inside_a_repo_has_paths_of_its_own() {
        let dir = repo(&[("sub/a.txt", b"needle\n"), ("b.txt", b"needle\n")]);
        let found = grep(&dir.path().join("sub"), "needle", 10, &Running::default()).unwrap();
        assert_eq!(found.matches.iter().map(|found| found.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
    }

    #[test]
    fn a_folder_without_git_is_searched() {
        let dir = folder(&[("a dir/b.txt", b"one\nneedle\n")]);
        assert_eq!(find(&dir, "needle"), [at("a dir/b.txt", 2)]);
        assert_eq!(find(&dir, "nothing"), []);
        let gone = dir.path().join("gone");
        assert!(grep(&gone, "needle", 10, &Running::default()).is_err());
    }

    #[test]
    fn every_match_of_a_line_is_marked_by_its_letters() {
        let dir = repo(&[("a file é.txt", "é ü foo, Foo\n".as_bytes()), ("latin.txt", b"caf\xe9 foo\r\n")]);
        let found = grep(dir.path(), "foo", 10, &Running::default()).unwrap().matches;
        assert_eq!((found[0].path.as_str(), found[0].text.as_str()), ("a file é.txt", "é ü foo, Foo"));
        assert_eq!(found[0].marks, [4, 5, 6, 9, 10, 11]);
        assert_eq!((found[1].text.as_str(), &found[1].marks[..]), ("caf\u{fffd} foo", &[5, 6, 7][..]));
    }

    #[test]
    fn a_long_line_is_cut_around_its_match() {
        let line = format!("{}needle{}\nneedle\n", "x".repeat(300_000), "y".repeat(300_000));
        let dir = repo(&[("a.min.js", line.as_bytes())]);
        let found = grep(dir.path(), "needle", 10, &Running::default()).unwrap().matches;
        assert_eq!(found[0].text.len(), BEFORE + AFTER);
        assert_eq!(&found[0].text[found[0].marks[0]..][..7], "needley");
        assert_eq!((found[1].line, found[1].text.as_str()), (2, "needle"));
    }

    #[test]
    fn the_limits_cut_the_matches() {
        let lines = "needle\n".repeat(PER_FILE + 5);
        let dir = repo(&[("a.txt", lines.as_bytes()), ("b.txt", b"needle\n")]);
        let run = |limit| grep(dir.path(), "needle", limit, &Running::default()).unwrap();
        let all = run(100);
        assert_eq!((all.matches.len(), all.cut), (PER_FILE + 1, true), "a file's lines are cut, the next still found");
        assert_eq!(all.matches.last().unwrap().path, "b.txt");
        assert_eq!((run(5).matches.len(), run(5).cut), (5, true));
        let exact = repo(&[("a.txt", b"needle\nneedle\n")]);
        let found = grep(exact.path(), "needle", 2, &Running::default()).unwrap();
        assert_eq!((found.matches.len(), found.cut), (2, false));
    }

    /// Endless output, as a query found everywhere gives: reading ends at the limit.
    #[test]
    fn reading_stops_at_the_limit() {
        struct Endless(usize);
        impl std::io::Read for Endless {
            fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
                self.0 += 1;
                assert!(self.0 < 10, "read on after the limit");
                let line = format!("{}.txt\x001\x001\x00needle\n", self.0);
                into[..line.len()].copy_from_slice(line.as_bytes());
                Ok(line.len())
            }
        }
        let found = collect(BufReader::new(Endless(0)), "needle", true, 3).unwrap();
        assert_eq!((found.matches.len(), found.cut), (3, true));
    }

    #[test]
    fn a_stopped_search_kills_its_process_and_starts_no_more() {
        let running = Running::default();
        // Any process that wouldn't end by itself: git waiting on its input.
        let child = Command::new("git").args(["hash-object", "--stdin"]).stdin(Stdio::piped()).spawn().unwrap();
        let id = running.hold(child);
        running.stop();
        assert!(!running.take(id).unwrap().wait().unwrap().success());
        let dir = repo(&[("a.txt", b"needle\n")]);
        assert_eq!(grep(dir.path(), "needle", 10, &running).unwrap(), Found::default());
    }

    #[test]
    fn folders_are_searched_in_their_order_up_to_the_limit() {
        let dirs = [
            repo(&[("a.txt", b"needle\n"), ("b.txt", b"needle\n")]),
            repo(&[("c.txt", b"nothing\n")]),
            repo(&[("d.txt", b"needle\n")]),
        ];
        let mut folders: Vec<PathBuf> = dirs.iter().map(|dir| dir.path().to_path_buf()).collect();
        folders.insert(0, PathBuf::from("/not/there"));
        let run = |limit| {
            let (matches, cut) = grep_all(&folders, "needle", limit, &Running::default());
            (matches.into_iter().map(|(at, found)| (at, found.path)).collect::<Vec<_>>(), cut)
        };
        let all = [(1, "a.txt".to_owned()), (1, "b.txt".to_owned()), (3, "d.txt".to_owned())];
        assert_eq!(run(10), (all.to_vec(), false));
        assert_eq!(run(3), (all.to_vec(), false));
        assert_eq!(run(2), (all[..2].to_vec(), true));
        assert_eq!(run(1), (all[..1].to_vec(), true));
    }

    /// Times a search of a real folder: `GREP_IN=folder GREP_FOR=text cargo test -p ar-repo --release times_a_search -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a folder"]
    #[expect(clippy::print_stdout, reason = "its output is what it's for")]
    fn times_a_search() {
        let folder = PathBuf::from(std::env::var("GREP_IN").unwrap());
        for query in std::env::var("GREP_FOR").unwrap().split(',') {
            let started = std::time::Instant::now();
            let (matches, cut) = grep_all(std::slice::from_ref(&folder), query, 100, &Running::default());
            println!("{query}: {} matches, cut {cut}, in {:?}", matches.len(), started.elapsed());
        }
    }
}
