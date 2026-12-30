use std::collections::BTreeMap;

use ar_data::Hub;
use serde_json::{Value, json};

use super::super::join::JoinPeople;
use super::super::join::tests::{FORMER, KEPT, Put, everything, ivy, put, stored};
use super::super::matching::Rule;
use super::*;
use crate::model::OPERATOR;
use crate::remote::Account;
use crate::{Assignee, PullRequest, Task};

fn account(id: &str, email: Option<&str>) -> PersonAccount {
    PersonAccount { login: Some(id.into()), email: email.map(str::to_owned), ..PersonAccount::new(id) }
}

fn person(id: &str, accounts: &[(Host, PersonAccount)]) -> Person {
    let mut person = if id == OPERATOR { Person::operator() } else { Person::new(id, id) };
    for (host, account) in accounts {
        person.learn(*host, account.clone());
    }
    person
}

fn hub_of(people: &[Person]) -> Hub {
    let hub = Hub::in_memory().unwrap();
    hub.apply(&Actor::App, &Put(people.iter().cloned().map(put).collect())).unwrap();
    hub
}

fn is(id: &str) -> Someone {
    Someone::Person(id.into())
}

fn at(host: Host, id: &str) -> Identity {
    Identity::Account { host, id: id.into() }
}

fn say(hub: &Hub, said: &PersonAction) -> Result<(), String> {
    let applied = hub.apply(&Actor::Operator, said).map_err(|err| err.to_string())?;
    assert_eq!(applied.effects, [], "nothing is sent");
    Ok(())
}

fn not_them(hub: &Hub, person: &str, what: Identity) -> Result<(), String> {
    say(hub, &PersonAction::NotThem { person: person.into(), what })
}

/// Everyone but the operator, by id, with their accounts and addresses.
fn known(hub: &Hub) -> BTreeMap<String, Vec<String>> {
    let people = hub.read(all).unwrap().into_iter();
    people.map(|p| (p.id.clone(), p.identities().iter().map(ToString::to_string).collect())).collect()
}

fn stored_of<T: ar_data::Entity>(hub: &Hub) -> usize {
    hub.read(|read| Ok(read.all::<T>()?.len())).unwrap()
}

fn rematch(hub: &Hub) {
    let again = hub.apply(&Actor::App, &JoinPeople).unwrap();
    assert_eq!(again.changes.changes, [], "what the user said holds");
}

#[test]
fn splitting_puts_back_all_that_a_join_changed() {
    for kept in [KEPT, OPERATOR] {
        // Told by a commit of hers, and by the user where nothing tells.
        for by_hand in [false, true] {
            let hub = Hub::in_memory().unwrap();
            crate::participants::store_bot(&hub, "hubie", "Hubie");
            let mut known_of_her = ivy(kept);
            if by_hand {
                known_of_her.pop();
            }
            hub.apply(&Actor::App, &Put(known_of_her.into_iter().chain(everything(kept)).collect())).unwrap();
            crate::events::observe(&hub);
            let (before, people) = (stored(&hub), hub.read(all).unwrap());
            if by_hand {
                say(&hub, &PersonAction::Same(is(FORMER), is(kept))).unwrap();
            } else {
                hub.apply(&Actor::App, &JoinPeople).unwrap();
            }
            let join = hub.read(|read| read.get::<PersonJoin>(FORMER)).unwrap().unwrap();
            assert_eq!(join.rule, if by_hand { Rule::Choice } else { Rule::Commit });
            for (key, body) in stored(&hub) {
                assert!(!body.to_string().contains(FORMER), "{key:?}: {body}");
            }
            rematch(&hub);

            not_them(&hub, kept, at(Host::Github, "ivylar")).unwrap();
            for (key, body) in stored(&hub) {
                assert_eq!(body, before[&key], "{key:?}, into {kept}");
            }
            let mut again = hub.read(all).unwrap();
            for person in &mut again {
                // GitHub says that address is hers, so she has it as well.
                person.emails.retain(|_| person.id != FORMER);
            }
            let mut people = people;
            people.iter_mut().find(|person| person.id == FORMER).unwrap().settle();
            assert_eq!(again, people);
            assert_eq!(stored_of::<PersonJoin>(&hub), 0);
            rematch(&hub);
            // And back, by either of them.
            say(&hub, &PersonAction::Same(is(kept), is(FORMER))).unwrap();
            assert_eq!(hub.read(all).unwrap().iter().filter(|person| person.goes_by(FORMER)).count(), 1);
            rematch(&hub);
        }
    }
}

#[test]
fn only_the_user_says_it_and_never_of_an_app_and_a_human() {
    let app = PersonAccount { app: true, ..account("b", None) };
    let hub = hub_of(&[
        person("ada", &[(Host::Linear, account("l", None))]),
        person("build", &[(Host::Github, app.clone())]),
        person("lint", &[(Host::Github, PersonAccount { id: "c".into(), ..app })]),
        person("nobody", &[]),
    ]);
    let said = PersonAction::Same(is("ada"), is("build"));
    for actor in [Actor::App, Actor::Bot { id: "hubie".into() }, Actor::Agent { thread: "t".into() }] {
        let refused = hub.apply(&actor, &said).unwrap_err().to_string();
        assert_eq!(refused, "Only the user says who is the same person");
    }
    let before = known(&hub);
    let refused = |said: PersonAction| say(&hub, &said).unwrap_err();
    assert_eq!(refused(said), "An app and a person can't be the same");
    assert_eq!(refused(PersonAction::Same(is(OPERATOR), is("build"))), "An app and a person can't be the same");
    let address = Someone::With(Identity::Email("a@example.test".into()));
    assert_eq!(refused(PersonAction::Same(address.clone(), is("build"))), "An app and a person can't be the same");
    assert_eq!(refused(PersonAction::Same(is("ada"), is("ada"))), "They're one person already");
    assert!(refused(PersonAction::Same(is("ada"), is("gone"))).contains("isn't here any more"));
    assert!(refused(PersonAction::Same(is("ada"), is("nobody"))).contains("Nothing is known of them"));
    assert!(refused(PersonAction::Same(address.clone(), address)).contains("Neither"));
    assert!(not_them(&hub, "ada", at(Host::Linear, "l")).unwrap_err().contains("all that's known"));
    assert!(not_them(&hub, "ada", at(Host::Linear, "b")).unwrap_err().contains("isn't theirs"));
    assert_eq!(known(&hub), before);
    assert_eq!(stored_of::<PersonChoice>(&hub), 0, "a refused choice isn't kept");
}

#[test]
fn two_accounts_in_use_on_one_host_are_one_person_when_the_user_says_so() {
    let hub = hub_of(&[
        person(OPERATOR, &[(Host::Linear, account("me", Some("me@example.test")))]),
        person("old", &[(Host::Linear, account("me-too", Some("old@example.test")))]),
    ]);
    let connection = json!({"id": "linear", "host": "linear", "viewer": Account { id: "me".into(), ..Account::default() }, "on": true});
    let connection: Connection = serde_json::from_value(connection).unwrap();
    hub.apply(&Actor::App, &Put(vec![put(connection)])).unwrap();
    say(&hub, &PersonAction::Same(is(OPERATOR), is("old"))).unwrap();
    let you = hub.read(all).unwrap().remove(0);
    assert_eq!((you.accounts[&Host::Linear].len(), you.aliases.as_slice()), (2, &["old".to_owned()][..]));
    // The one they're signed in with stays; the other can go.
    let own = hub.read(own).unwrap();
    assert!(!you.can_lose(&at(Host::Linear, "me"), &own) && you.can_lose(&at(Host::Linear, "me-too"), &own));
    assert!(not_them(&hub, OPERATOR, at(Host::Linear, "me")).unwrap_err().contains("signed in"));
    not_them(&hub, OPERATOR, at(Host::Linear, "me-too")).unwrap();
    assert_eq!(known(&hub)["old"], ["linear:me-too", "email:old@example.test"]);
    assert_eq!(known(&hub)[OPERATOR], ["linear:me", "email:me@example.test"]);
    rematch(&hub);
}

#[test]
fn an_address_is_taken_off_and_given_back() {
    let mut ada = person("ada", &[(Host::Linear, account("l", Some("ada@example.test")))]);
    ada.emails.push("Home@example.test".into());
    let hub = hub_of(&[ada.clone()]);
    let home = Identity::Email("home@example.test".into());
    let none = BTreeSet::new();
    assert_eq!(ada.other_addresses(), ["home@example.test"]);
    assert!(ada.can_lose(&home, &none) && !ada.can_lose(&Identity::Email("ada@example.test".into()), &none));
    not_them(&hub, "ada", home.clone()).unwrap();
    assert_eq!(known(&hub)["ada"], ["linear:l", "email:ada@example.test"]);
    rematch(&hub);
    say(&hub, &PersonAction::Same(Someone::With(home), is("ada"))).unwrap();
    assert_eq!(known(&hub)["ada"].last().unwrap(), "email:home@example.test");
    rematch(&hub);
}

#[test]
fn what_came_since_on_a_host_only_one_of_them_is_on_goes_with_them() {
    let ivy = json!({"type": "person", "id": KEPT});
    let review = |id: &str, host: Value| -> PullRequest {
        serde_json::from_value(json!({"id": id, "title": "Bees", "on": {"type": "unlinked"}, "created_by": ivy,
            "created": 1, "updated": 1, "remote": host}))
        .unwrap()
    };
    let task = |id: &str, host: &str| -> Task {
        serde_json::from_value(json!({"id": id, "title": "Bees", "created_by": ivy, "assignee": ivy, "created": 1,
            "updated": 1, "remote": {"host": host, "connection": host}}))
        .unwrap()
    };
    let hub = hub_of(&[
        person(KEPT, &[(Host::Linear, account("l", None))]),
        person(FORMER, &[(Host::Github, account("g", None))]),
    ]);
    say(&hub, &PersonAction::Same(is(KEPT), is(FORMER))).unwrap();
    let theirs = review("q1", json!({"host": "github", "connection": "github"}));
    let rows = vec![put(theirs), put(review("r1", Value::Null)), put(task("h2", "linear"))];
    hub.apply(&Actor::App, &Put(rows)).unwrap();
    not_them(&hub, KEPT, at(Host::Github, "g")).unwrap();
    let by = |id: &str| hub.read(|read| read.get::<PullRequest>(id)).unwrap().unwrap().created_by;
    assert_eq!(by("q1"), crate::Actor::Person { id: FORMER.into() });
    assert_eq!(by("r1"), crate::Actor::Person { id: KEPT.into() }, "nothing tells here");
    let ticket = hub.read(|read| read.get::<Task>("h2")).unwrap().unwrap();
    assert_eq!(ticket.assignee, Assignee::Person { id: KEPT.into() });
}

#[test]
fn whoever_isnt_the_rest_is_left_and_the_rest_stay_one() {
    let hub = hub_of(&[
        person("a", &[(Host::Linear, account("a", None))]),
        person("b", &[(Host::Github, account("b", None))]),
        person("c", &[(Host::Linear, account("c", None)), (Host::Github, account("c2", None))]),
    ]);
    // `c` is joined to `b` first, and they to `a`: who `a` is had no part in it.
    say(&hub, &PersonAction::Same(is("b"), is("c"))).unwrap();
    say(&hub, &PersonAction::Same(is("a"), is("b"))).unwrap();
    assert_eq!(known(&hub).len(), 2, "and the operator");
    not_them(&hub, "a", at(Host::Linear, "a")).unwrap();
    let apart = known(&hub);
    assert_eq!((apart["a"].len(), apart["c"].len()), (1, 3), "{apart:?}");
    rematch(&hub);

    // Again, but only `b` goes, which was `c`'s before.
    say(&hub, &PersonAction::Same(is("a"), is("c"))).unwrap();
    not_them(&hub, "a", at(Host::Github, "b")).unwrap();
    let apart = known(&hub);
    assert_eq!((apart["a"].len(), apart["b"].len()), (3, 1), "{apart:?}");
    rematch(&hub);
    // Then `c`, who is without `b` since.
    not_them(&hub, "a", at(Host::Github, "c2")).unwrap();
    let apart = known(&hub);
    assert_eq!((apart["a"].len(), apart["b"].len(), apart["c"].len()), (1, 1, 2), "{apart:?}");
    rematch(&hub);
}

#[test]
fn an_account_that_never_was_a_person_becomes_one() {
    let both = [
        (Host::Linear, account("l", Some("ivy@example.test"))),
        (Host::Github, PersonAccount { name: Some("Ivy Larsen".into()), ..account("g", None) }),
    ];
    let hub = hub_of(&[person(KEPT, &both)]);
    not_them(&hub, KEPT, at(Host::Github, "g")).unwrap();
    let apart = known(&hub);
    assert_eq!(apart["ivy-larsen-2"], ["github:g"], "{apart:?}");
    assert_eq!(apart[KEPT], ["linear:l", "email:ivy@example.test"]);
    rematch(&hub);
}

#[test]
fn who_is_called_alike_is_offered_first() {
    let of = |name: &str, login: &str, email: Option<&str>| {
        let mut person = person("p", &[(Host::Github, account(login, email))]);
        person.name = name.into();
        person
    };
    let ivy = of("Ivy Larsen", "ivylar", Some("ivy.larsen@example.test"));
    assert_eq!(likeness(&ivy, &of("ivy-larsen", "x", None)), 3);
    assert_eq!(likeness(&ivy, &of("I. L.", "ivylarsen2", None)), 2);
    assert_eq!(likeness(&ivy, &of("Ivy Moss", "moss", None)), 1);
    assert_eq!(likeness(&ivy, &of("Bo Li", "bo", None)), 0);
}
