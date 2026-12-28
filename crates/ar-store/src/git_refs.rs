//! Each repo's branches, remotes, tags, worktrees and stashes, as the git
//! connector last read them ([`ar_repo::refs`]): with the repo's folder
//! (`git_data`), whenever that's asked for or its refs move. The views follow
//! the `git_refs` entities and never run git.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use ar_repo::refs::Refs;

/// A repo's refs as git last said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRefs {
    /// The repo's folder, as the app lists it.
    pub root: PathBuf,
    #[serde(flatten)]
    pub refs: Refs,
    /// When they were read (Unix seconds).
    pub at: i64,
}

impl Entity for GitRefs {
    const KIND: &'static str = "git_refs";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

/// The refs of the repo at `root`; none until they're read, or outside Git.
pub fn refs(read: &Reader<'_>, root: &Path) -> Result<Option<GitRefs>, Error> {
    read.get::<GitRefs>(&root.display().to_string())
}

/// What the git connector read of the refs of `root`; none when it isn't in a repository.
#[derive(Debug, Clone)]
pub struct ReadRefs {
    pub root: PathBuf,
    pub refs: Option<Refs>,
}

impl Action for ReadRefs {
    fn name(&self) -> &'static str {
        "git.read_refs"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !matches!(tx.actor(), Actor::Connector { name } if name == crate::git_data::CONNECTOR) {
            return Err(Refused::NotAllowed("Only the git connector says what git read".into()));
        }
        let kept = refs(&tx.read(), &self.root).map_err(|err| Refused::Invalid(err.to_string()))?;
        match &self.refs {
            // Nothing moved: nothing is written, so no view reads it again.
            Some(refs) if kept.as_ref().is_some_and(|kept| kept.refs == *refs) => {}
            Some(refs) => tx.put(&GitRefs { root: self.root.clone(), refs: refs.clone(), at: tx.now() }),
            None if kept.is_some() => tx.delete::<GitRefs>(&self.root.display().to_string()),
            None => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use ar_data::Hub;
    use ar_repo::refs::Head;

    use super::*;

    #[test]
    fn refs_are_written_as_they_move_and_go_with_the_repository() {
        let hub = Hub::in_memory().unwrap();
        let connector = Actor::Connector { name: crate::git_data::CONNECTOR.into() };
        let root = PathBuf::from("/work/demo");
        let read = |branch: &str| {
            let head = Head { branch: Some(branch.into()), commit: None };
            ReadRefs { root: root.clone(), refs: Some(Refs { head, ..Refs::default() }) }
        };
        assert!(hub.apply(&Actor::App, &read("main")).is_err());
        assert_eq!(hub.apply(&connector, &read("main")).unwrap().changes.changes.len(), 1);
        assert_eq!(hub.apply(&connector, &read("main")).unwrap().changes.changes.len(), 0);
        assert_eq!(hub.apply(&connector, &read("other")).unwrap().changes.changes.len(), 1);
        let kept = hub.read(|read| refs(read, &root)).unwrap().unwrap();
        assert_eq!(kept.refs.head.branch.as_deref(), Some("other"));
        hub.apply(&connector, &ReadRefs { root: root.clone(), refs: None }).unwrap();
        assert_eq!(hub.read(|read| refs(read, &root)).unwrap(), None);
    }
}
