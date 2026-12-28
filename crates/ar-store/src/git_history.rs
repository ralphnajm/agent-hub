//! A file's commit history, as Repos' history panel lists it (a repo's own is
//! its graph, `git_graph`).
//! What the panel lists is in `hub.db` (a [`GitHistory`] per repo and file:
//! the commits read so far, newest first); the panel never runs git. It asks
//! for a page ([`GitHistoryAction::Ask`], a [`HistoryRequest`]) and the git
//! connector reads it ([`read`]) and answers ([`GitHistoryAction::Read`]),
//! reading it again when the repo's `HEAD` moved. It starts at `HEAD`, but for
//! a file opened from a commit that `HEAD` hasn't, or that's no longer in it:
//! then it starts at that commit ([`GitHistory::from`]). What a commit changed
//! is `git_content`'s.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use ar_data::ui_state::HistoryOf;
use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use ar_repo::git::Repo;

/// How many commits a page has: the first read, and each one scrolling asks for.
pub const PAGE: usize = 100;

/// How far down a history is read on to the commit the file was opened from.
const FARTHEST: usize = 5000;

/// How many histories are kept of a repo.
const KEPT: usize = 30;

/// A commit in a history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCommit {
    pub id: String,
    pub author: String,
    pub email: String,
    /// Unix seconds.
    pub time: i64,
    pub subject: String,
    /// The path the file had in this commit (it may have been renamed since).
    pub path: String,
}

impl HistoryCommit {
    pub fn short_id(&self) -> &str {
        self.id.get(..7).unwrap_or(&self.id)
    }
}

/// The commits that changed a file, as far as read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHistory {
    pub root: PathBuf,
    pub path: String,
    /// The commit it starts from; none where that's `HEAD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The commit `HEAD` was at when it was read.
    pub head: Option<String>,
    /// Newest first.
    pub commits: Vec<HistoryCommit>,
    /// Whether there are older commits than these.
    pub more: bool,
    /// When it was read (Unix seconds).
    pub at: i64,
}

impl Entity for GitHistory {
    const KIND: &'static str = "git_history";
    fn id(&self) -> String {
        history_id(&self.root, &self.path, self.from.as_deref())
    }
}

fn history_id(root: &Path, path: &str, from: Option<&str>) -> String {
    match from {
        Some(from) => format!("{}\n{from}\n{path}", root.display()),
        None => format!("{}\n{path}", root.display()),
    }
}

/// A page of history to read, until the connector has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRequest {
    pub root: PathBuf,
    pub path: String,
    /// The commit the file was opened from, for the connector to tell where its history starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// How many commits, newest first, the view wants listed.
    pub want: usize,
    /// When it was asked (Unix seconds).
    pub at: i64,
    /// Why the connector couldn't read it, when it couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

impl Entity for HistoryRequest {
    const KIND: &'static str = "git_history_request";
    fn id(&self) -> String {
        history_id(&self.root, &self.path, self.from.as_deref())
    }
}

impl HistoryRequest {
    pub fn of(&self) -> HistoryOf {
        HistoryOf { path: self.path.clone(), from: self.from.clone() }
    }
}

/// The history `of` a file in `root`, if read: the one from the commit it was
/// opened from, where that's where it starts, else the one from `HEAD`.
pub fn history(read: &Reader<'_>, root: &Path, of: &HistoryOf) -> Result<Option<GitHistory>, Error> {
    if of.from.is_some()
        && let Some(own) = read.get::<GitHistory>(&history_id(root, &of.path, of.from.as_deref()))?
    {
        return Ok(Some(own));
    }
    read.get::<GitHistory>(&history_id(root, &of.path, None))
}

/// The request for that history, while it waits or failed.
pub fn request(read: &Reader<'_>, root: &Path, of: &HistoryOf) -> Result<Option<HistoryRequest>, Error> {
    read.get::<HistoryRequest>(&history_id(root, &of.path, of.from.as_deref()))
}

/// The requests waiting to be read.
pub fn requests(read: &Reader<'_>) -> Result<Vec<HistoryRequest>, Error> {
    Ok(read.all::<HistoryRequest>()?.into_iter().filter(|request| request.failed.is_none()).collect())
}

/// Every history kept.
pub fn all(read: &Reader<'_>) -> Result<Vec<GitHistory>, Error> {
    read.all::<GitHistory>()
}

/// Reads the history `of` a file `want` commits deep, and as far as the commit
/// the file was opened from: the git connector's alone. What one of `kept` has
/// already isn't read again.
pub fn read(root: &Path, of: &HistoryOf, want: usize, kept: &[GitHistory], at: i64) -> Result<GitHistory> {
    let repo = Repo::discover(root)?;
    let head = repo.head();
    let path = of.path.as_str();
    let here = of.from.as_deref().is_none_or(|from| repo.still_has(path, from));
    let from = of.from.clone().filter(|_| !here);
    let kept = kept.iter().find(|kept| {
        kept.root == root && kept.path == path && kept.from == from && (from.is_some() || kept.head == head)
    });
    let want = match of.from.as_deref().filter(|_| here) {
        Some(opened) if !kept.is_some_and(|kept| kept.commits.iter().any(|commit| commit.id == opened)) => {
            want.max(repo.file_log_before(path, opened, FARTHEST)? + 1)
        }
        _ => want,
    };
    if let Some(kept) = kept.filter(|kept| !kept.more || kept.commits.len() >= want) {
        return Ok(GitHistory { head, at, ..kept.clone() });
    }
    let (skip, mut commits) = kept.map_or((0, Vec::new()), |kept| (kept.commits.len(), kept.commits.clone()));
    // One more than wanted says whether there's more.
    let limit = want.saturating_sub(skip).max(1) + 1;
    let page = repo.file_log(path, from.as_deref(), skip, limit)?.into_iter().map(|(commit, at)| listed(commit, at));
    let page: Vec<HistoryCommit> = page.collect();
    let more = page.len() == limit;
    commits.extend(page.into_iter().take(limit - 1));
    Ok(GitHistory { root: root.to_path_buf(), path: path.to_owned(), from, head, commits, more, at })
}

pub(crate) fn listed(commit: ar_repo::git::Commit, path: String) -> HistoryCommit {
    HistoryCommit {
        id: commit.id,
        author: commit.author,
        email: commit.email,
        time: commit.time,
        subject: commit.subject,
        path,
    }
}

/// The ids of the histories of `root` there's no room for beside a new one: those read longest ago.
fn beyond(mut kept: Vec<GitHistory>, root: &Path) -> Vec<String> {
    kept.retain(|kept| kept.root == root);
    kept.sort_by_key(|kept| std::cmp::Reverse(kept.at));
    kept.iter().skip(KEPT - 1).map(Entity::id).collect()
}

/// The changes to the histories.
#[derive(Debug, Clone)]
pub enum GitHistoryAction {
    /// Asks the git connector for the history `of` a file in `root`, `want` commits deep.
    Ask { root: PathBuf, of: HistoryOf, want: usize },
    /// What the connector read for a request of `want` commits, or why it couldn't.
    Read { root: PathBuf, of: HistoryOf, want: usize, result: Result<Box<GitHistory>, String> },
}

impl Action for GitHistoryAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Ask { .. } => "git.ask_history",
            Self::Read { .. } => "git.read_history",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        match self {
            Self::Ask { root, of, want } => {
                if !matches!(tx.actor(), Actor::Operator | Actor::App) {
                    return Err(Refused::NotAllowed("Only the app asks for a history".into()));
                }
                let id = history_id(root, &of.path, of.from.as_deref());
                let asked = tx.read().get::<HistoryRequest>(&id).map_err(|err| Refused::Invalid(err.to_string()))?;
                // Asking for what waits already changes nothing; asking again after a failure tries again.
                let want = asked.filter(|asked| asked.failed.is_none()).map_or(*want, |asked| asked.want.max(*want));
                let HistoryOf { path, from } = of.clone();
                tx.put(&HistoryRequest { root: root.clone(), path, from, want, at: tx.now(), failed: None });
            }
            Self::Read { root, of, want, result } => {
                if !matches!(tx.actor(), Actor::Connector { name } if name == crate::git_data::CONNECTOR) {
                    return Err(Refused::NotAllowed("Only the git connector says what it read".into()));
                }
                let id = history_id(root, &of.path, of.from.as_deref());
                let read = tx.read();
                let asked = read.get::<HistoryRequest>(&id).map_err(|err| Refused::Invalid(err.to_string()))?;
                match result {
                    Ok(history) => {
                        let own = history.id();
                        let kept = read.get::<GitHistory>(&own).map_err(|err| Refused::Invalid(err.to_string()))?;
                        if kept.is_none() {
                            let all = read.all::<GitHistory>().map_err(|err| Refused::Invalid(err.to_string()))?;
                            for old in beyond(all, root) {
                                tx.delete::<GitHistory>(&old);
                            }
                        }
                        // It starts at `HEAD` now, as when the commit's branch was merged.
                        if own != id {
                            tx.delete::<GitHistory>(&id);
                        }
                        let same = kept.is_some_and(|kept| {
                            (&kept.head, &kept.commits, kept.more) == (&history.head, &history.commits, history.more)
                        });
                        if !same {
                            tx.put(history.as_ref());
                        }
                        // Asked deeper while it read: it reads again.
                        if asked.is_some_and(|asked| asked.want <= *want) {
                            tx.delete::<HistoryRequest>(&id);
                        }
                    }
                    Err(failed) => {
                        if let Some(asked) = asked {
                            tx.put(&HistoryRequest { failed: Some(failed.clone()), ..asked });
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::Hub;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn now(path: &str) -> HistoryOf {
        HistoryOf { path: path.into(), from: None }
    }

    #[test]
    fn a_history_is_read_a_page_at_a_time_and_again_when_head_moves() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        git(root, &["init", "-q", "-b", "main"]);
        for n in 1..=5 {
            std::fs::write(root.join("all.txt"), format!("{n}\n")).unwrap();
            std::fs::write(root.join(if n % 2 == 0 { "even.txt" } else { "odd.txt" }), format!("{n}\n")).unwrap();
            git(root, &["add", "-A"]);
            git(root, &["commit", "-qm", &format!("Commit {n}")]);
        }
        let subjects = |history: &GitHistory| history.commits.iter().map(|c| c.subject.clone()).collect::<Vec<_>>();

        let first = read(root, &now("all.txt"), 2, &[], 1).unwrap();
        assert_eq!(subjects(&first), ["Commit 5", "Commit 4"]);
        assert!(first.more);
        // Deeper, at the same head: what comes after is appended.
        let deeper = read(root, &now("all.txt"), 4, std::slice::from_ref(&first), 2).unwrap();
        assert_eq!(subjects(&deeper), ["Commit 5", "Commit 4", "Commit 3", "Commit 2"]);
        let all = read(root, &now("all.txt"), 10, std::slice::from_ref(&deeper), 3).unwrap();
        assert_eq!(all.commits.len(), 5);
        assert!(!all.more);
        // One file's.
        let odd = read(root, &now("odd.txt"), 10, &[], 4).unwrap();
        assert_eq!(subjects(&odd), ["Commit 5", "Commit 3", "Commit 1"]);
        assert_eq!(odd.commits[0].path, "odd.txt");
        // A new commit: read again from the top.
        std::fs::write(root.join("all.txt"), "six\n").unwrap();
        git(root, &["commit", "-qam", "Commit 6"]);
        let moved = read(root, &now("all.txt"), 2, std::slice::from_ref(&first), 5).unwrap();
        assert_eq!(subjects(&moved), ["Commit 6", "Commit 5"]);

        // The actions: the app asks, the connector answers.
        let hub = Hub::in_memory().unwrap();
        let ask = GitHistoryAction::Ask { root: root.into(), of: now("all.txt"), want: 2 };
        let connector = Actor::Connector { name: crate::git_data::CONNECTOR.into() };
        let answer = |want, result| GitHistoryAction::Read { root: root.into(), of: now("all.txt"), want, result };
        assert!(hub.apply(&connector, &ask).is_err());
        hub.apply(&Actor::App, &ask).unwrap();
        assert_eq!(hub.read(requests).unwrap().len(), 1);
        let read_it = answer(2, Ok(Box::new(moved.clone())));
        assert!(hub.apply(&Actor::App, &read_it).is_err());
        // Asked deeper meanwhile: the request stays.
        hub.apply(&Actor::App, &GitHistoryAction::Ask { root: root.into(), of: now("all.txt"), want: 4 }).unwrap();
        hub.apply(&connector, &read_it).unwrap();
        assert_eq!(hub.read(requests).unwrap()[0].want, 4);
        assert_eq!(hub.read(|read| history(read, root, &now("all.txt"))).unwrap().unwrap().commits.len(), 2);
        hub.apply(
            &connector,
            &answer(4, Ok(Box::new(read(root, &now("all.txt"), 4, std::slice::from_ref(&moved), 6).unwrap()))),
        )
        .unwrap();
        assert_eq!(hub.read(requests).unwrap(), []);
        assert_eq!(hub.read(|read| history(read, root, &now("all.txt"))).unwrap().unwrap().commits.len(), 4);
        // A failure stays with its request.
        hub.apply(&Actor::App, &ask).unwrap();
        hub.apply(&connector, &answer(2, Err("gone".into()))).unwrap();
        assert_eq!(hub.read(requests).unwrap(), []);
        let failed = hub.read(|read| request(read, root, &now("all.txt"))).unwrap().unwrap();
        assert_eq!(failed.failed.as_deref(), Some("gone"));
    }

    fn id_of(root: &Path, rev: &str) -> String {
        Repo::discover(root).unwrap().resolve(rev).unwrap()
    }

    #[test]
    fn a_file_thats_gone_starts_from_the_commit_it_was_opened_from() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        git(root, &["init", "-q", "-b", "main"]);
        let commit = |message: &str| {
            git(root, &["add", "-A"]);
            git(root, &["commit", "-qm", message]);
        };
        std::fs::write(root.join("old.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        commit("Start");
        git(root, &["mv", "old.txt", "new.txt"]);
        commit("Rename");
        std::fs::write(root.join("new.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        commit("Extend");
        std::fs::remove_file(root.join("new.txt")).unwrap();
        std::fs::write(root.join("other.txt"), "x\n").unwrap();
        commit("Remove");
        let from = |path: &str, rev: &str| HistoryOf { path: path.into(), from: Some(id_of(root, rev)) };
        let listed = |of: &HistoryOf| {
            let history = read(root, of, 10, &[], 1).unwrap();
            assert_eq!(history.from, of.from);
            history.commits.into_iter().map(|commit| (commit.subject, commit.path)).collect::<Vec<_>>()
        };
        let named = |all: &[(&str, &str)]| all.iter().map(|(a, b)| ((*a).into(), (*b).into())).collect::<Vec<_>>();
        let before = [("Extend", "new.txt"), ("Rename", "new.txt"), ("Start", "old.txt")];
        // From the commit that removed it, across the rename, each with the name it had then.
        assert_eq!(listed(&from("new.txt", "HEAD")), named(&[&[("Remove", "new.txt")][..], &before].concat()));
        // From one before that, and by its name before the rename.
        assert_eq!(listed(&from("new.txt", "HEAD~1")), named(&before));
        assert_eq!(listed(&from("old.txt", "HEAD~3")), named(&before[2..]));
        // Nothing read from a page on.
        let of = from("new.txt", "HEAD~1");
        let first = read(root, &of, 1, &[], 1).unwrap();
        assert!(first.more);
        assert_eq!(read(root, &of, 9, &[first], 2).unwrap().commits.len(), 3);
    }

    #[test]
    fn a_file_thats_still_there_starts_at_head_and_reaches_the_commit_it_was_opened_from() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        git(root, &["init", "-q", "-b", "main"]);
        for n in 1..=6 {
            std::fs::write(root.join("a.txt"), format!("{n}\n")).unwrap();
            git(root, &["add", "-A"]);
            git(root, &["commit", "-qm", &format!("Commit {n}")]);
        }
        git(root, &["checkout", "-qb", "side", "HEAD~2"]);
        std::fs::write(root.join("a.txt"), "side\n").unwrap();
        git(root, &["commit", "-qam", "Aside"]);
        git(root, &["checkout", "-q", "main"]);

        let old = HistoryOf { path: "a.txt".into(), from: Some(id_of(root, "HEAD~3")) };
        let from_head = read(root, &old, 2, &[], 1).unwrap();
        assert_eq!(from_head.from, None);
        assert_eq!(from_head.commits.last().unwrap().subject, "Commit 3");
        assert!(from_head.more);
        // On another branch, its own way there.
        let aside = HistoryOf { path: "a.txt".into(), from: Some(id_of(root, "side")) };
        let own = read(root, &aside, 2, &[from_head], 2).unwrap();
        assert_eq!(own.commits.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["Aside", "Commit 4"]);

        // Kept apart from the one from HEAD, until that has the commit too.
        let hub = Hub::in_memory().unwrap();
        let connector = Actor::Connector { name: crate::git_data::CONNECTOR.into() };
        let answer = |of: &HistoryOf, history: GitHistory| {
            hub.apply(&Actor::App, &GitHistoryAction::Ask { root: root.into(), of: of.clone(), want: 2 }).unwrap();
            let result = Ok(Box::new(history));
            let read = GitHistoryAction::Read { root: root.into(), of: of.clone(), want: 2, result };
            hub.apply(&connector, &read).unwrap();
            assert_eq!(hub.read(requests).unwrap(), []);
        };
        let shown = |of: &HistoryOf| hub.read(|read| history(read, root, of)).unwrap().unwrap();
        answer(&now("a.txt"), read(root, &now("a.txt"), 2, &[], 3).unwrap());
        answer(&aside, own.clone());
        assert_eq!(shown(&aside), own);
        assert_eq!(shown(&now("a.txt")).commits[0].subject, "Commit 6");
        git(root, &["merge", "-q", "-s", "ours", "-m", "Merge", "side"]);
        answer(&aside, read(root, &aside, 2, &hub.read(all).unwrap(), 4).unwrap());
        assert_eq!(hub.read(all).unwrap().len(), 1);
        assert!(shown(&aside).commits.iter().any(|commit| commit.subject == "Aside"));

        // The oldest go once there are too many.
        for n in 0..KEPT {
            let of = now(&format!("{n}.txt"));
            answer(&of, GitHistory { path: of.path.clone(), at: 10, commits: Vec::new(), from: None, ..own.clone() });
        }
        assert_eq!(hub.read(all).unwrap().len(), KEPT);
        assert_eq!(hub.read(|read| history(read, root, &now("a.txt"))).unwrap(), None);
    }
}
