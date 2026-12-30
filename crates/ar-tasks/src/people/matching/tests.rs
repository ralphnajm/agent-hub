use super::*;
use crate::git_authors::GithubAuthor;
use crate::model::OPERATOR;

fn person(id: &str, accounts: &[(Host, PersonAccount)]) -> Person {
    let mut person = Person::new(id, id);
    for (host, account) in accounts {
        person.learn(*host, account.clone());
    }
    person
}

/// Someone with a Linear account of the address `email`.
fn linear(id: &str, email: &str) -> Person {
    let email = Some(email.to_owned()).filter(|email| !email.is_empty());
    person(id, &[(Host::Linear, PersonAccount { email, ..PersonAccount::new(format!("l-{id}")) })])
}

/// Someone with the GitHub account `login`, by its number when it's known.
fn github(id: &str, login: &str, number: Option<u64>) -> Person {
    let account =
        PersonAccount { login: Some(login.into()), github: number, ..PersonAccount::new(format!("U_{login}")) };
    person(id, &[(Host::Github, account)])
}

fn author(email: &str, login: &str, number: Option<u64>) -> GitAuthor {
    let github = GithubAuthor { login: login.into(), name: None, number };
    GitAuthor { github: Some(github), ..GitAuthor::new(email).unwrap() }
}

fn inactive(mut person: Person) -> Person {
    person.accounts.values_mut().flatten().for_each(|account| account.active = false);
    person.settle();
    person
}

#[derive(Default, Clone)]
struct Known {
    people: Vec<Person>,
    authors: Vec<GitAuthor>,
    git_emails: Vec<String>,
    choices: Vec<PersonChoice>,
}

impl Known {
    fn of(people: Vec<Person>) -> Self {
        Self { people, ..Self::default() }
    }

    fn authors(self, authors: Vec<GitAuthor>) -> Self {
        Self { authors, ..self }
    }

    fn said(mut self, one: &str, other: &str, same: bool) -> Self {
        self.choices.push(PersonChoice::new(one.parse().unwrap(), other.parse().unwrap(), same, 1));
        self
    }

    fn matched(&self) -> Matched {
        let of = |people: &[Person], authors: &[GitAuthor]| {
            matched(Facts { people, authors, git_emails: &self.git_emails, choices: &self.choices })
        };
        let found = of(&self.people, &self.authors);
        // The same in any order, and nothing more in what it made of them.
        let (mut people, mut authors) = (self.people.clone(), self.authors.clone());
        people.reverse();
        authors.reverse();
        assert_eq!(of(&people, &authors).people, found.people);
        let again = of(&found.people, &self.authors);
        assert!(again.is_nothing(), "{again:?}");
        assert_eq!(again.people, found.people);
        found
    }

    /// Who was found to be whom, by which rule.
    fn joins(&self) -> Vec<(String, String, Rule)> {
        self.matched().joins.into_iter().map(|join| (join.former.id, join.kept, join.rule)).collect()
    }

    /// Why nobody was joined.
    fn refused(&self) -> Vec<(Rule, &'static str)> {
        let found = self.matched();
        assert_eq!(found.joins, []);
        found.refused.into_iter().map(|refusal| (refusal.rule, refusal.why)).collect()
    }
}

fn join(former: &str, kept: &str, rule: Rule) -> Vec<(String, String, Rule)> {
    vec![(former.into(), kept.into(), rule)]
}

#[test]
fn one_account_is_one_person_also_by_its_number() {
    // The key's own account has its number for an id, a teammate's a node id.
    let key = PersonAccount { github: Some(77), login: Some("ada".into()), ..PersonAccount::new("77") };
    let operator = person(OPERATOR, &[(Host::Github, key)]);
    let known = Known::of(vec![operator.clone(), github("ada", "ada", Some(77))]);
    assert_eq!(known.joins(), join("ada", OPERATOR, Rule::Account));
    // Another number is another account, whatever it's called.
    assert_eq!(Known::of(vec![operator, github("ada", "ada", Some(78))]).refused(), []);
    // With another account in use where the first has one, it isn't told whose it is.
    let account = |id: &str| (Host::Github, PersonAccount { github: Some(77), ..PersonAccount::new(id) });
    let (ada, kay) = (linear("ada", ""), linear("kay", ""));
    let with = |mut person: Person, id: &str| {
        let (host, account) = account(id);
        person.learn(host, account);
        person
    };
    let known = Known::of(vec![with(ada, "77"), with(kay, "U_77")]);
    assert!(known.refused().contains(&(Rule::Account, BOTH_ACTIVE)));
}

#[test]
fn linears_link_to_a_github_account_joins() {
    let mut ada = linear("ada", "ada@example.test");
    ada.accounts.get_mut(&Host::Linear).unwrap()[0].github = Some(77);
    let known = Known::of(vec![ada.clone(), github("lovelace", "lovelace", Some(77)), github("kay", "kay", Some(78))]);
    assert_eq!(known.joins(), join("lovelace", "ada", Rule::GithubNumber));
    let found = known.matched();
    let joined = found.people.iter().find(|person| person.id == "ada").unwrap();
    assert_eq!((joined.aliases.as_slice(), joined.accounts.len()), (["lovelace".to_owned()].as_slice(), 2));
    assert_eq!(Known::of(vec![ada, github("lovelace", "lovelace", None)]).refused(), []);
}

#[test]
fn a_shared_address_joins_in_any_case() {
    let mut lovelace = github("a-lovelace", "lovelace", None);
    lovelace.emails.push(" ADA@Example.test".into());
    let known = Known::of(vec![linear("zz-ada", "ada@example.test"), lovelace]);
    // The one with a Linear account is kept, whatever the ids are.
    assert_eq!(known.joins(), join("a-lovelace", "zz-ada", Rule::Email));
    // A closed account and the one made after it.
    let known = Known::of(vec![linear("ada-2", "ada@example.test"), inactive(linear("ada", "ada@example.test"))]);
    assert_eq!(known.joins(), join("ada-2", "ada", Rule::Email));
    assert!(known.matched().people.iter().any(|person| person.id == "ada" && person.active));
}

#[test]
fn githubs_noreply_address_is_its_accounts() {
    for email in ["77+lovelace@users.noreply.github.com", "Lovelace@users.noreply.github.com"] {
        let known = Known::of(vec![linear("ada", email), github("lovelace", "lovelace", Some(77))]);
        assert_eq!(known.joins(), join("lovelace", "ada", Rule::Noreply), "{email}");
    }
    // By its number: a login another account has taken since isn't that account.
    let email = "77+lovelace@users.noreply.github.com";
    assert_eq!(Known::of(vec![linear("ada", email), github("lovelace", "lovelace", Some(78))]).refused(), []);
    assert_eq!(noreply("someone@example.test"), None);
    // GitHub's word on it by login alone is the same account's, which the address has the number of.
    let known = Known::of(vec![github("lovelace", "lovelace", None)]);
    let found = known.authors(vec![author(email, "lovelace", None)]).matched();
    assert_eq!((found.addresses.len(), found.refused.len()), (1, 0));
}

#[test]
fn githubs_word_on_a_commits_address_joins_by_number_or_login() {
    let people = vec![linear("ada", "Ada@example.test"), github("lovelace", "Lovelace", Some(77))];
    for (login, number) in [("lovelace", None), ("lovelace", Some(77)), ("renamed-since", Some(77))] {
        let known = Known::of(people.clone()).authors(vec![author("ada@example.test", login, number)]);
        assert_eq!(known.joins(), join("lovelace", "ada", Rule::Commit), "{login} {number:?}");
        assert_eq!(known.matched().joins[0].by, "ada@example.test");
    }
    let known = Known::of(people.clone()).authors(vec![author("ada@example.test", "lovelace", Some(78))]);
    assert_eq!(known.joins(), []);
    // An account nobody is stored with still tells that two addresses are one person's.
    let old = inactive(linear("ada-old", "old@example.test"));
    let authors = vec![author("ada@example.test", "x", None), author("old@example.test", "X", Some(5))];
    let known = Known::of(vec![people[0].clone(), old]).authors(authors);
    assert_eq!(known.joins(), join("ada-old", "ada", Rule::Commit));
}

#[test]
fn gits_address_here_is_the_operators() {
    let git_emails = vec!["Ada@home.test".to_owned()];
    let operator = person(OPERATOR, &[(Host::Github, PersonAccount::new("1"))]);
    let known = Known { git_emails, ..Known::of(vec![operator, linear("ada", "ada@home.test")]) };
    assert_eq!(known.joins(), join("ada", OPERATOR, Rule::Operator));
    // It's theirs from then on, and nobody else's.
    let alone = Known { people: Vec::new(), ..known };
    let found = alone.matched();
    assert_eq!(
        (found.people[0].id.as_str(), found.people[0].emails.as_slice()),
        (OPERATOR, ["ada@home.test".to_owned()].as_slice())
    );
}

#[test]
fn a_name_or_a_username_never_joins() {
    let named = |mut person: Person| {
        for account in person.accounts.values_mut().flatten() {
            account.name = Some("Ada Lovelace".into());
            account.login = Some("ada".into());
        }
        person.settle();
        person
    };
    let people = vec![
        named(linear("ada-lovelace", "ada@example.test")),
        named(github("ada-lovelace-2", "ada", Some(1))),
        named(linear("ada-lovelace-3", "lovelace@example.test")),
    ];
    let known = Known::of(people.clone()).authors(vec![GitAuthor::new("ada@home.test").unwrap()]);
    let found = known.matched();
    assert_eq!(
        (found.joins, found.refused.len(), found.people),
        (Vec::new(), 0, {
            let mut all = people;
            all.sort_by(|a, b| a.id.cmp(&b.id));
            all
        })
    );
}

#[test]
fn an_app_never_joins_a_human() {
    let mut app = github("build", "build[bot]", Some(9));
    app.accounts.get_mut(&Host::Github).unwrap()[0].app = true;
    app.emails.push("team@example.test".into());
    app.settle();
    let known = Known::of(vec![linear("ada", "team@example.test"), app]);
    assert_eq!(known.refused(), [(Rule::Email, APP)]);
    // Not when the user says so either.
    let said = known.said("linear:l-ada", "github:U_build[bot]", true);
    assert_eq!(said.refused(), [(Rule::Choice, APP), (Rule::Email, APP)]);
}

#[test]
fn two_members_in_use_on_one_host_stay_two_and_so_does_who_could_be_either() {
    let team = "team@example.test";
    let known = Known::of(vec![linear("ada", team), linear("kay", team)]);
    assert_eq!(known.refused(), [(Rule::Email, BOTH_ACTIVE)]);
    let known = Known::of(vec![linear("ada", team), linear("kay", team), inactive(linear("old", team))]);
    assert_eq!(known.refused(), [(Rule::Email, BOTH_ACTIVE)]);
    // A stronger rule joins first, and what's then in the way counts.
    let mut lovelace = github("lovelace", "lovelace", Some(1));
    lovelace.emails.push("ada@example.test".into());
    let authors = vec![author("kay@example.test", "lovelace", Some(1))];
    let known = Known::of(vec![linear("ada", "ada@example.test"), linear("kay", "kay@example.test"), lovelace]);
    let known = known.authors(authors);
    assert_eq!(known.joins(), join("lovelace", "ada", Rule::Email));
    assert!(known.matched().refused.iter().any(|refusal| refusal.why == BOTH_ACTIVE));
}

#[test]
fn an_address_that_leads_to_two_logins_tells_nothing() {
    let mut other = github("other", "other", Some(2));
    other.accounts.get_mut(&Host::Github).unwrap()[0].email = Some("ada@example.test".into());
    let known = Known::of(vec![linear("ada", "ada@example.test"), github("lovelace", "lovelace", Some(1)), other]);
    let known = known.authors(vec![author("ada@example.test", "lovelace", Some(1))]);
    assert_eq!(known.refused(), [(Rule::Commit, TWO_LOGINS)]);
    // A login two accounts have had isn't one of them.
    let known = Known::of(vec![linear("ada", "ada@example.test"), github("one", "ada", Some(1))]);
    let known = known.authors(vec![author("x@example.test", "ada", Some(2)), author("ada@example.test", "ada", None)]);
    assert_eq!(known.joins(), []);
}

#[test]
fn what_the_user_said_beats_every_rule() {
    let shared = "ada@example.test";
    let mut lovelace = github("lovelace", "lovelace", Some(1));
    lovelace.emails.push(shared.into());
    let known = Known::of(vec![linear("ada", shared), lovelace.clone()]);
    let apart = known.clone().said("github:U_lovelace", "linear:l-ada", false);
    assert_eq!(apart.refused(), [(Rule::Email, NOT_THE_SAME)]);
    // Also through someone between them.
    let mut between = person("between", &[]);
    between.emails.push(shared.into());
    let known = Known::of(vec![linear("ada", shared), lovelace, between]);
    assert_eq!(known.said("github:U_lovelace", "linear:l-ada", false).joins(), []);

    // Two accounts in use on one host, and nothing else that tells.
    let known = Known::of(vec![linear("ada", ""), linear("kay", "")]).said("linear:l-kay", "linear:l-ada", true);
    assert_eq!(known.joins(), join("kay", "ada", Rule::Choice));
    let choice = &known.choices[0];
    assert_eq!(choice.id(), "linear:l-ada linear:l-kay");
    let json = serde_json::to_value(choice).unwrap();
    assert_eq!(json, serde_json::json!({"one": "linear:l-ada", "other": "linear:l-kay", "same": true, "at": 1}));
    assert_eq!(serde_json::from_value::<PersonChoice>(json).unwrap(), *choice);
    assert!("ada".parse::<Identity>().is_err() && "email: ".parse::<Identity>().is_err());
}

#[test]
fn an_address_in_commits_goes_to_the_one_person_it_leads_to() {
    let known = Known::of(vec![github("lovelace", "lovelace", Some(1))]);
    let known =
        known.authors(vec![author("home@example.test", "lovelace", None), author("kay@example.test", "kay", None)]);
    let found = known.matched();
    assert_eq!(found.addresses, [("lovelace".to_owned(), "home@example.test".to_owned())]);
    assert_eq!(found.people[0].emails, ["home@example.test"]);
    let not_theirs = known.said("email:home@example.test", "github:U_lovelace", false);
    assert!(not_theirs.matched().is_nothing());
    // An address nobody has goes to who the user said has it.
    let said = Known::of(vec![linear("ada", "")]).said("email:Old@example.test", "linear:l-ada", true);
    assert_eq!(said.matched().addresses, [("ada".to_owned(), "old@example.test".to_owned())]);
}

#[test]
fn several_are_joined_into_one_and_each_is_kept_as_they_were() {
    let mut ada = linear("ada", "ada@example.test");
    ada.accounts.get_mut(&Host::Linear).unwrap()[0].github = Some(1);
    let lovelace = github("lovelace", "lovelace", Some(1));
    let operator = person(OPERATOR, &[]);
    let known = Known {
        git_emails: vec!["ada@example.test".into()],
        ..Known::of(vec![operator, ada.clone(), lovelace.clone()])
    };
    let found = known.matched();
    assert_eq!(found.people.len(), 1);
    assert_eq!(found.people[0].aliases, ["ada", "lovelace"]);
    let kept: Vec<_> = found.joins.iter().map(|join| (&join.former, join.kept.as_str())).collect();
    assert_eq!(kept, [(&lovelace, OPERATOR), (&ada, OPERATOR)]);
}
