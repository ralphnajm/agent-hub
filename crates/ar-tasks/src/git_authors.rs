//! Who makes commits, by the address in them ([`GitAuthor`]): the name Git has and the GitHub
//! account they're made with, once it's known. Written by the profile connector (`ar-profiles`),
//! which asks GitHub about each address once. An author isn't a person ([`crate::people`]):
//! nobody can assign them, and they're in no picker.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use ar_data::Entity;

use crate::people::address;

/// How long what's known of an author stands before they're looked up again, in seconds.
const STANDS: i64 = 24 * 60 * 60;

/// Whoever makes commits with an address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitAuthor {
    /// Their address, as [`address`] has it.
    pub email: String,
    /// The name in their commits: the first full one seen, else the first.
    pub name: String,
    /// The GitHub account the address is of; none when GitHub knows of none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<GithubAuthor>,
    /// The file of that account's picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<PathBuf>,
    /// When they were last looked up (Unix seconds); 0 when it isn't known.
    pub asked_at: i64,
}

/// The GitHub account commits are made with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAuthor {
    /// In lower case.
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The account's number, which stays when its login changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
}

impl Entity for GitAuthor {
    const KIND: &'static str = "git_author";
    fn id(&self) -> String {
        self.email.clone()
    }
}

impl GitAuthor {
    /// Whoever has the address `email`, not looked up yet; none without an address.
    pub fn new(email: &str) -> Option<Self> {
        Some(Self { email: address(email)?, name: String::new(), github: None, picture: None, asked_at: 0 })
    }

    /// Takes a name they have in a commit.
    pub fn called(&mut self, name: &str) {
        let (name, full) = (name.trim(), |name: &str| name.contains(char::is_whitespace));
        if self.name.is_empty() || (full(name) && !full(&self.name)) {
            name.clone_into(&mut self.name);
        }
    }

    /// Whether to look them up: never done, or a day ago or more.
    pub fn is_due(&self, now: i64) -> bool {
        // A clock set back doesn't put it off for ever.
        !(self.asked_at..self.asked_at.saturating_add(STANDS)).contains(&now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_author_is_an_address_in_lower_case_with_their_first_full_name() {
        let mut kay = GitAuthor::new(" Kay@Example.TEST ").unwrap();
        assert_eq!(kay.id(), "kay@example.test");
        for name in [" kay ", "", "Kay Unknown", "Kay U. Nknown", "k"] {
            kay.called(name);
        }
        assert_eq!(kay.name, "Kay Unknown");
        assert_eq!(GitAuthor::new("  "), None);
    }

    #[test]
    fn an_author_is_looked_up_once_a_day() {
        let mut kay = GitAuthor::new("kay@example.test").unwrap();
        assert!(kay.is_due(1_700_000_000));
        kay.asked_at = 1_700_000_000;
        assert!(!kay.is_due(1_700_000_000) && !kay.is_due(1_700_000_000 + STANDS - 1));
        assert!(kay.is_due(1_700_000_000 + STANDS) && kay.is_due(1_600_000_000));
    }
}
