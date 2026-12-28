//! What isn't committed in a repo, while Repos shows it: the files in
//! conflict, staged and changed since ([`WorkingTree`], in `hub.db`), and what
//! changed in the one open ([`WorkingDiff`], whose lines are in the cache of
//! git content, only the last ones read). The view asks as it opens and as
//! files change ([`WorkingAction::Ask`], a [`WorkingRequest`] per repo); the
//! `git_working` connector reads it, not too often, and answers. Nothing here
//! writes to the repo.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use ar_data::ui_state::WorkArea;
use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use ar_repo::commit::FilePatch;
use ar_repo::git::Repo;
use ar_repo::working::{self, Part, Working};

/// The connector's name.
pub const CONNECTOR: &str = "git_working";

/// A file whose diff is open: where it stands, and its path from the top of the repo.
pub type OpenFile = (WorkArea, String);

/// What isn't committed in a repo, as last read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingTree {
    pub root: PathBuf,
    #[serde(flatten)]
    pub working: Working,
    /// When it was read (Unix seconds).
    pub at: i64,
}

impl Entity for WorkingTree {
    const KIND: &'static str = "working_tree";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

/// What changed in the file open last in a repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingDiff {
    pub root: PathBuf,
    pub file: OpenFile,
    /// Its name in the cache; none when nothing changed there any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Why it couldn't be read, when it couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

impl Entity for WorkingDiff {
    const KIND: &'static str = "working_diff";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

/// A repo to read again, until the connector has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingRequest {
    pub root: PathBuf,
    /// The file open, if one is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<OpenFile>,
    /// Counts the times it was asked, so one asked as it's read is read again.
    pub asked: u64,
    /// Why the connector couldn't read it, when it couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

impl Entity for WorkingRequest {
    const KIND: &'static str = "working_request";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

/// What isn't committed in `root`, if read.
pub fn tree(read: &Reader<'_>, root: &Path) -> Result<Option<WorkingTree>, Error> {
    read.get::<WorkingTree>(&root.display().to_string())
}

/// What changed in the file open last in `root`.
pub fn diff(read: &Reader<'_>, root: &Path) -> Result<Option<WorkingDiff>, Error> {
    read.get::<WorkingDiff>(&root.display().to_string())
}

/// The request for `root`, while it waits or failed.
pub fn request(read: &Reader<'_>, root: &Path) -> Result<Option<WorkingRequest>, Error> {
    read.get::<WorkingRequest>(&root.display().to_string())
}

/// The requests waiting to be read.
pub fn requests(read: &Reader<'_>) -> Result<Vec<WorkingRequest>, Error> {
    Ok(read.all::<WorkingRequest>()?.into_iter().filter(|request| request.failed.is_none()).collect())
}

/// Reads what isn't committed in the repo at `root`: the connector's alone.
pub fn read(root: &Path) -> Result<Working> {
    working::read(&Repo::discover(root)?, working::MOST)
}

/// A file's changes as the connector read them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadDiff {
    /// Their name in the cache; none when there are none.
    pub key: Option<String>,
    /// Whether they weren't there yet.
    pub written: bool,
}

/// Reads what changed in `file` of the repo at `root` into the cache `dir`, in place of what
/// `kept` has there: the connector's alone.
pub fn read_diff(dir: &Path, root: &Path, file: &OpenFile, kept: Option<&WorkingDiff>) -> Result<ReadDiff, String> {
    let (area, path) = file;
    let part = match area {
        WorkArea::Conflicted => Part::Conflicted,
        WorkArea::Staged => Part::Staged,
        WorkArea::Unstaged => Part::Unstaged,
    };
    let read = || -> Result<ReadDiff> {
        let Some(changes) = working::diff_of(&Repo::discover(root)?, part, path)? else {
            return Ok(ReadDiff { key: None, written: false });
        };
        let bytes = serde_json::to_vec(&changes)?;
        // Of this repo's alone, as it goes with it.
        let name = [root.as_os_str().as_encoded_bytes(), &bytes].join(&0);
        let key = format!("work-{}", ar_repo::hash::hex(&name));
        let written = !dir.join(&key).is_file();
        if written {
            crate::git_content::write(dir, &key, &bytes)?;
        }
        Ok(ReadDiff { key: Some(key), written })
    };
    let result = read().map_err(|err| format!("{err:#}"));
    let now = result.as_ref().ok().and_then(|read| read.key.as_ref());
    if let Some(before) = kept.and_then(|kept| kept.key.as_ref()).filter(|before| Some(*before) != now) {
        let _ = std::fs::remove_file(dir.join(before));
    }
    result
}

/// The changes `key` names, if the cache `dir` has them.
pub fn patch(dir: &Path, key: &str) -> Option<FilePatch> {
    serde_json::from_slice(&std::fs::read(dir.join(key)).ok()?).ok()
}

/// The changes to what isn't committed.
#[derive(Debug, Clone)]
pub enum WorkingAction {
    /// Asks the connector to read `root`, and what changed in `file` if one is open.
    Ask { root: PathBuf, file: Option<OpenFile> },
    /// What the connector read of `file`, or why it couldn't.
    Diff { root: PathBuf, file: OpenFile, result: Result<ReadDiff, String> },
    /// What the connector read for `request`, or why it couldn't.
    Read { request: WorkingRequest, result: Result<Working, String> },
}

impl Action for WorkingAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Ask { .. } => "git.ask_working",
            Self::Diff { .. } => "git.read_working_diff",
            Self::Read { .. } => "git.read_working",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let stored = |err: Error| Refused::Invalid(err.to_string());
        let allowed = match self {
            Self::Ask { .. } => matches!(tx.actor(), Actor::Operator | Actor::App),
            _ => matches!(tx.actor(), Actor::Connector { name } if name == CONNECTOR),
        };
        if !allowed {
            let why = "Only the app asks for uncommitted changes, and only their connector answers";
            return Err(Refused::NotAllowed(why.into()));
        }
        match self {
            Self::Ask { root, file } => {
                let waiting = request(&tx.read(), root).map_err(stored)?;
                let asked = waiting.map_or(0, |waiting| waiting.asked.wrapping_add(1));
                tx.put(&WorkingRequest { root: root.clone(), file: file.clone(), asked, failed: None });
            }
            Self::Diff { root, file, result } => {
                let kept = diff(&tx.read(), root).map_err(stored)?;
                let (key, failed) = match result {
                    Ok(read) => (read.key.clone(), None),
                    Err(failed) => (None, Some(failed.clone())),
                };
                let now = WorkingDiff { root: root.clone(), file: file.clone(), key, failed };
                // Written again after it was cleared: the view that missed it hears of it.
                if kept.as_ref() != Some(&now) || result.as_ref().is_ok_and(|read| read.written) {
                    tx.put(&now);
                }
            }
            Self::Read { request: answered, result } => {
                let waiting = request(&tx.read(), &answered.root).map_err(stored)?;
                // Asked again while it read: it reads again.
                let done = waiting.as_ref() == Some(answered);
                match result {
                    Ok(working) => {
                        let kept = tree(&tx.read(), &answered.root).map_err(stored)?;
                        // Nothing changed: nothing is written, so no view reads it again.
                        if !kept.is_some_and(|kept| kept.working == *working) {
                            let working = working.clone();
                            tx.put(&WorkingTree { root: answered.root.clone(), working, at: tx.now() });
                        }
                        if done {
                            tx.delete::<WorkingRequest>(&answered.id());
                        }
                    }
                    Err(failed) if done => {
                        tx.put(&WorkingRequest { failed: Some(failed.clone()), ..answered.clone() });
                    }
                    Err(_) => {}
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

    fn connector() -> Actor {
        Actor::Connector { name: CONNECTOR.into() }
    }

    #[test]
    fn one_asked_as_its_read_is_read_again_and_nothing_new_is_not_written() {
        let hub = Hub::in_memory().unwrap();
        let root = PathBuf::from("/work/demo");
        let ask = WorkingAction::Ask { root: root.clone(), file: None };
        assert!(hub.apply(&connector(), &ask).is_err());
        hub.apply(&Actor::App, &ask).unwrap();
        let first = hub.read(requests).unwrap().remove(0);
        hub.apply(&Actor::App, &ask).unwrap();
        let working = Working { files: 1, ..Working::default() };
        let read = |request| WorkingAction::Read { request, result: Ok(working.clone()) };
        assert!(hub.apply(&Actor::App, &read(first.clone())).is_err());
        hub.apply(&connector(), &read(first.clone())).unwrap();
        assert_eq!(hub.read(|read| tree(read, &root)).unwrap().unwrap().working, working);
        let second = hub.read(requests).unwrap().remove(0);
        assert_ne!(second, first);
        // The same again: only the request goes.
        assert_eq!(hub.apply(&connector(), &read(second)).unwrap().changes.changes.len(), 1);
        assert_eq!(hub.read(requests).unwrap(), []);
        // A failure stays with its request, until it's asked again.
        hub.apply(&Actor::App, &ask).unwrap();
        let third = hub.read(requests).unwrap().remove(0);
        hub.apply(&connector(), &WorkingAction::Read { request: third, result: Err("gone".into()) }).unwrap();
        assert_eq!(hub.read(requests).unwrap(), []);
        assert_eq!(hub.read(|read| request(read, &root)).unwrap().unwrap().failed.as_deref(), Some("gone"));
        hub.apply(&Actor::App, &ask).unwrap();
        assert_eq!(hub.read(requests).unwrap().len(), 1);
    }

    #[test]
    fn only_the_last_diff_read_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(std::process::Command::new("git").arg("-C").arg(root).args(["init", "-q"]).status().unwrap().success());
        let hub = Hub::in_memory().unwrap();
        let file = (WorkArea::Unstaged, "a.txt".to_owned());
        let changed = || {
            let kept = hub.read(|read| diff(read, root)).unwrap();
            let result = read_diff(cache.path(), root, &file, kept.as_ref());
            let action = WorkingAction::Diff { root: root.into(), file: file.clone(), result };
            !hub.apply(&connector(), &action).unwrap().changes.changes.is_empty()
        };
        let now = || hub.read(|read| diff(read, root)).unwrap().unwrap().key;
        let files = || std::fs::read_dir(cache.path()).unwrap().count();
        for text in ["one\n", "two\n"] {
            std::fs::write(root.join("a.txt"), text).unwrap();
            assert!(changed());
            assert!(patch(cache.path(), &now().unwrap()).unwrap().patch.contains(text));
            assert_eq!(files(), 1);
        }
        assert!(!changed());
        // Cleared meanwhile: it's there again, and said so.
        std::fs::remove_file(cache.path().join(now().unwrap())).unwrap();
        assert!(changed() && files() == 1);
        std::fs::remove_file(root.join("a.txt")).unwrap();
        assert!(changed());
        assert_eq!((now(), files()), (None, 0));
    }
}
