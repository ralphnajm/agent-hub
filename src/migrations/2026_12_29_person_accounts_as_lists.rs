//! A person's one account on each host becomes a list of them, and each account keeps what its host
//! says of it: until now the name, picture, address and membership were the person's own, from
//! whichever host answered last. Someone on both hosts has them put on their Linear account, the
//! one that decides; the next sync gives each account its own. The address becomes the first of
//! `emails`, apps are told by their ids and addresses, and what someone is called follows from it
//! ([`Person::settle`]): a login for those Linear only has an address for.

use ar_data::data_migrations::{Run, Script};
use ar_data::{Action, Entity, Error, Refused, Tx};
use ar_tasks::Host;
use ar_tasks::people::{Person, is_app_account};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SCRIPT: Script = Script { name: "2026_12_29_person_accounts_as_lists", run };

const OLD: &str = "json_type(body, '$.accounts.linear') = 'object' \
     OR json_type(body, '$.accounts.github') = 'object' OR json_type(body, '$.email') IS NOT NULL";

/// A person's row as it is.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct RawPerson(pub(super) Value);

impl Entity for RawPerson {
    const KIND: &'static str = Person::KIND;

    fn id(&self) -> String {
        self.0["id"].as_str().unwrap_or_default().to_owned()
    }
}

fn run(run: &mut Run<'_>) -> Result<usize, Error> {
    let count = run.read(|read| read.count_where::<RawPerson>(OLD, &[]))?;
    if count > 0 {
        run.apply(&AccountsAsLists)?;
    }
    Ok(count)
}

struct AccountsAsLists;

impl Action for AccountsAsLists {
    fn name(&self) -> &'static str {
        "person.accounts_as_lists"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let invalid = |err: String| Refused::Invalid(err);
        for RawPerson(old) in tx.read().filter::<RawPerson>(OLD, &[]).map_err(|err| invalid(err.to_string()))? {
            let mut person: Person = serde_json::from_value(converted(old)).map_err(|err| invalid(err.to_string()))?;
            person.settle();
            tx.put(&person);
        }
        Ok(())
    }
}

/// `person` in the current shape, not settled yet.
fn converted(mut person: Value) -> Value {
    let Some(fields) = person.as_object_mut() else { return person };
    let email = fields.remove("email").filter(|email| email.as_str().is_some_and(|email| !email.is_empty()));
    if let Some(email) = &email {
        fields.insert("emails".into(), json!([email]));
    }
    // What the operator is called here is no account's name.
    let operator = fields["id"] == ar_tasks::model::OPERATOR;
    let mut theirs = [
        ("name", fields.get("name").filter(|_| !operator).cloned()),
        ("email", email),
        ("avatar", fields.get("avatar").cloned()),
        ("active", fields.get("active").cloned()),
    ];
    for host in Host::ALL {
        let Some(account) = fields.get_mut("accounts").and_then(|accounts| accounts.get_mut(host.key())) else {
            continue;
        };
        let Some(known) = account.as_object_mut() else { continue };
        for (field, value) in &mut theirs {
            if let Some(value) = value.take() {
                known.insert((*field).into(), value);
            }
        }
        // GitHub's people without a name were called by their login.
        if host == Host::Github && known.get("name").is_some_and(|name| Some(name) == known.get("login")) {
            known.remove("name");
        }
        let text = |field: &str| known.get(field).and_then(Value::as_str);
        if is_app_account(host, text("id").unwrap_or_default(), text("login"), text("email")) {
            known.insert("app".into(), json!(true));
        }
        *account = json!([account.take()]);
    }
    person
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_data::{Actor, Hub};

    struct Before;

    impl Action for Before {
        fn name(&self) -> &'static str {
            "test.before_person_accounts_as_lists"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            for person in [
                json!({"id": "operator", "name": "You", "accounts": {
                    "linear": {"id": "l-ada", "login": "ada"}, "github": {"id": "583231", "login": "ada"}}}),
                json!({"id": "grace", "name": "Grace Hopper", "email": "Grace@example.test", "avatar": "/grace.img",
                    "active": false, "accounts": {"linear": {"id": "l-grace", "login": "grace", "url": "https://l.test"},
                    "github": {"id": "U_grace", "login": "ghopper"}}}),
                json!({"id": "kay-example-test", "name": "kay@example.test", "email": "kay@example.test",
                    "accounts": {"linear": {"id": "l-kay", "login": "kay"}}}),
                json!({"id": "pat", "name": "pat", "accounts": {"github": {"id": "U_pat", "login": "pat"}}}),
                json!({"id": "updates", "name": "updates", "accounts": {"github": {"id": "BOT_1", "login": "updates"}}}),
                json!({"id": "codey", "name": "Codey", "email": "1-2@oauthapp.linear.app",
                    "accounts": {"linear": {"id": "l-codey", "login": "codey"}}}),
                json!({"id": "local", "name": "Lo Cal", "email": "lo@example.test"}),
                json!({"id": "bare", "name": "Bare"}),
            ] {
                tx.put(&RawPerson(person));
            }
            Ok(())
        }
    }

    #[test]
    fn accounts_become_lists_that_hold_what_their_host_says_once() {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Before).unwrap();
        assert_eq!(crate::migrations::run_one(&hub, SCRIPT), 7);
        let people = hub.read(ar_tasks::people::all).unwrap();
        assert_eq!(crate::migrations::run_one(&hub, SCRIPT), 0);
        assert_eq!(hub.read(ar_tasks::people::all).unwrap(), people);
        let by = |id: &str| people.iter().find(|person| person.id == id).unwrap();
        assert_eq!(people.len(), 8);

        let you = by("operator");
        assert_eq!((you.name.as_str(), you.account(Host::Linear).unwrap().id.as_str()), ("You", "l-ada"));
        assert!(you.accounts.values().flatten().all(|account| account.name.is_none() && account.active));
        let grace = by("grace");
        assert_eq!(
            (grace.name.as_str(), grace.active, grace.avatar.as_deref()),
            ("Grace Hopper", false, Some("/grace.img"))
        );
        assert_eq!(grace.emails, ["Grace@example.test"]);
        let (linear, github) = (grace.account(Host::Linear).unwrap(), grace.account(Host::Github).unwrap());
        assert_eq!((linear.name.as_deref(), linear.active), (Some("Grace Hopper"), false));
        assert_eq!((github.name.as_deref(), github.login.as_deref(), github.active), (None, Some("ghopper"), true));
        assert_eq!(by("kay-example-test").name, "kay");
        assert_eq!((by("pat").name.as_str(), &by("pat").account(Host::Github).unwrap().name), ("pat", &None));
        let apps: Vec<_> = people.iter().filter(|person| person.app).map(|person| person.id.as_str()).collect();
        assert_eq!(apps, ["codey", "updates"]);
        assert_eq!((by("local").name.as_str(), by("local").emails.len()), ("Lo Cal", 1));
    }
}
