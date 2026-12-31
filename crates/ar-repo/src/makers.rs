//! Who made the work at a commit: whoever wrote or committed something in it that the repository's main branch doesn't
//! have yet. Whose code that is, `ar-tasks` says, which knows the people.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::git::Repo;

/// The most commits looked at: with more, not all of the makers are known.
const MOST: usize = 1000;
/// Who commits what's changed or merged on GitHub's own pages, for its author.
const GITHUB: &str = "noreply@github.com";

/// Someone who made a commit, as it names them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Maker {
    pub name: String,
    pub email: String,
}

/// Who made the work at a commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Makers {
    /// The commit.
    pub commit: String,
    /// Everyone who wrote or committed something since the main branch, whatever branch it merges into: what runs is all
    /// of it. In order.
    pub people: Vec<Maker>,
    /// Whether that's everyone: not when git couldn't say, or there are too many commits.
    pub all: bool,
    /// The address the user commits with in this repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own: Option<String>,
}

impl Repo {
    /// Who made the work at `commit`, a full id.
    pub fn makers(&self, commit: &str) -> Makers {
        let own = self.author().and_then(|author| author.email);
        let unknown = Makers { commit: commit.to_owned(), people: Vec::new(), all: false, own };
        self.read_makers(commit).map_or(unknown.clone(), |(people, all)| Makers { people, all, ..unknown })
    }

    fn read_makers(&self, commit: &str) -> Option<(Vec<Maker>, bool)> {
        let commit = self.resolve(&format!("{commit}^{{commit}}")).ok()?;
        // What's on the main branch already is the repository's, here or as last fetched.
        let main = self.main_branch();
        let main = main.iter().flat_map(|main| [format!("refs/heads/{main}"), format!("refs/remotes/origin/{main}")]);
        let main: Vec<String> = main.filter_map(|name| self.resolve(&name).ok()).map(|id| format!("^{id}")).collect();
        let output = self
            .command()
            .args(["log", "--no-show-signature", "--format=%an%x1f%ae%x1f%cn%x1f%ce"])
            .arg(format!("--max-count={}", MOST + 1))
            .arg(commit)
            .args(main)
            .arg("--")
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut people = BTreeSet::new();
        for line in text.lines().take(MOST) {
            let mut fields = line.split('\x1f').map(str::to_owned);
            let author = Maker { name: fields.next()?, email: fields.next()? };
            let committer = Maker { name: fields.next()?, email: fields.next()? };
            people.insert(author);
            if committer.email != GITHUB {
                people.insert(committer);
            }
        }
        Some((people.into_iter().collect(), text.lines().count() <= MOST))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::testing::{commit, git};

    fn by(dir: &Path, author: &str, committer: &str, subject: &str) -> String {
        std::fs::write(dir.join("a.txt"), subject).unwrap();
        let committer = [format!("user.name={committer}"), format!("user.email={committer}@example.com")];
        let author = format!("--author={author} <{author}@example.com>");
        git(dir, &["-c", &committer[0], "-c", &committer[1], "commit", "-qam", subject, &author]);
        git(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn those_who_wrote_or_committed_since_the_main_branch_made_it() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.email", "me@example.com"]);
        git(dir, &["config", "user.name", "me"]);
        commit(dir, "Start");
        by(dir, "teammate", "teammate", "On main");
        let repo = Repo::discover(dir).unwrap();
        let made = |commit: &str| {
            let makers = repo.makers(commit);
            assert_eq!((makers.commit.as_str(), makers.own.as_deref()), (commit, Some("me@example.com")));
            let names: Vec<_> = makers.people.into_iter().map(|one| one.name).collect();
            (names, makers.all)
        };
        // What's on the main branch is the repository's, whoever wrote it.
        assert_eq!(made(&repo.head().unwrap()), (vec![], true));
        git(dir, &["checkout", "-qb", "work"]);
        let own = by(dir, "me", "me", "Mine");
        assert_eq!(made(&own), (vec!["me".into()], true));
        // Theirs, taken over by me; and mine, changed by another.
        git(dir, &["checkout", "-qb", "picked"]);
        assert_eq!(made(&by(dir, "stranger", "me", "Picked")), (vec!["me".into(), "stranger".into()], true));
        git(dir, &["checkout", "-q", "work"]);
        assert_eq!(made(&by(dir, "me", "stranger", "Amended")), (vec!["me".into(), "stranger".into()], true));
        // A branch on top of someone's branch has their work too, and so has a merge of it.
        git(dir, &["checkout", "-qb", "merged", &own]);
        git(dir, &["merge", "-q", "--no-ff", "-X", "ours", "-m", "Merge", "picked"]);
        assert!(made(&repo.head().unwrap()).0.contains(&"stranger".to_owned()));
        assert_eq!(made(&"0".repeat(40)), (vec![], false));
    }
}
