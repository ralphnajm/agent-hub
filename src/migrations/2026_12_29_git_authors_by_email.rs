//! Who made a commit was kept once for each commit of each repo (`author_profile`), though it's the
//! same few people. Each address in them, in lower case, becomes one [`GitAuthor`]: the name most of
//! its commits have (a full one before a single word), and the GitHub account and picture any of them
//! had, which many lack as the commit wasn't on GitHub yet. When they were asked about isn't known, so
//! the next look at their commits looks them up. A row without an address names nobody and only goes.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ar_data::data_migrations::{EntityRow, Run, Script};
use ar_data::{Action, Error, Refused, Tx};
use ar_tasks::{GitAuthor, GithubAuthor};

pub const SCRIPT: Script = Script { name: "2026_12_29_git_authors_by_email", run };

const OLD: &str = "author_profile";

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let rows = run.read(|read| EntityRow::matching(read, OLD, "1", &[]))?;
    if !rows.is_empty() {
        run.apply(&ByEmail { authors: authors(&rows), rows: &rows })?;
    }
    Ok(rows.len())
}

struct ByEmail<'a> {
    rows: &'a [EntityRow],
    authors: Vec<GitAuthor>,
}

impl Action for ByEmail<'_> {
    fn name(&self) -> &'static str {
        "git_author.by_email"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        for author in &self.authors {
            // An older version ran since: what this one found stays.
            let known = tx.read().get::<GitAuthor>(&author.email).map_err(|err| Refused::Invalid(err.to_string()))?;
            if known.is_none_or(|known| known.github.is_none() && author.github.is_some()) {
                tx.put(author);
            }
        }
        for row in self.rows {
            row.delete(tx, OLD);
        }
        Ok(())
    }
}

/// What the rows with one address say.
#[derive(Default)]
struct Said<'a> {
    names: BTreeMap<&'a str, usize>,
    logins: BTreeMap<&'a str, usize>,
    pictures: BTreeMap<&'a str, &'a str>,
}

/// One author for each address in `rows`.
fn authors(rows: &[EntityRow]) -> Vec<GitAuthor> {
    let mut by_email: BTreeMap<String, (GitAuthor, Said<'_>)> = BTreeMap::new();
    for row in rows {
        let text = |at: &str| row.body.pointer(at).and_then(|value| value.as_str());
        let Some(author) = text("/profile/email").and_then(GitAuthor::new) else { continue };
        let (_, said) = by_email.entry(author.email.clone()).or_insert_with(|| (author, Said::default()));
        if let Some(name) = text("/profile/name").filter(|name| *name != ar_profiles::UNKNOWN) {
            *said.names.entry(name).or_default() += 1;
        }
        if let Some(login) = text("/profile/github_login") {
            *said.logins.entry(login).or_default() += 1;
            said.pictures.extend(text("/profile/avatar/Image").map(|picture| (login, picture)));
        }
    }
    let authors = by_email.into_values().map(|(mut author, said)| {
        // The most common first; `called` then takes the first full one.
        let mut names: Vec<_> = said.names.into_iter().collect();
        names.sort_by_key(|(_, commits)| std::cmp::Reverse(*commits));
        for (name, _) in names {
            author.called(name);
        }
        if let Some((login, _)) = said.logins.into_iter().max_by_key(|(_, commits)| *commits) {
            author.github = Some(GithubAuthor { login: login.to_owned(), name: None, number: None });
            author.picture = said.pictures.get(login).map(PathBuf::from);
        }
        author
    });
    authors.collect()
}

#[cfg(test)]
mod tests {
    use ar_data::{Actor, Hub};
    use serde_json::{Value, json};

    use super::*;

    struct Put(Vec<Value>);

    impl Action for Put {
        fn name(&self) -> &'static str {
            "test.author_profiles"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            for (index, profile) in self.0.iter().enumerate() {
                let body = json!({"repo": "/r", "sha": format!("{index:040x}"), "profile": profile});
                EntityRow { id: format!("/r@{index:040x}"), body }.put(tx, OLD);
            }
            Ok(())
        }
    }

    fn row(name: &str, email: Option<&str>, login: Option<&str>) -> Value {
        let avatar = match login {
            Some(login) => json!({"Image": format!("/{login}.png")}),
            None => json!({"Initials": {"text": "K", "color_index": 1}}),
        };
        json!({"name": name, "email": email, "github_login": login, "github_status": "Checking", "avatar": avatar})
    }

    fn all(hub: &Hub) -> Vec<GitAuthor> {
        hub.read(ar_profiles::data::authors).unwrap()
    }

    #[test]
    fn a_row_for_each_commit_becomes_one_for_each_address_once() {
        let hub = Hub::in_memory().unwrap();
        let mut rows = vec![
            row("Unknown", None, None),
            row("Unknown", Some(""), None),
            row("kay", Some("Kay@Example.test"), Some("kay-u")),
            row("Kay Unknown", Some("kay@example.test"), None),
            row("Ada Lovelace", Some("ada@example.test"), None),
        ];
        rows.extend((0..50).map(|_| row("kay", Some("kay@example.test"), None)));
        hub.apply(&Actor::App, &Put(rows)).unwrap();
        assert_eq!(crate::migrations::run_one(&hub, SCRIPT), 55);
        let author = |email: &str, name: &str| GitAuthor { name: name.into(), ..GitAuthor::new(email).unwrap() };
        let kay = GitAuthor {
            github: Some(GithubAuthor { login: "kay-u".into(), name: None, number: None }),
            picture: Some("/kay-u.png".into()),
            ..author("kay@example.test", "Kay Unknown")
        };
        let ada = author("ada@example.test", "Ada Lovelace");
        assert_eq!(all(&hub), [ada.clone(), kay.clone()]);
        assert!(hub.read(|read| EntityRow::matching(read, OLD, "1", &[])).unwrap().is_empty());
        assert_eq!(crate::migrations::run_one(&hub, SCRIPT), 0);

        // An older version ran after: what's known stays, and what wasn't is filled in.
        let again = vec![row("K", Some("kay@example.test"), Some("other")), row("Ada", Some("ada@example.test"), None)];
        hub.apply(&Actor::App, &Put(again)).unwrap();
        assert_eq!(crate::migrations::run_one(&hub, SCRIPT), 2);
        assert_eq!(all(&hub), [ada, kay]);
    }
}
