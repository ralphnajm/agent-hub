//! A file's commit history, as Repos' history panel lists it (a repo's own is
//! its graph, `git_graph`).
//! What the panel lists is in `hub.db` (a [`GitHistory`] per repo and file:
//! the commits read so far, newest first); the panel never runs git. It asks
//! for a page ([`GitHistoryAction::Ask`], a [`HistoryRequest`]) and the git
//! connector reads it ([`read`]) and answers ([`GitHistoryAction::Read`]),
//! reading it again when the repo's `HEAD` moved. What a commit changed is
//! `git_content`'s.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use ar_repo::git::Repo;

/// How many commits a page has: the first read, and each one scrolling asks for.
pub const PAGE: usize = 100;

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
        history_id(&self.root, &self.path)
    }
}

fn history_id(root: &Path, path: &str) -> String {
    format!("{}\n{path}", root.display())
}

/// A page of history to read, until the connector has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRequest {
    pub root: PathBuf,
    pub path: String,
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
        history_id(&self.root, &self.path)
    }
}

/// The history of `path` in `root`, if read.
pub fn history(read: &Reader<'_>, root: &Path, path: &str) -> Result<Option<GitHistory>, Error> {
    read.get::<GitHistory>(&history_id(root, path))
}

/// The request for that history, while it waits or failed.
pub fn request(read: &Reader<'_>, root: &Path, path: &str) -> Result<Option<HistoryRequest>, Error> {
    read.get::<HistoryRequest>(&history_id(root, path))
}

/// The requests waiting to be read.
pub fn requests(read: &Reader<'_>) -> Result<Vec<HistoryRequest>, Error> {
    Ok(read.all::<HistoryRequest>()?.into_iter().filter(|request| request.failed.is_none()).collect())
}

/// Every history kept.
pub fn all(read: &Reader<'_>) -> Result<Vec<GitHistory>, Error> {
    read.all::<GitHistory>()
}

/// Reads the history `want` commits deep: the git connector's alone. With
/// `kept` read at the same `HEAD`, it reads only what comes after it.
pub fn read(root: &Path, path: &str, want: usize, kept: Option<&GitHistory>, at: i64) -> Result<GitHistory> {
    let repo = Repo::discover(root)?;
    let head = repo.head();
    let append = kept.filter(|kept| kept.head == head && kept.more && kept.commits.len() < want);
    let (skip, mut commits) = append.map_or((0, Vec::new()), |kept| (kept.commits.len(), kept.commits.clone()));
    // One more than wanted says whether there's more.
    let limit = want.saturating_sub(skip).max(1) + 1;
    let page = repo.file_log(path, skip, limit)?.into_iter().map(|(commit, at)| of(commit, at));
    let page: Vec<HistoryCommit> = page.collect();
    let more = page.len() == limit;
    commits.extend(page.into_iter().take(limit - 1));
    Ok(GitHistory { root: root.to_path_buf(), path: path.to_owned(), head, commits, more, at })
}

fn of(commit: ar_repo::git::Commit, path: String) -> HistoryCommit {
    HistoryCommit {
        id: commit.id,
        author: commit.author,
        email: commit.email,
        time: commit.time,
        subject: commit.subject,
        path,
    }
}

/// The changes to the histories.
#[derive(Debug, Clone)]
pub enum GitHistoryAction {
    /// Asks the git connector for the history of `path` in `root`, `want` commits deep.
    Ask { root: PathBuf, path: String, want: usize },
    /// What the connector read for a request of `want` commits, or why it couldn't.
    Read { root: PathBuf, path: String, want: usize, result: Result<Box<GitHistory>, String> },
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
            Self::Ask { root, path, want } => {
                if !matches!(tx.actor(), Actor::Operator | Actor::App) {
                    return Err(Refused::NotAllowed("Only the app asks for a history".into()));
                }
                let id = history_id(root, path);
                let asked = tx.read().get::<HistoryRequest>(&id).map_err(|err| Refused::Invalid(err.to_string()))?;
                // Asking for what waits already changes nothing; asking again after a failure tries again.
                let want = asked.filter(|asked| asked.failed.is_none()).map_or(*want, |asked| asked.want.max(*want));
                tx.put(&HistoryRequest { root: root.clone(), path: path.clone(), want, at: tx.now(), failed: None });
            }
            Self::Read { root, path, want, result } => {
                if !matches!(tx.actor(), Actor::Connector { name } if name == crate::git_data::CONNECTOR) {
                    return Err(Refused::NotAllowed("Only the git connector says what it read".into()));
                }
                let id = history_id(root, path);
                let read = tx.read();
                let asked = read.get::<HistoryRequest>(&id).map_err(|err| Refused::Invalid(err.to_string()))?;
                let kept = read.get::<GitHistory>(&id).map_err(|err| Refused::Invalid(err.to_string()))?;
                match result {
                    Ok(history) => {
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

        let first = read(root, "all.txt", 2, None, 1).unwrap();
        assert_eq!(subjects(&first), ["Commit 5", "Commit 4"]);
        assert!(first.more);
        // Deeper, at the same head: what comes after is appended.
        let deeper = read(root, "all.txt", 4, Some(&first), 2).unwrap();
        assert_eq!(subjects(&deeper), ["Commit 5", "Commit 4", "Commit 3", "Commit 2"]);
        let all = read(root, "all.txt", 10, Some(&deeper), 3).unwrap();
        assert_eq!(all.commits.len(), 5);
        assert!(!all.more);
        // One file's.
        let odd = read(root, "odd.txt", 10, None, 4).unwrap();
        assert_eq!(subjects(&odd), ["Commit 5", "Commit 3", "Commit 1"]);
        assert_eq!(odd.commits[0].path, "odd.txt");
        // A new commit: read again from the top.
        std::fs::write(root.join("all.txt"), "six\n").unwrap();
        git(root, &["commit", "-qam", "Commit 6"]);
        let moved = read(root, "all.txt", 2, Some(&first), 5).unwrap();
        assert_eq!(subjects(&moved), ["Commit 6", "Commit 5"]);

        // The actions: the app asks, the connector answers.
        let hub = Hub::in_memory().unwrap();
        let ask = GitHistoryAction::Ask { root: root.into(), path: "all.txt".into(), want: 2 };
        let connector = Actor::Connector { name: crate::git_data::CONNECTOR.into() };
        let answer = |want, result| GitHistoryAction::Read { root: root.into(), path: "all.txt".into(), want, result };
        assert!(hub.apply(&connector, &ask).is_err());
        hub.apply(&Actor::App, &ask).unwrap();
        assert_eq!(hub.read(requests).unwrap().len(), 1);
        let read_it = answer(2, Ok(Box::new(moved.clone())));
        assert!(hub.apply(&Actor::App, &read_it).is_err());
        // Asked deeper meanwhile: the request stays.
        hub.apply(&Actor::App, &GitHistoryAction::Ask { root: root.into(), path: "all.txt".into(), want: 4 }).unwrap();
        hub.apply(&connector, &read_it).unwrap();
        assert_eq!(hub.read(requests).unwrap()[0].want, 4);
        assert_eq!(hub.read(|read| history(read, root, "all.txt")).unwrap().unwrap().commits.len(), 2);
        hub.apply(&connector, &answer(4, Ok(Box::new(read(root, "all.txt", 4, Some(&moved), 6).unwrap())))).unwrap();
        assert_eq!(hub.read(requests).unwrap(), []);
        assert_eq!(hub.read(|read| history(read, root, "all.txt")).unwrap().unwrap().commits.len(), 4);
        // A failure stays with its request.
        hub.apply(&Actor::App, &ask).unwrap();
        hub.apply(&connector, &answer(2, Err("gone".into()))).unwrap();
        assert_eq!(hub.read(requests).unwrap(), []);
        let failed = hub.read(|read| request(read, root, "all.txt")).unwrap().unwrap();
        assert_eq!(failed.failed.as_deref(), Some("gone"));
    }
}
