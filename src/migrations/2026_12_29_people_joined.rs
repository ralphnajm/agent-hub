//! The same human was a person for each host they're on, one from Linear and one from GitHub, until
//! what's known of them was compared (`ar_tasks::people::matching`). Those stored before are joined
//! here, by the action that joins them as it's stored since ([`JoinPeople`]): on a shared account,
//! number or address, or GitHub's word on whose commits an address makes, never on a name. The
//! addresses in commits that lead to one person become theirs.

use ar_data::Error;
use ar_data::data_migrations::{Run, Script};
use ar_tasks::people::join::{JoinPeople, pending};

pub const SCRIPT: Script = Script { name: "2026_12_29_people_joined", run };

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let found = run.read(pending)?;
    if !found.is_nothing() {
        run.apply(&JoinPeople)?;
    }
    Ok(found.joins.len() + found.addresses.len())
}

#[cfg(test)]
mod tests {
    use ar_data::{Action, Actor, Hub, Refused, Tx};
    use ar_tasks::people::{Person, PersonAccount};
    use ar_tasks::{GitAuthor, GithubAuthor, Host};

    use super::*;

    struct Before;

    impl Action for Before {
        fn name(&self) -> &'static str {
            "test.before_people_joined"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            let account = |id: &str, login: &str, email: Option<&str>| PersonAccount {
                login: Some(login.into()),
                email: email.map(str::to_owned),
                ..PersonAccount::new(id)
            };
            let mut linear = Person::new("grace-hopper", "Grace Hopper");
            linear.learn(Host::Linear, account("l-grace", "grace", Some("Grace@example.test")));
            let mut github = Person::new("ghopper", "ghopper");
            github.learn(Host::Github, account("U_grace", "GHopper", None));
            let mut namesake = Person::new("grace-hopper-2", "Grace Hopper");
            namesake.learn(Host::Github, account("U_other", "other-grace", None));
            for person in [linear, github, namesake] {
                tx.put(&person);
            }
            // As migrated from commits: a login, and no number.
            let ghopper = GithubAuthor { login: "ghopper".into(), name: None, number: None };
            for email in ["grace@example.test", "home@example.test"] {
                tx.put(&GitAuthor { github: Some(ghopper.clone()), ..GitAuthor::new(email).unwrap() });
            }
            Ok(())
        }
    }

    #[test]
    fn people_stored_twice_are_joined_once_and_never_by_name() {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Before).unwrap();
        assert_eq!(crate::migrations::run_one(&hub, SCRIPT), 2, "one person, and one address of theirs");
        let people = hub.read(ar_tasks::people::all).unwrap();
        assert_eq!(
            people.iter().map(|person| &person.id[..]).collect::<Vec<_>>(),
            ["operator", "grace-hopper", "grace-hopper-2"]
        );
        assert_eq!(
            (&people[1].aliases, &people[1].emails),
            (&vec!["ghopper".to_owned()], &vec!["Grace@example.test".to_owned(), "home@example.test".to_owned()])
        );
        assert_eq!(crate::migrations::run_one(&hub, SCRIPT), 0);
        assert_eq!(hub.read(ar_tasks::people::all).unwrap(), people);
    }
}
