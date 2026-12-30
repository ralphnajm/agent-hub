//! Who is the same person as whom, from what's known of them: a pure function of the people, the
//! authors of commits, Git's own address here and what the user said ([`matched`]). It only ever
//! joins, and only on evidence: a shared account, number or address, or a host's own word. A name
//! never joins anyone. What it finds is carried out by [`super::join`].
//!
//! A wrong join is worse than a missed one, so evidence that fits more people than it can (two
//! members in use on one host, an app, someone the user said it isn't) joins none of them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use ar_data::Entity;

use super::{Person, PersonAccount, address};
use crate::git_authors::GitAuthor;
use crate::remote::Host;

/// What tells that two are one person, the strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// The user said so.
    Choice,
    /// They have the same account on a host.
    Account,
    /// Linear links one to the GitHub account of the other.
    GithubNumber,
    /// They have the same address.
    Email,
    /// An address GitHub made for an account.
    Noreply,
    /// GitHub says whose account commits with that address are made with.
    Commit,
    /// The address Git has for the operator here.
    Operator,
}

/// One thing a person is known by: an account or an address, written `linear:<id>`,
/// `github:<id>` or `email:<address>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Identity {
    Account {
        host: Host,
        id: String,
    },
    /// As [`address`] has it.
    Email(String),
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Account { host, id } => write!(f, "{}:{id}", host.key()),
            Self::Email(email) => write!(f, "email:{email}"),
        }
    }
}

impl FromStr for Identity {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let known = text.split_once(':').filter(|(_, id)| !id.trim().is_empty()).and_then(|(kind, id)| {
            match Host::from_key(kind) {
                Some(host) => Some(Self::Account { host, id: id.to_owned() }),
                None if kind == "email" => address(id).map(Self::Email),
                None => None,
            }
        });
        known.ok_or_else(|| format!("{text} is no account or address, such as github:<id> or email:<address>"))
    }
}

impl Serialize for Identity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Identity {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

/// What the user said of two accounts or addresses: that they're the same person's, or that they
/// aren't. One for each two, whichever was named first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonChoice {
    one: Identity,
    other: Identity,
    pub same: bool,
    /// Unix seconds.
    pub at: i64,
}

impl PersonChoice {
    pub fn new(one: Identity, other: Identity, same: bool, at: i64) -> Self {
        let (one, other) = if one <= other { (one, other) } else { (other, one) };
        Self { one, other, same, at }
    }

    /// Whether it's between something of `some` and something of `others`.
    pub(super) fn is_between(&self, some: &BTreeSet<Identity>, others: &BTreeSet<Identity>) -> bool {
        (some.contains(&self.one) && others.contains(&self.other))
            || (some.contains(&self.other) && others.contains(&self.one))
    }
}

impl Entity for PersonChoice {
    const KIND: &'static str = "person_choice";
    fn id(&self) -> String {
        format!("{} {}", self.one, self.other)
    }
}

/// What's known, to find who is the same person in.
#[derive(Debug, Clone, Copy)]
pub struct Facts<'a> {
    pub people: &'a [Person],
    pub authors: &'a [GitAuthor],
    /// The addresses Git has for the operator here, in each repo.
    pub git_emails: &'a [String],
    pub choices: &'a [PersonChoice],
}

/// Someone found to be someone else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    /// The person as they were.
    pub former: Person,
    /// The id of the person they are.
    pub kept: String,
    pub rule: Rule,
    /// What told it, in words: the account, number or address.
    pub by: String,
}

/// Evidence that joined nobody.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Refusal {
    pub rule: Rule,
    pub by: String,
    pub people: Vec<String>,
    pub why: &'static str,
}

/// What [`matched`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Matched {
    /// Everyone, after the joins.
    pub people: Vec<Person>,
    pub joins: Vec<Join>,
    /// The addresses found to be someone's, each with their id.
    pub addresses: Vec<(String, String)>,
    pub refused: BTreeSet<Refusal>,
}

impl Matched {
    pub fn is_nothing(&self) -> bool {
        self.joins.is_empty() && self.addresses.is_empty()
    }
}

/// Finds who among `facts.people` is the same person, and whose the addresses of commits are. The
/// same whatever order they're in; nothing found in what it gave back.
pub fn matched(facts: Facts<'_>) -> Matched {
    let mut work = Work::new(facts);
    while work.join_next() || work.place_address() {}
    work.done()
}

const APP: &str = "one is an app";
const NOT_THE_SAME: &str = "the user said they aren't the same";
const BOTH_ACTIVE: &str = "both have an account in use on the same host";
const TWO_LOGINS: &str = "the address leads to two GitHub accounts";

struct Work<'a> {
    facts: Facts<'a>,
    people: Vec<Person>,
    /// The number of each GitHub login; none for one seen with two (it was given up and taken again).
    logins: BTreeMap<String, Option<u64>>,
    joins: Vec<Join>,
    addresses: Vec<(String, String)>,
    refused: BTreeSet<Refusal>,
}

/// Something that says that the people `who` (by their place) are one.
struct Evidence {
    rule: Rule,
    by: String,
    who: BTreeSet<usize>,
}

/// The number of a GitHub account: the one it's stored with, or its id where that's the number.
pub(super) fn number(account: &PersonAccount) -> Option<u64> {
    account.github.or_else(|| account.id.parse().ok())
}

/// The account GitHub made a noreply address for: its login, and its number in the newer form
/// (`1234+ada@users.noreply.github.com`).
pub(super) fn noreply(email: &str) -> Option<(&str, Option<u64>)> {
    let account = email.strip_suffix("@users.noreply.github.com")?;
    match account.split_once('+') {
        Some((number, login)) => Some((login, Some(number.parse().ok()?))),
        None => Some((account, None)),
    }
}

impl<'a> Work<'a> {
    fn new(facts: Facts<'a>) -> Self {
        let mut people = facts.people.to_vec();
        if !people.iter().any(Person::is_operator) {
            people.push(Person::operator());
        }
        people.sort_by(|a, b| a.id.cmp(&b.id));
        let of_people = people.iter().filter_map(|person| person.accounts.get(&Host::Github)).flatten();
        let seen = of_people.filter_map(|account| Some((account.login.as_deref()?, number(account)?))).chain(
            facts.authors.iter().filter_map(|author| {
                let github = author.github.as_ref()?;
                Some((github.login.as_str(), github.number?))
            }),
        );
        // GitHub writes both in the addresses it makes.
        let emails = people.iter().flat_map(|person| &person.emails).chain(facts.authors.iter().map(|a| &a.email));
        let emails: BTreeSet<String> = emails.filter_map(|email| address(email)).collect();
        let written = emails.iter().filter_map(|email| noreply(email)).filter_map(|(login, n)| Some((login, n?)));
        let mut logins: BTreeMap<String, Option<u64>> = BTreeMap::new();
        for (login, number) in seen.chain(written) {
            let known = logins.entry(login.to_lowercase()).or_insert(Some(number));
            if *known != Some(number) {
                *known = None;
            }
        }
        Self { facts, people, logins, joins: Vec::new(), addresses: Vec::new(), refused: BTreeSet::new() }
    }

    /// A GitHub account by its number, which stays when it's renamed, else by its login.
    fn github(&self, login: &str, number: Option<u64>) -> String {
        let login = login.to_lowercase();
        match number.or_else(|| self.logins.get(&login).copied().flatten()) {
            Some(number) => format!("#{number}"),
            None => format!("@{login}"),
        }
    }

    fn github_of(&self, account: &PersonAccount) -> Option<String> {
        match (&account.login, number(account)) {
            (Some(login), number) => Some(self.github(login, number)),
            (None, Some(number)) => Some(format!("#{number}")),
            (None, None) => None,
        }
    }

    /// The people for whom `is` holds, by their place.
    fn those(&self, is: impl Fn(&Person) -> bool) -> BTreeSet<usize> {
        self.people.iter().enumerate().filter(|(_, person)| is(person)).map(|(at, _)| at).collect()
    }

    fn with_email(&self, email: &str) -> BTreeSet<usize> {
        self.those(|person| person.has_email(email))
    }

    /// Those with the GitHub account `github` ([`Self::github`]).
    fn with_github(&self, github: &str) -> BTreeSet<usize> {
        let theirs = |account: &PersonAccount| self.github_of(account).as_deref() == Some(github);
        self.those(|person| person.accounts.get(&Host::Github).is_some_and(|accounts| accounts.iter().any(theirs)))
    }

    fn with(&self, identity: &Identity) -> BTreeSet<usize> {
        match identity {
            Identity::Account { host, id } => self.those(|person| person.has_account(*host, id)),
            Identity::Email(email) => self.with_email(email),
        }
    }

    /// The GitHub accounts `email` leads to: the one commits with it are made with, the one GitHub
    /// made it for, and those that give it as theirs.
    fn github_with(&self, email: &str) -> BTreeSet<String> {
        let commits = self.facts.authors.iter().filter(|author| author.email == email);
        let commits = commits.filter_map(|author| author.github.as_ref());
        let given = self.people.iter().filter_map(|person| person.accounts.get(&Host::Github)).flatten();
        let given = given.filter(|account| account.email.as_deref().and_then(address).as_deref() == Some(email));
        commits
            .map(|github| self.github(&github.login, github.number))
            .chain(noreply(email).map(|(login, number)| self.github(login, number)))
            .chain(given.filter_map(|account| self.github_of(account)))
            .collect()
    }

    /// Every address there is: people's, and those in commits.
    fn emails(&self) -> BTreeSet<String> {
        let theirs = self.people.iter().flat_map(|person| &person.emails).filter_map(|email| address(email));
        theirs.chain(self.facts.authors.iter().map(|author| author.email.clone())).collect()
    }

    /// Everything that says some people are one, the strongest first.
    fn evidence(&self) -> Vec<Evidence> {
        let mut found: BTreeMap<(Rule, String), BTreeSet<usize>> = BTreeMap::new();
        let mut say = |rule: Rule, by: String, who: BTreeSet<usize>| found.entry((rule, by)).or_default().extend(who);
        for choice in self.facts.choices.iter().filter(|choice| choice.same) {
            say(Rule::Choice, choice.id(), &self.with(&choice.one) | &self.with(&choice.other));
        }
        for (at, person) in self.people.iter().enumerate() {
            for (host, account) in person.accounts.iter().flat_map(|(host, all)| all.iter().map(move |a| (*host, a))) {
                let who = || BTreeSet::from([at]);
                say(Rule::Account, format!("{}:{}", host.key(), account.id), who());
                if let Some(number) = number(account).filter(|_| host == Host::Github) {
                    say(Rule::Account, format!("GitHub account {number}"), who());
                }
                // Linear's word on it, and GitHub's own.
                let linked = if host == Host::Github { number(account) } else { account.github };
                if let Some(number) = linked {
                    say(Rule::GithubNumber, format!("GitHub account {number}"), who());
                }
            }
        }
        // By the GitHub account commits are made with: the addresses that lead to it and who has them.
        let mut commits: BTreeMap<String, (BTreeSet<String>, BTreeSet<usize>)> = BTreeMap::new();
        for email in self.emails() {
            let theirs = self.with_email(&email);
            let accounts = self.github_with(&email);
            if accounts.len() > 1 {
                continue;
            }
            if let Some((login, number)) = noreply(&email) {
                say(Rule::Noreply, email.clone(), &theirs | &self.with_github(&self.github(login, number)));
            }
            if let Some(author) = self.facts.authors.iter().find(|author| author.email == email)
                && let Some(github) = &author.github
                && !theirs.is_empty()
            {
                let (emails, who) = commits.entry(self.github(&github.login, github.number)).or_default();
                emails.insert(email.clone());
                who.extend(&theirs);
            }
            say(Rule::Email, email, theirs);
        }
        for (github, (emails, who)) in commits {
            let emails: Vec<String> = emails.into_iter().collect();
            say(Rule::Commit, emails.join(", "), &who | &self.with_github(&github));
        }
        for email in self.facts.git_emails.iter().filter_map(|email| address(email)) {
            let who = &self.with_email(&email) | &self.those(Person::is_operator);
            say(Rule::Operator, email, who);
        }
        found
            .into_iter()
            .map(|((rule, by), who)| Evidence { rule, by, who })
            .filter(|said| said.who.len() > 1)
            .collect()
    }

    /// Joins those the strongest evidence that holds is about; whether there was any.
    fn join_next(&mut self) -> bool {
        // Those of the last round are all that's still refused.
        self.refused.clear();
        for said in self.evidence() {
            let Some(why) = self.refusal(&said) else {
                self.join(said);
                return true;
            };
            let people = said.who.iter().map(|at| self.people[*at].id.clone()).collect();
            self.refused.insert(Refusal { rule: said.rule, by: said.by, people, why });
        }
        false
    }

    /// Why `said` joins nobody, when it doesn't.
    fn refusal(&self, said: &Evidence) -> Option<&'static str> {
        let who = || said.who.iter().map(|at| &self.people[*at]);
        // An account that two are stored with is one account, an app's too.
        let apps = who().filter(|person| person.app).count();
        let alike = matches!(said.rule, Rule::Choice | Rule::Account);
        if apps > 0 && !(alike && apps == said.who.len()) {
            return Some(APP);
        }
        let told_apart = self.facts.choices.iter().filter(|choice| !choice.same).any(|choice| {
            let (one, other) = (&self.with(&choice.one) & &said.who, &self.with(&choice.other) & &said.who);
            one.iter().any(|a| other.iter().any(|b| a != b))
        });
        if told_apart {
            return Some(NOT_THE_SAME);
        }
        let people: Vec<&Person> = who().collect();
        let apart = people.iter().enumerate().any(|(n, a)| people[n + 1..].iter().any(|b| self.both_active(a, b)));
        (said.rule != Rule::Choice && apart).then_some(BOTH_ACTIVE)
    }

    /// Whether each has an account in use on one host, and none of them the same.
    fn both_active(&self, a: &Person, b: &Person) -> bool {
        Host::ALL.into_iter().any(|host| {
            let active = |person: &Person| -> BTreeSet<String> {
                let accounts = person.accounts.get(&host).into_iter().flatten().filter(|account| account.active);
                let named = |account: &PersonAccount| self.github_of(account).filter(|_| host == Host::Github);
                accounts.map(|account| named(account).unwrap_or_else(|| account.id.clone())).collect()
            };
            let (a, b) = (active(a), active(b));
            !a.is_empty() && !b.is_empty() && a.is_disjoint(&b)
        })
    }

    fn join(&mut self, said: Evidence) {
        // The operator, else one with a Linear account, else the smallest id.
        let rank = |at: &usize| {
            let person = &self.people[*at];
            (!person.is_operator(), !person.accounts.contains_key(&Host::Linear), &person.id)
        };
        let Some(kept) = said.who.iter().min_by_key(|at| rank(at)).copied() else { return };
        let (mut merged, mut others) = (self.people[kept].clone(), Vec::new());
        for at in said.who.into_iter().filter(|at| *at != kept) {
            others.push(at);
            merged.absorb(&self.people[at]);
        }
        for at in others.into_iter().rev() {
            let gone = self.people.remove(at);
            // As they were, before what else they were found to be.
            let former = self.facts.people.iter().find(|person| person.id == gone.id).cloned().unwrap_or(gone);
            let (kept, by) = (merged.id.clone(), said.by.clone());
            self.joins.push(Join { former, kept, rule: said.rule, by });
        }
        if let Some(person) = self.people.iter_mut().find(|person| person.id == merged.id) {
            *person = merged;
        }
    }

    /// Gives an address nobody has to the one person it leads to; whether there was one.
    fn place_address(&mut self) -> bool {
        for email in self.emails() {
            let accounts = self.github_with(&email);
            let theirs = self.with_email(&email);
            if accounts.len() > 1 {
                let people: Vec<String> = theirs.iter().map(|at| self.people[*at].id.clone()).collect();
                self.refused.insert(Refusal { rule: Rule::Commit, by: email, people, why: TWO_LOGINS });
                continue;
            }
            let Some(account) = accounts.first().filter(|_| theirs.is_empty()) else { continue };
            if self.give(&email, &self.with_github(account)) {
                return true;
            }
        }
        for choice in self.facts.choices.iter().filter(|choice| choice.same) {
            for (one, other) in [(&choice.one, &choice.other), (&choice.other, &choice.one)] {
                if let Identity::Email(email) = one
                    && self.with_email(email).is_empty()
                    && self.give(email, &self.with(other))
                {
                    return true;
                }
            }
        }
        for email in self.facts.git_emails.iter().filter_map(|email| address(email)) {
            if self.with_email(&email).is_empty()
                && self.github_with(&email).len() < 2
                && self.give(&email, &self.those(Person::is_operator))
            {
                return true;
            }
        }
        false
    }

    /// Gives `email` to the one person in `who`, unless the user said it isn't theirs.
    fn give(&mut self, email: &str, who: &BTreeSet<usize>) -> bool {
        let Some(at) = who.first().copied().filter(|_| who.len() == 1) else { return false };
        let this = Identity::Email(email.to_owned());
        let not_theirs = self.facts.choices.iter().filter(|choice| !choice.same).any(|choice| {
            (choice.one == this && self.with(&choice.other).contains(&at))
                || (choice.other == this && self.with(&choice.one).contains(&at))
        });
        if not_theirs {
            return false;
        }
        let person = &mut self.people[at];
        person.emails.push(email.to_owned());
        self.addresses.push((person.id.clone(), email.to_owned()));
        true
    }

    fn done(mut self) -> Matched {
        // Who someone was found to be may have been found to be another since.
        let kept: BTreeMap<String, String> =
            self.joins.iter().map(|join| (join.former.id.clone(), join.kept.clone())).collect();
        let last = |id: &str| {
            let mut id = id;
            while let Some(next) = kept.get(id) {
                id = next;
            }
            id.to_owned()
        };
        for join in &mut self.joins {
            join.kept = last(&join.kept);
        }
        for (id, _) in &mut self.addresses {
            *id = last(id);
        }
        // The operator was only stood in for.
        let stored = |person: &Person| *person != Person::operator() || self.facts.people.contains(person);
        self.people.retain(stored);
        Matched { people: self.people, joins: self.joins, addresses: self.addresses, refused: self.refused }
    }
}

#[cfg(test)]
mod tests;
