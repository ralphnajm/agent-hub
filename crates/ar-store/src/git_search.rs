//! The search of a repo's commits, over its graph in Repos: a [`GitSearch`]
//! per repo in `hub.db`, what's searched for and what was found. The view
//! asks ([`SearchAction::Ask`]); the `git_graph` connector searches
//! ([`read`]) and answers ([`SearchAction::Read`]). There's one at a time: a
//! new query takes the place of the one before, whose answer then counts for
//! nothing, and the connector ends its git process ([`is_wanted`]).

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use ar_repo::git::Repo;
use ar_repo::grep::Running;
use ar_repo::refs;
use ar_repo::search::{self, By};

use crate::git_history::{HistoryCommit, listed};

/// The most commits a search finds.
pub const LIMIT: usize = 500;

/// The commits a search found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    /// Newest first, after those whose id it is. By path, each with the first of its paths that matched.
    pub commits: Vec<HistoryCommit>,
    /// Whether there are more than these.
    pub more: bool,
}

/// The search of a repo's commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSearch {
    pub root: PathBuf,
    pub query: String,
    pub by: By,
    /// Names the commits it was asked of (`ar_repo::refs::Tips::hash`).
    pub tips: String,
    /// Whether the connector has yet to answer.
    pub waiting: bool,
    /// What it found; while it waits, in the commits there were before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<Found>,
    /// Why the connector couldn't search, when it couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

impl Entity for GitSearch {
    const KIND: &'static str = "git_search";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

impl GitSearch {
    /// Whether it's of `query`.
    pub fn is_of(&self, query: &str, by: By) -> bool {
        self.query == query && self.by == by
    }
}

/// The search of `root`, if there's one.
pub fn search(read: &Reader<'_>, root: &Path) -> Result<Option<GitSearch>, Error> {
    read.get::<GitSearch>(&root.display().to_string())
}

/// The searches waiting for an answer.
pub fn waiting(read: &Reader<'_>) -> Result<Vec<GitSearch>, Error> {
    Ok(read.all::<GitSearch>()?.into_iter().filter(|search| search.waiting).collect())
}

/// Whether what `asked` searches for is still what its repo's search is.
pub fn is_wanted(read: &Reader<'_>, asked: &GitSearch) -> Result<bool, Error> {
    Ok(search(read, &asked.root)?.is_some_and(|now| now.waiting && now.is_of(&asked.query, asked.by)))
}

/// Carries out `asked`: the connector's alone. None if `running` was stopped.
pub fn read(asked: &GitSearch, running: &Running) -> Result<Option<Found>> {
    let repo = Repo::discover(&asked.root)?;
    let tips = refs::read_tips(&repo)?;
    let found = search::search(&repo, &tips, &asked.query, asked.by, LIMIT, running)?;
    Ok(found.map(|found| Found {
        commits: found.commits.into_iter().map(|(commit, path)| listed(commit, path)).collect(),
        more: found.more,
    }))
}

/// The changes to the searches.
#[derive(Debug, Clone)]
pub enum SearchAction {
    /// Has the connector search the commits of `root`, in place of what it searched for before.
    Ask { root: PathBuf, query: String, by: By, tips: String },
    /// Ends the search of `root`, and forgets what it found.
    Stop { root: PathBuf },
    /// What the connector found for `asked`, or why it couldn't search.
    Read { asked: GitSearch, result: Result<Found, String> },
}

impl Action for SearchAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Ask { .. } => "git.ask_search",
            Self::Stop { .. } => "git.stop_search",
            Self::Read { .. } => "git.read_search",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let stored = |err: Error| Refused::Invalid(err.to_string());
        let allowed = match self {
            Self::Ask { .. } | Self::Stop { .. } => matches!(tx.actor(), Actor::Operator | Actor::App),
            Self::Read { .. } => {
                matches!(tx.actor(), Actor::Connector { name } if name == crate::git_graph::CONNECTOR)
            }
        };
        if !allowed {
            return Err(Refused::NotAllowed(
                "Only the app searches commits, and only the git connector answers".into(),
            ));
        }
        match self {
            Self::Ask { root, query, by, tips } => {
                let kept = search(&tx.read(), root).map_err(stored)?.filter(|kept| kept.is_of(query, *by));
                // Asked already, of the same commits.
                if kept.as_ref().is_some_and(|kept| kept.tips == *tips && kept.failed.is_none()) {
                    return Ok(());
                }
                tx.put(&GitSearch {
                    root: root.clone(),
                    query: query.clone(),
                    by: *by,
                    tips: tips.clone(),
                    waiting: true,
                    found: kept.and_then(|kept| kept.found),
                    failed: None,
                });
            }
            Self::Stop { root } => {
                if search(&tx.read(), root).map_err(stored)?.is_some() {
                    tx.delete::<GitSearch>(&root.display().to_string());
                }
            }
            Self::Read { asked, result } => {
                let now = search(&tx.read(), &asked.root).map_err(stored)?;
                let Some(now) = now.filter(|now| now.waiting && now.is_of(&asked.query, asked.by)) else {
                    return Ok(());
                };
                let (found, failed) = match result {
                    Ok(found) => (Some(found.clone()), None),
                    Err(failed) => (None, Some(failed.clone())),
                };
                // The commits moved as it searched: it searches again.
                let waiting = now.tips != asked.tips;
                tx.put(&GitSearch { waiting, found, failed: failed.filter(|_| !waiting), ..now });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::Hub;

    use super::*;

    #[test]
    fn an_answer_counts_only_for_the_query_it_was_asked() {
        let hub = Hub::in_memory().unwrap();
        let root = PathBuf::from("/work/demo");
        let connector = Actor::Connector { name: crate::git_graph::CONNECTOR.into() };
        let ask = |query: &str, by, tips: &str| {
            let action = SearchAction::Ask { root: root.clone(), query: query.into(), by, tips: tips.into() };
            assert!(hub.apply(&connector, &action).is_err());
            hub.apply(&Actor::App, &action).unwrap().changes.changes.len()
        };
        let commit = HistoryCommit {
            id: "ab".into(),
            author: "Ada".into(),
            email: String::new(),
            time: 1,
            subject: "Fix".into(),
            path: String::new(),
        };
        let found = Found { commits: vec![commit], more: false };
        let answer = |asked: &GitSearch, result| {
            let action = SearchAction::Read { asked: asked.clone(), result };
            assert!(hub.apply(&Actor::App, &action).is_err());
            hub.apply(&connector, &action).unwrap();
        };
        let kept = || hub.read(|read| search(read, &root)).unwrap().unwrap();
        let wanted = |asked: &GitSearch| hub.read(|read| is_wanted(read, asked)).unwrap();

        ask("fi", By::Text, "a");
        let first = kept();
        ask("fix", By::Text, "a");
        assert!(!wanted(&first));
        answer(&first, Ok(found.clone()));
        assert_eq!((kept().query.as_str(), kept().waiting, kept().found), ("fix", true, None));
        // By path it's another search too.
        let text = kept();
        ask("fix", By::Path, "a");
        answer(&text, Ok(found.clone()));
        assert_eq!(kept().found, None);

        let path = kept();
        assert!(wanted(&path));
        answer(&path, Ok(found.clone()));
        assert_eq!((kept().waiting, kept().found.as_ref()), (false, Some(&found)));
        assert_eq!(ask("fix", By::Path, "a"), 0);
        // In newer commits, what was found stays until the answer; moved again meanwhile, it searches again.
        ask("fix", By::Path, "b");
        let again = kept();
        assert_eq!((again.waiting, again.found.as_ref()), (true, Some(&found)));
        ask("fix", By::Path, "c");
        assert!(wanted(&again));
        answer(&again, Ok(Found::default()));
        assert_eq!((kept().waiting, kept().found), (true, Some(Found::default())));
        answer(&kept(), Err("gone".into()));
        assert_eq!((kept().waiting, kept().found, kept().failed.as_deref()), (false, None, Some("gone")));
        // Asked again after a failure, it tries again; ended, nothing is left.
        assert_eq!(ask("fix", By::Path, "c"), 1);
        let ended = kept();
        hub.apply(&Actor::App, &SearchAction::Stop { root: root.clone() }).unwrap();
        answer(&ended, Ok(found));
        assert_eq!(hub.read(|read| search(read, &root)).unwrap(), None);
    }
}
