//! Fetching the remotes of a repo listed in Repos, on its button or by itself
//! while its graph is on screen. The app asks ([`FetchAction::Ask`],
//! [`FetchAction::AskDue`], a [`FetchRequest`] per repo); the `git_fetch`
//! connector, apart from the others so a slow network holds up none of them,
//! runs each fetch ([`fetch`]) and says how it went ([`FetchAction::Fetched`],
//! a [`RemoteFetch`] per remote). What moved is read by the git connector, as
//! after a fetch in a terminal.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use ar_repo::fetch::Tracking;
use ar_repo::git::Repo;
use ar_repo::refs::{Refs, Remote, RemoteBranch};

/// The connector's name.
pub const CONNECTOR: &str = "git_fetch";

/// How old a remote's last fetch is when it's fetched again by itself, in seconds.
pub const EVERY: i64 = 5 * 60;

/// The longest a fetch may take.
pub const LIMIT: Duration = Duration::from_mins(2);

/// How the app's last fetch of a remote went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFetch {
    pub root: PathBuf,
    pub remote: String,
    /// When one last worked (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<i64>,
    /// Why the last one didn't. It isn't fetched by itself again until one works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its branches here that it no longer had, with the commits they were on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gone: BTreeMap<String, String>,
}

/// No ref's name, so no remote's, has a colon.
fn fetch_id(root: &Path, remote: &str) -> String {
    format!("{}:{remote}", root.display())
}

impl Entity for RemoteFetch {
    const KIND: &'static str = "remote_fetch";
    fn id(&self) -> String {
        fetch_id(&self.root, &self.remote)
    }
}

/// The remotes of a repo to fetch, each until it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchRequest {
    pub root: PathBuf,
    pub remotes: BTreeSet<String>,
}

impl Entity for FetchRequest {
    const KIND: &'static str = "fetch_request";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

/// Whether a repo is fetched by itself while its graph is on screen: without a row, it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoFetch {
    pub root: PathBuf,
    pub on: bool,
}

impl Entity for AutoFetch {
    const KIND: &'static str = "auto_fetch";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

/// How the remotes of a repo stand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fetches {
    /// By remote.
    pub last: BTreeMap<String, RemoteFetch>,
    /// Those being fetched.
    pub waiting: BTreeSet<String>,
    pub auto: bool,
}

impl Fetches {
    /// The kinds it's read from.
    pub const KINDS: &[&str] = &[RemoteFetch::KIND, FetchRequest::KIND, AutoFetch::KIND];

    pub fn of(read: &Reader<'_>, root: &Path) -> Result<Self, Error> {
        let id = root.display().to_string();
        let last = read.all::<RemoteFetch>()?.into_iter().filter(|fetch| fetch.root == root);
        Ok(Self {
            last: last.map(|fetch| (fetch.remote.clone(), fetch)).collect(),
            waiting: read.get::<FetchRequest>(&id)?.map_or_default(|request| request.remotes),
            auto: read.get::<AutoFetch>(&id)?.is_none_or(|auto| auto.on),
        })
    }

    pub fn error(&self, remote: &str) -> Option<&str> {
        self.last.get(remote)?.error.as_deref()
    }

    /// When `remote` was last fetched, here or in a terminal.
    pub fn fetched_at(&self, remote: &Remote) -> Option<i64> {
        self.last.get(&remote.name).and_then(|last| last.fetched_at).max(remote.fetched_at)
    }

    /// Whether `branch` was no longer on `remote` when it was last fetched. One that moved since
    /// (pushed again, say) is there.
    pub fn is_gone(&self, remote: &str, branch: &RemoteBranch) -> bool {
        self.last.get(remote).is_some_and(|last| last.gone.get(&branch.name) == Some(&branch.commit))
    }

    /// The remotes of `refs` to fetch by themselves at `now`.
    pub fn due(&self, refs: &Refs, now: i64) -> BTreeSet<String> {
        let due = |remote: &&Remote| {
            !self.waiting.contains(&remote.name)
                && self.error(&remote.name).is_none()
                && self.fetched_at(remote).is_none_or(|at| now - at >= EVERY)
        };
        let remotes = fetchable(refs).filter(|_| self.auto);
        remotes.filter(due).map(|remote| remote.name.clone()).collect()
    }
}

/// The remotes of `refs` whose branches can be fetched.
pub fn fetchable(refs: &Refs) -> impl Iterator<Item = &Remote> {
    refs.remotes.iter().filter(|remote| remote.url.is_some() && remote.tracking == Tracking::Branches)
}

/// The fetches waiting: the connector's.
pub fn requests(read: &Reader<'_>) -> Result<Vec<FetchRequest>, Error> {
    read.all::<FetchRequest>()
}

/// Fetches `remote` of the repo at `root`, in `limit` at most: the connector's alone. The answer
/// is for [`FetchAction::Fetched`]; none when it was stopped.
pub fn fetch(
    root: &Path,
    remote: &str,
    limit: Duration,
    stopping: &dyn Fn() -> bool,
) -> Option<Result<Option<BTreeMap<String, String>>, String>> {
    let Ok(repo) = Repo::discover(root) else { return Some(Err("Its folder isn't in a Git repo".into())) };
    let stopped = Cell::new(false);
    let result = ar_repo::fetch::fetch(&repo, remote, &|command| {
        let output = ar_agents::supervisor::run_command(command, limit, stopping);
        stopped.set(stopped.get() || (output.is_err() && stopping()));
        output
    });
    (!stopped.get()).then_some(result)
}

/// The changes to what's fetched.
#[derive(Debug, Clone)]
pub enum FetchAction {
    /// Fetches every remote of `root` that can be.
    Ask { root: PathBuf },
    /// Fetches those of `root` last fetched a while ago, unless that's off.
    AskDue { root: PathBuf },
    /// Whether `root` is fetched by itself.
    SetAuto { root: PathBuf, on: bool },
    /// How the connector's fetch of `remote` went: its branches here that it no longer has (none
    /// when it couldn't be asked), or why it failed.
    Fetched { root: PathBuf, remote: String, result: Result<Option<BTreeMap<String, String>>, String> },
}

impl Action for FetchAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Ask { .. } => "git.ask_fetch",
            Self::AskDue { .. } => "git.ask_due_fetch",
            Self::SetAuto { .. } => "git.set_auto_fetch",
            Self::Fetched { .. } => "git.fetched",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let stored = |err: Error| Refused::Invalid(err.to_string());
        let allowed = match self {
            Self::Fetched { .. } => matches!(tx.actor(), Actor::Connector { name } if name == CONNECTOR),
            _ => matches!(tx.actor(), Actor::Operator | Actor::App),
        };
        if !allowed {
            return Err(Refused::NotAllowed("Only the app asks for a fetch, and only its connector answers".into()));
        }
        match self {
            Self::Ask { root } | Self::AskDue { root } => {
                let Some(kept) = crate::git_refs::refs(&tx.read(), root).map_err(stored)? else { return Ok(()) };
                let fetches = Fetches::of(&tx.read(), root).map_err(stored)?;
                let wanted = match self {
                    Self::AskDue { .. } => fetches.due(&kept.refs, tx.now()),
                    _ => fetchable(&kept.refs).map(|remote| remote.name.clone()).collect(),
                };
                if !wanted.is_subset(&fetches.waiting) {
                    let remotes = wanted.into_iter().chain(fetches.waiting).collect();
                    tx.put(&FetchRequest { root: root.clone(), remotes });
                }
            }
            Self::SetAuto { root, on } => tx.put(&AutoFetch { root: root.clone(), on: *on }),
            Self::Fetched { root, remote, result } => {
                let last = tx.read().get::<RemoteFetch>(&fetch_id(root, remote)).map_err(stored)?;
                let (before, known) = last.map_or_default(|last| (last.fetched_at, last.gone));
                let (fetched_at, error, gone) = match result {
                    Ok(gone) => (Some(tx.now()), None, gone.clone().unwrap_or(known)),
                    Err(error) => (before, Some(error.clone()), known),
                };
                tx.put(&RemoteFetch { root: root.clone(), remote: remote.clone(), fetched_at, error, gone });
                let id = root.display().to_string();
                if let Some(mut request) = tx.read().get::<FetchRequest>(&id).map_err(stored)? {
                    request.remotes.remove(remote);
                    if request.remotes.is_empty() {
                        tx.delete::<FetchRequest>(&id);
                    } else {
                        tx.put(&request);
                    }
                }
                // What moved is read, also where no watch sees it. Some may have, however it ended.
                tx.put(&crate::git_data::GitRequest { folder: root.clone(), at: tx.now() });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Instant;

    use ar_data::Hub;

    use super::*;
    use crate::git_refs::ReadRefs;

    fn connector(name: &str) -> Actor {
        Actor::Connector { name: name.into() }
    }

    fn remote(name: &str, tracking: Tracking) -> Remote {
        Remote { tracking, ..Remote::new(name, Some("/srv/demo".into())) }
    }

    #[test]
    fn a_remote_is_due_after_a_while_and_not_after_an_error() {
        let hub = Hub::in_memory().unwrap();
        let root = PathBuf::from("/work/demo");
        let refs = Refs {
            remotes: vec![
                remote("origin", Tracking::Branches),
                remote("copy", Tracking::Mirror),
                Remote { fetched_at: Some(i64::MAX), ..remote("terminal", Tracking::Branches) },
            ],
            ..Refs::default()
        };
        let read = ReadRefs { root: root.clone(), refs: Some(refs.clone()) };
        hub.apply(&connector(crate::git_data::CONNECTOR), &read).unwrap();
        let fetches = || hub.read(|read| Fetches::of(read, &root)).unwrap();
        let names = |names: &[&str]| -> BTreeSet<String> { names.iter().map(|name| (*name).to_owned()).collect() };
        let apply = |action| hub.apply(&Actor::App, &action).unwrap().changes.changes.len();
        let answer = |remote: &str, result| {
            let action = FetchAction::Fetched { root: root.clone(), remote: remote.into(), result };
            assert!(hub.apply(&Actor::App, &action).is_err());
            hub.apply(&connector(CONNECTOR), &action).unwrap();
        };

        // Off, nothing is asked for by itself; on, only what's due.
        apply(FetchAction::SetAuto { root: root.clone(), on: false });
        assert_eq!(apply(FetchAction::AskDue { root: root.clone() }), 0);
        apply(FetchAction::SetAuto { root: root.clone(), on: true });
        assert_eq!(apply(FetchAction::AskDue { root: root.clone() }), 1);
        assert_eq!(fetches().waiting, names(&["origin"]));
        assert_eq!(apply(FetchAction::AskDue { root: root.clone() }), 0);
        // The button fetches every one that can be, with what waits already.
        apply(FetchAction::Ask { root: root.clone() });
        assert_eq!(fetches().waiting, names(&["origin", "terminal"]));

        let gone = BTreeMap::from([("old".to_owned(), "a".to_owned())]);
        answer("origin", Ok(Some(gone.clone())));
        assert_eq!(fetches().waiting, names(&["terminal"]));
        answer("terminal", Ok(None));
        assert_eq!(hub.read(requests).unwrap(), []);
        let at = fetches().fetched_at(&refs.remotes[0]).unwrap();
        assert_eq!(fetches().due(&refs, at + EVERY - 1), names(&[]));
        assert_eq!(fetches().due(&refs, at + EVERY), names(&["origin"]));

        // An error stops it until a fetch works, and keeps what was known.
        answer("origin", Err("Couldn't reach origin".into()));
        let after = fetches();
        assert_eq!(after.due(&refs, at + EVERY), names(&[]));
        assert_eq!(after.error("origin"), Some("Couldn't reach origin"));
        assert_eq!(after.fetched_at(&refs.remotes[0]), Some(at));
        let branch = |commit: &str| RemoteBranch { name: "old".into(), commit: commit.into(), time: 1 };
        assert!(after.is_gone("origin", &branch("a")) && !after.is_gone("origin", &branch("b")));
        answer("origin", Ok(Some(BTreeMap::new())));
        assert!(fetches().error("origin").is_none() && !fetches().is_gone("origin", &branch("a")));
    }

    #[test]
    fn a_remote_that_hangs_ends_at_the_limit_and_its_password_is_kept_nowhere() {
        let dir = tempfile::tempdir().unwrap();
        let root = ar_repo::canonical(dir.path()).unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new("git").arg("-C").arg(&root).args(args).status().unwrap().success());
        };
        // It's connected to, and never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://ada:secret@{}/demo.git", listener.local_addr().unwrap());
        git(&["init", "-q"]);
        git(&["config", "http.proxy", ""]);
        git(&["remote", "add", "origin", &url]);
        let started = Instant::now();
        let result = fetch(&root, "origin", Duration::from_millis(500), &|| false).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(result, Err("Fetching origin took too long".to_owned()));
        assert_eq!(fetch(&root, "origin", LIMIT, &|| true), None);

        let hub = Hub::in_memory().unwrap();
        let refs = ar_repo::refs::read_at(&root).unwrap();
        hub.apply(&connector(crate::git_data::CONNECTOR), &ReadRefs { root: root.clone(), refs: Some(refs) }).unwrap();
        git(&["remote", "set-url", "origin", "http://ada:secret@127.0.0.1:1/demo.git"]);
        let result = fetch(&root, "origin", LIMIT, &|| false).unwrap();
        assert!(result.is_err());
        let action = FetchAction::Fetched { root: root.clone(), remote: "origin".into(), result };
        hub.apply(&connector(CONNECTOR), &action).unwrap();
        let kept = hub.read(|read| Fetches::of(read, &root)).unwrap();
        let refs = hub.read(|read| crate::git_refs::refs(read, &root)).unwrap().unwrap();
        assert!(!format!("{kept:?}{refs:?}").contains("secret"));
    }
}
