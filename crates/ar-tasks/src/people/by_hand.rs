//! What the user says of who is who ([`PersonAction`]): that two people are one, or that an account or
//! address isn't someone's. It's kept as [`PersonChoice`]s between accounts and addresses, never
//! between people, so [`matching`](super::matching) holds to it whatever syncs. Joining is what
//! [`join::run`] does with any other evidence; splitting puts back what a join changed
//! ([`super::undo`]). Neither is news, and nothing is sent.

use std::collections::BTreeSet;

use ar_data::{Action, Actor, Error, Reader, Refused, Tx};

use super::join::{self, PersonJoin};
use super::matching::{Identity, PersonChoice, noreply, number};
use super::undo::{Undo, undo};
use super::{Former, Person, PersonAccount, address, all};
use crate::connection::Connection;
use crate::data::invalid;
use crate::git_authors::GitAuthor;
use crate::hosted::unique_id;
use crate::remote::Host;

/// Someone the user points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Someone {
    /// A person, by their id or a former one.
    Person(String),
    /// Whoever has this account or address; an address may be nobody's yet, as in a commit.
    With(Identity),
}

/// What the user says of who is who. Only they do: agents and bots have no tool for it, and are refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonAction {
    /// These two are one person.
    Same(Someone, Someone),
    /// `what` isn't the person's: it's split off, with whatever came with it.
    NotThem { person: String, what: Identity },
}

impl Action for PersonAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Same(..) => "person.same",
            Self::NotThem { .. } => "person.not_them",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !matches!(tx.actor(), Actor::Operator) {
            return Err(Refused::NotAllowed("Only the user says who is the same person".into()));
        }
        tx.quietly(|tx| match self {
            Self::Same(one, other) => same(tx, one, other),
            Self::NotThem { person, what } => not_them(tx, person, what),
        })
    }
}

/// The accounts and addresses that are the operator's whatever is said: those they're signed in with, and
/// the ones Git commits with here.
pub fn own(read: &Reader<'_>) -> Result<BTreeSet<Identity>, Error> {
    let viewers = read
        .all::<Connection>()?
        .into_iter()
        .filter_map(|connection| Some(Identity::Account { host: connection.host, id: connection.viewer?.id }));
    let git = join::git_emails(read)?;
    Ok(viewers.chain(git.iter().filter_map(|email| address(email)).map(Identity::Email)).collect())
}

/// The kinds [`own`] is read from.
pub const OWN_KINDS: &[&str] = &["connection", "operator_profile"];

impl Person {
    /// All they're known by: their accounts, the first to go by first, then their addresses.
    pub fn identities(&self) -> Vec<Identity> {
        let accounts = accounts(self).map(|(host, account)| Identity::Account { host, id: account.id.clone() });
        let emails = self.emails.iter().filter_map(|email| address(email)).map(Identity::Email);
        accounts.chain(emails).collect()
    }

    /// The addresses none of their accounts gives.
    pub fn other_addresses(&self) -> Vec<String> {
        let given = |email: &String| accounts(self).any(|(_, account)| gives(account, email));
        self.emails.iter().filter_map(|email| address(email)).filter(|email| !given(email)).collect()
    }

    /// Whether `what` of theirs can be split off: not the last thing they're known by, nor what's the
    /// operator's `own`.
    pub fn can_lose(&self, what: &Identity, own: &BTreeSet<Identity>) -> bool {
        let has = match what {
            Identity::Account { host, id } => self.has_account(*host, id),
            Identity::Email(email) => self.other_addresses().contains(email),
        };
        let accounts = accounts(self).count();
        let left = match what {
            Identity::Account { .. } => accounts > 1 || (self.is_operator() && !self.other_addresses().is_empty()),
            Identity::Email(_) => accounts > 0 || self.emails.len() > 1,
        };
        has && left && !self.app && !(self.is_operator() && own.contains(what))
    }
}

/// How much two people's names and logins are alike, 0 when nothing is: only for whom to offer first, as
/// it's no evidence of anything.
pub fn likeness(one: &Person, other: &Person) -> u8 {
    let (a, b) = (called(one), called(other));
    let joined = |names: &BTreeSet<Vec<String>>| names.iter().map(|words| words.concat()).collect::<BTreeSet<_>>();
    let (whole, others) = (joined(&a), joined(&b));
    if !whole.is_disjoint(&others) {
        return 3;
    }
    // `kristina` in `kristinaz`.
    let within = |a: &String, b: &String| a.chars().count() >= 4 && b.contains(a.as_str());
    if whole.iter().any(|a| others.iter().any(|b| within(a, b) || within(b, a))) {
        return 2;
    }
    let words = |names: &BTreeSet<Vec<String>>| -> BTreeSet<String> {
        names.iter().flatten().filter(|word| word.chars().count() >= 3).cloned().collect()
    };
    u8::from(!words(&a).is_disjoint(&words(&b)))
}

/// The names, logins and addresses someone goes by, each as its words.
fn called(person: &Person) -> BTreeSet<Vec<String>> {
    let given = accounts(person).flat_map(|(_, account)| [&account.name, &account.login, &account.email]);
    let known = given.flatten().chain(&person.emails).chain((!person.is_operator()).then_some(&person.name));
    let words = |name: &String| -> Vec<String> {
        let name = name.split('@').next().unwrap_or_default().to_lowercase();
        name.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_owned).collect()
    };
    known.map(words).filter(|words| !words.is_empty()).collect()
}

fn accounts(person: &Person) -> impl Iterator<Item = (Host, &PersonAccount)> {
    person.accounts.iter().flat_map(|(host, all)| all.iter().map(|account| (*host, account)))
}

/// Whether `account` has the address `email`.
fn gives(account: &PersonAccount, email: &str) -> bool {
    account.email.as_deref().and_then(address).as_deref() == Some(email)
}

fn identities(person: &Person) -> BTreeSet<Identity> {
    person.identities().into_iter().collect()
}

fn not_found() -> Refused {
    Refused::NotFound("That account or address isn't theirs any more".into())
}

/// The one `someone` is; an address nobody has is only an address.
fn find<'a>(people: &'a [Person], someone: &Someone) -> Result<Option<&'a Person>, Refused> {
    let found = match someone {
        Someone::Person(id) => people.iter().find(|person| person.goes_by(id)),
        Someone::With(what) => people.iter().find(|person| has(person, what)),
    };
    match someone {
        Someone::With(Identity::Email(_)) => Ok(found),
        _ => found.map(Some).ok_or_else(|| Refused::NotFound("That person isn't here any more".into())),
    }
}

fn has(person: &Person, what: &Identity) -> bool {
    match what {
        Identity::Account { host, id } => person.has_account(*host, id),
        Identity::Email(email) => person.has_email(email),
    }
}

fn same(tx: &mut Tx<'_>, one: &Someone, other: &Someone) -> Result<(), Refused> {
    let people = all(&tx.read()).map_err(invalid)?;
    let (found, other_found) = (find(&people, one)?, find(&people, other)?);
    let app = |person: Option<&Person>| person.is_some_and(|person| person.app);
    if found.zip(other_found).is_some_and(|(one, other)| one.id == other.id) {
        return Err(Refused::Invalid("They're one person already".into()));
    }
    if app(found) != app(other_found) {
        return Err(Refused::Invalid("An app and a person can't be the same".into()));
    }
    if found.or(other_found).is_none() {
        return Err(Refused::Invalid("Neither address is anyone's yet".into()));
    }
    let known = |person: Option<&Person>, someone: &Someone| match (person, someone) {
        (Some(person), _) => Ok((identities(person), stands_for(person, &people)?)),
        (None, Someone::With(what)) => Ok((BTreeSet::from([what.clone()]), what.clone())),
        (None, Someone::Person(_)) => Err(not_found()),
    };
    let ((ones, a), (others, b)) = (known(found, one)?, known(other_found, other)?);
    for choice in tx.read().all::<PersonChoice>().map_err(invalid)? {
        if !choice.same && choice.is_between(&ones, &others) {
            tx.delete::<PersonChoice>(&ar_data::Entity::id(&choice));
        }
    }
    tx.put(&PersonChoice::new(a.clone(), b.clone(), true, tx.now()));
    join::run(tx)?;
    let people = all(&tx.read()).map_err(invalid)?;
    if people.iter().any(|person| has(person, &a) && has(person, &b)) {
        Ok(())
    } else {
        Err(Refused::Invalid("They can't be joined: something else says they're two people".into()))
    }
}

/// What to know `person` by in a choice: an account, else an address, that nobody else has.
fn stands_for(person: &Person, people: &[Person]) -> Result<Identity, Refused> {
    let only = |what: &Identity| people.iter().filter(|other| has(other, what)).count() == 1;
    person.identities().into_iter().find(only).ok_or_else(|| {
        Refused::Invalid("Nothing is known of them to tell them by. Connect Linear or GitHub first".into())
    })
}

fn not_them(tx: &mut Tx<'_>, id: &str, what: &Identity) -> Result<(), Refused> {
    let people = all(&tx.read()).map_err(invalid)?;
    let person = people.iter().find(|person| person.goes_by(id) && has(person, what)).ok_or_else(not_found)?.clone();
    let own = own(&tx.read()).map_err(invalid)?;
    if person.is_operator() && own.contains(what) {
        return Err(Refused::Invalid("You're signed in with it, so it stays yours".into()));
    }
    if !person.can_lose(what, &own) {
        return Err(Refused::Invalid("It's all that's known of them, or comes with their account".into()));
    }
    let mut split = Split { own, joins: joins_into(tx, &people, &person)?, person, people };
    match what {
        Identity::Email(email) => split.address(tx, email),
        Identity::Account { host, id } => split.account(tx, *host, id)?,
    }
    join::run(tx).map(|_| ())
}

/// The joins that made `person` who they are, those of people who were joined to one of them too.
fn joins_into(tx: &Tx<'_>, people: &[Person], person: &Person) -> Result<Vec<PersonJoin>, Refused> {
    let former = Former::of(people);
    let mut joins = tx.read().all::<PersonJoin>().map_err(invalid)?;
    joins.retain(|join| former.current(&join.kept) == person.id);
    Ok(joins)
}

type Accounts = BTreeSet<(Host, String)>;

struct Split {
    person: Person,
    people: Vec<Person>,
    joins: Vec<PersonJoin>,
    own: BTreeSet<Identity>,
}

impl Split {
    /// Takes an address off, which is then nobody's until something says whose it is.
    fn address(&mut self, tx: &mut Tx<'_>, email: &str) {
        let is = |mine: &String| address(mine).as_deref() == Some(email);
        self.person.emails.retain(|mine| !is(mine));
        for join in self.joins.iter_mut().filter(|join| join.former.emails.iter().any(is)) {
            join.former.emails.retain(|mine| !is(mine));
            tx.put(join);
        }
        tx.put(&self.person);
        tell_apart(tx, &BTreeSet::from([Identity::Email(email.to_owned())]), &identities(&self.person));
    }

    fn account(&mut self, tx: &mut Tx<'_>, host: Host, id: &str) -> Result<(), Refused> {
        let this = (host, id.to_owned());
        // The least that came with it: whoever it was before they were joined to anyone.
        let joined = self.joins.iter().filter(|join| self.came_with(join).contains(&this));
        if let Some(join) = joined.min_by_key(|join| (self.came_with(join).len(), join.at)).cloned() {
            let accounts = self.came_with(&join);
            let split = self.take_off(tx, &accounts, Some(&join))?;
            tell_apart(tx, &identities(&split), &identities(&self.person));
            return Ok(());
        }
        let everyone_else: Accounts = self.joins.iter().flat_map(|join| self.came_with(join)).collect();
        let base = accounts(&self.person).filter(|(host, a)| !everyone_else.contains(&(*host, a.id.clone()))).count();
        if self.person.is_operator() || base > 1 || everyone_else.is_empty() {
            let split = self.take_off(tx, &BTreeSet::from([this]), None)?;
            tell_apart(tx, &identities(&split), &identities(&self.person));
            return Ok(());
        }
        // It's who the others were found to be: they go, and stay one.
        let mut others: Vec<Person> = Vec::new();
        while let Some(join) = self
            .joins
            .iter()
            .filter(|join| !self.came_with(join).is_empty())
            .max_by_key(|join| (self.came_with(join).len(), join.at))
            .cloned()
        {
            others.push(self.take_off(tx, &self.came_with(&join), Some(&join))?);
        }
        for pair in others.windows(2) {
            let by = |person: &Person| person.identities().into_iter().next().ok_or_else(not_found);
            tx.put(&PersonChoice::new(by(&pair[0])?, by(&pair[1])?, true, tx.now()));
        }
        for other in &others {
            tell_apart(tx, &identities(other), &identities(&self.person));
        }
        Ok(())
    }

    /// The accounts the person has from `join`.
    fn came_with(&self, join: &PersonJoin) -> Accounts {
        accounts(&join.former)
            .filter(|(host, account)| self.person.has_account(*host, &account.id))
            .map(|(host, account)| (host, account.id.clone()))
            .filter(|(host, id)| {
                let this = Identity::Account { host: *host, id: id.clone() };
                !self.person.is_operator() || !self.own.contains(&this)
            })
            .collect()
    }

    /// Makes `taken` someone of their own again: who they were before `join`, else someone new.
    fn take_off(&mut self, tx: &mut Tx<'_>, taken: &Accounts, join: Option<&PersonJoin>) -> Result<Person, Refused> {
        let mut split = if let Some(PersonJoin { former, .. }) = join {
            Person { aliases: former.aliases.clone(), ..Person::new(&former.id, &former.name) }
        } else {
            let account = accounts(&self.person).find(|(host, a)| taken.contains(&(*host, a.id.clone())));
            let account = account.ok_or_else(not_found)?.1;
            let name = [&account.name, &account.login, &account.email].into_iter().flatten().next();
            let name = name.unwrap_or(&account.id).clone();
            let ids = self.people.iter().flat_map(|person| std::iter::once(&person.id).chain(&person.aliases));
            Person::new(unique_id(&name, &mut ids.cloned().collect()), name)
        };
        for (host, accounts) in &mut self.person.accounts {
            let (theirs, mine) =
                std::mem::take(accounts).into_iter().partition(|account| taken.contains(&(*host, account.id.clone())));
            *accounts = mine;
            if !Vec::is_empty(&theirs) {
                split.accounts.insert(*host, theirs);
            }
        }
        self.share_addresses(tx, &mut split, join)?;
        let theirs = |id: &String| split.goes_by(id);
        self.person.aliases.retain(|id| !theirs(id));
        if self.person.accounts.values().all(Vec::is_empty) {
            self.person.avatar = None;
        }
        self.person.settle();
        split.settle();
        // Whoever they were joined into, before that was joined into this person, was without them.
        for other in self.joins.iter_mut().filter(|other| join.is_some_and(|join| is_former(&other.former, join))) {
            let before = other.former.clone();
            for (host, accounts) in &mut other.former.accounts {
                accounts.retain(|account| !taken.contains(&(*host, account.id.clone())));
            }
            if other.former.accounts != before.accounts {
                other.former.emails.retain(|email| !split.has_email(email));
                other.former.aliases.retain(|id| !split.goes_by(id));
                other.former.settle();
                tx.put(other);
            }
        }
        if let Some(join) = join {
            self.joins.retain(|other| other.former.id != join.former.id);
            tx.delete::<PersonJoin>(&join.former.id);
        }
        tx.put(&self.person);
        tx.put(&split);
        self.people.push(split.clone());
        let hosts: Vec<Host> =
            split.accounts.keys().copied().filter(|host| !self.person.accounts.contains_key(host)).collect();
        let linear = |person: &Person| {
            let accounts = person.accounts.get(&Host::Linear).into_iter().flatten();
            accounts.map(|account| account.id.clone()).collect::<BTreeSet<_>>()
        };
        let accounts = [linear(&split), linear(&self.person)];
        undo(tx, &Undo { former: &split.id, kept: &self.person.id, join, hosts: &hosts, accounts })?;
        Ok(split)
    }

    /// Whose the addresses are: those their accounts lead to, or that they had before. One that both
    /// have an account with stays with both.
    fn share_addresses(&mut self, tx: &Tx<'_>, split: &mut Person, join: Option<&PersonJoin>) -> Result<(), Refused> {
        let authors = tx.read().all::<GitAuthor>().map_err(invalid)?;
        let leads_to = |person: &Person, email: &str| {
            let made = authors.iter().find(|author| author.email == email).and_then(|author| author.github.as_ref());
            let made = made.map(|github| (github.login.as_str(), github.number)).or_else(|| noreply(email));
            accounts(person).any(|(host, account)| {
                let github =
                    made.filter(|_| host == Host::Github).is_some_and(|(login, id)| match (id, number(account)) {
                        (Some(id), Some(number)) => id == number,
                        _ => account.login.as_deref().is_some_and(|mine| mine.eq_ignore_ascii_case(login)),
                    });
                github || gives(account, email)
            })
        };
        for email in std::mem::take(&mut self.person.emails) {
            let known = address(&email).unwrap_or_default();
            let own = self.person.is_operator() && self.own.contains(&Identity::Email(known.clone()));
            let mine = own || leads_to(&self.person, &known);
            let theirs = leads_to(split, &known) || (!mine && join.is_some_and(|join| join.former.has_email(&known)));
            if theirs {
                split.emails.push(email.clone());
            }
            if mine || !theirs {
                self.person.emails.push(email);
            }
        }
        Ok(())
    }
}

/// Keeps that nothing of `some` is the same person's as anything of `others`; what both have says nothing.
fn tell_apart(tx: &mut Tx<'_>, some: &BTreeSet<Identity>, others: &BTreeSet<Identity>) {
    for one in some.difference(others) {
        for other in others.difference(some) {
            tx.put(&PersonChoice::new(one.clone(), other.clone(), false, tx.now()));
        }
    }
}
/// Whether `person` had been joined with whoever `join` is of.
fn is_former(person: &Person, join: &PersonJoin) -> bool {
    person.aliases.contains(&join.former.id)
}

#[cfg(test)]
mod tests;
