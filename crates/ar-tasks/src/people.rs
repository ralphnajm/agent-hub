//! The people tasks are for and watched by ([`Party::Person`]): each an entity that holds
//! everything known about someone, their accounts on every host and their addresses, so that
//! people brought in from one (such as Linear) can be assigned and watch. What they're called,
//! their picture and whether they're still a member follow from that in one place
//! ([`Person::settle`]), whichever host answered last. The operator is the first, built in: the
//! app shows them as their profile in the open repo has them. Who is the same person is found by
//! [`matching`] and joined by [`join`], and the user says it where nothing tells ([`by_hand`]); what
//! still names someone by a former id finds them through [`Former`].

pub mod by_hand;
pub mod join;
pub mod matching;
mod undo;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use ar_data::{Entity, Error, Reader};

use crate::model::{Assignee, OPERATOR, Party};
use crate::remote::Host;

/// A person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub id: String,
    /// Written by [`Person::settle`], as `avatar`, `active` and `app` are.
    pub name: String,
    /// Where their picture is: a URL, or a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// Whether they can still be given work: false for a member their host has deactivated,
    /// who stays on the tickets they had but is left out of every picker.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub active: bool,
    /// An app or bot account of a host, not a human: it keeps its name and face where it did
    /// something, and is left out of every picker.
    #[serde(default, skip_serializing_if = "is_false")]
    pub app: bool,
    /// Every address known to be theirs, also one an account no longer has; compared in any case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<String>,
    /// The ids of people found to be them, which are never given out again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Their accounts on each host they're on, the one to go by first ([`Person::account`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<Host, Vec<PersonAccount>>,
}

/// A person's account on a host, with what that host says of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonAccount {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Their name there; none when they gave none, only a login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// As [`Person::avatar`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub app: bool,
    /// The number of their GitHub account: this one's own, or the one Linear has linked to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<u64>,
}

fn yes() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_true(value: &bool) -> bool {
    *value
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// An email address as addresses are compared: in any case, without spaces around it; none for an
/// empty one.
pub fn address(email: &str) -> Option<String> {
    Some(email.trim().to_lowercase()).filter(|email| !email.is_empty())
}

/// Whether a name is really an email address, which Linear has for a member who gave no name.
fn is_address(name: &str) -> bool {
    name.contains('@') && !name.contains(char::is_whitespace)
}

/// Whether an account is an app's by its GitHub node id or login, or by the address Linear gives
/// its own: for what was stored before the hosts were asked, and what they don't say.
pub fn is_app_account(host: Host, id: &str, login: Option<&str>, email: Option<&str>) -> bool {
    match host {
        // `MDM6Qm90` is `03:Bot` in the ids GitHub gave before `BOT_`.
        Host::Github => {
            id.starts_with("BOT_") || id.starts_with("MDM6Qm90") || login.is_some_and(|login| login.ends_with("[bot]"))
        }
        Host::Linear => email.is_some_and(|email| {
            let email = email.to_ascii_lowercase();
            email.ends_with("@oauthapp.linear.app") || email.ends_with("@linear.linear.app")
        }),
    }
}

impl Entity for Person {
    const KIND: &'static str = "person";
    fn id(&self) -> String {
        self.id.clone()
    }
}

impl PersonAccount {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            login: None,
            url: None,
            name: None,
            email: None,
            avatar: None,
            active: true,
            app: false,
            github: None,
        }
    }
}

impl Person {
    /// Someone called `name` of whom nothing else is known.
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            avatar: None,
            active: true,
            app: false,
            emails: Vec::new(),
            aliases: Vec::new(),
            accounts: BTreeMap::new(),
        }
    }

    /// The person using the app, until their profile fills them in.
    pub fn operator() -> Self {
        Self::new(OPERATOR, "You")
    }

    pub fn party(&self) -> Party {
        Party::Person { id: self.id.clone() }
    }

    pub fn is_operator(&self) -> bool {
        self.id == OPERATOR
    }

    /// Whether a picker offers them: a human who's still a member.
    pub fn can_be_picked(&self) -> bool {
        self.active && !self.app
    }

    /// Where their picture is, when it's a file the app keeps (a pull stores the ones it
    /// fetched): never a URL, which nothing here loads.
    pub fn picture(&self) -> Option<&std::path::Path> {
        let path = std::path::Path::new(self.avatar.as_deref()?);
        path.is_absolute().then_some(path)
    }

    /// The account that stands for them on `host`, such as the one an assignment is sent to: an
    /// active one before others, then the smallest id.
    pub fn account(&self, host: Host) -> Option<&PersonAccount> {
        self.accounts.get(&host)?.iter().min_by_key(|account| (!account.active, &account.id))
    }

    pub fn has_account(&self, host: Host, id: &str) -> bool {
        self.accounts.get(&host).is_some_and(|accounts| accounts.iter().any(|account| account.id == id))
    }

    /// Whether `email` is one of theirs, in any case.
    pub fn has_email(&self, email: &str) -> bool {
        let Some(email) = address(email) else { return false };
        self.emails.iter().any(|mine| address(mine).as_ref() == Some(&email))
    }

    /// Whether `id` is theirs, or was before they were found to be who they are.
    pub fn goes_by(&self, id: &str) -> bool {
        self.id == id || self.aliases.iter().any(|alias| alias == id)
    }

    /// Takes everything known of `other`, who is them.
    fn absorb(&mut self, other: &Self) {
        for (host, accounts) in &other.accounts {
            let mine = self.accounts.entry(*host).or_default();
            for account in accounts {
                match mine.iter_mut().find(|known| known.id == account.id) {
                    Some(known) => {
                        known.email = known.email.take().or_else(|| account.email.clone());
                        known.avatar = known.avatar.take().or_else(|| account.avatar.clone());
                        known.github = known.github.or(account.github);
                    }
                    None => mine.push(account.clone()),
                }
            }
        }
        for email in &other.emails {
            if !self.has_email(email) {
                self.emails.push(email.clone());
            }
        }
        for id in std::iter::once(&other.id).chain(&other.aliases) {
            if !self.goes_by(id) {
                self.aliases.push(id.clone());
            }
        }
        self.settle();
    }

    /// Takes what `host` says of an account of theirs: a new one, or what changed on one they
    /// have. An address, picture or number it doesn't give now stays as it was.
    pub fn learn(&mut self, host: Host, mut said: PersonAccount) {
        let accounts = self.accounts.entry(host).or_default();
        if let Some(known) = accounts.iter_mut().find(|known| known.id == said.id) {
            said.email = said.email.or_else(|| known.email.take());
            said.avatar = said.avatar.or_else(|| known.avatar.take());
            said.github = said.github.or(known.github);
            *known = said;
        } else {
            accounts.push(said);
        }
        self.settle();
    }

    /// Works out what they're called, their picture and whether they're active from all that's
    /// known, so it's the same whichever host answered last. The only writer of those fields.
    ///
    /// Linear's word comes before GitHub's: its name (unless that's only an address), its
    /// picture, and whether they're still a member. Without a name anywhere it's a login, then
    /// an address. The operator has their GitHub picture first, as they see themselves, and
    /// keeps the name they have here (Git has theirs); they're never an app, whatever their key is.
    pub fn settle(&mut self) {
        self.accounts.retain(|_, accounts| !accounts.is_empty());
        for accounts in self.accounts.values_mut() {
            accounts.sort_by(|a, b| (!a.active, &a.id).cmp(&(!b.active, &b.id)));
        }
        let addresses = self.accounts.values().flatten().filter_map(|account| account.email.clone());
        for email in addresses.collect::<Vec<_>>() {
            if !self.has_email(&email) {
                self.emails.push(email);
            }
        }
        // Linear's first: hosts are in that order. Someone without an account stays as they are.
        let Some(deciding) = self.accounts.values().next() else { return };
        let known = || self.accounts.values().flatten();
        if self.is_operator() {
            self.avatar = self.accounts.values().rev().flatten().find_map(|account| account.avatar.clone());
            return;
        }
        let active = deciding.iter().any(|account| account.active);
        let avatar = known().find_map(|account| account.avatar.clone());
        let named = |text: &&String| !text.trim().is_empty() && !is_address(text);
        let name = known()
            .filter_map(|account| account.name.as_ref())
            .find(named)
            .or_else(|| known().filter_map(|account| account.login.as_ref()).find(named))
            .or_else(|| known().find_map(|account| account.email.as_ref()))
            .or_else(|| known().find_map(|account| account.name.as_ref().or(account.login.as_ref())))
            .cloned();
        if let Some(name) = name {
            self.name = name;
        }
        (self.active, self.avatar) = (active, avatar);
        self.app = known().any(|account| account.app);
    }
}

/// Who the former ids of people are the ids of now: for what still names someone by one, such as a
/// mention in a comment or what a bot noted down.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Former(BTreeMap<String, String>);

impl Former {
    pub fn read(read: &Reader<'_>) -> Result<Self, Error> {
        Ok(Self::of(&read.filter::<Person>("json_type(body, '$.aliases') = 'array'", &[])?))
    }

    pub fn of(people: &[Person]) -> Self {
        let ids = people.iter().flat_map(|person| person.aliases.iter().map(|id| (id.clone(), person.id.clone())));
        Self(ids.collect())
    }

    /// The id that `id` is now.
    pub fn current<'a>(&'a self, id: &'a str) -> &'a str {
        self.0.get(id).map_or(id, String::as_str)
    }

    pub fn update_party(&self, party: &mut Party) {
        if let Party::Person { id } = party {
            self.update(id);
        }
    }

    pub fn update_assignee(&self, assignee: &mut Assignee) {
        if let Assignee::Person { id } = assignee {
            self.update(id);
        }
    }

    fn update(&self, id: &mut String) {
        if let Some(now) = self.0.get(id) {
            id.clone_from(now);
        }
    }

    /// `text` with whom it mentions linked by their id now.
    pub fn update_mentions<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.0.is_empty() || !text.contains(crate::mentions::SCHEME) {
            return text.into();
        }
        let (mut updated, mut copied) = (String::with_capacity(text.len()), 0);
        for mention in crate::mentions::find(text) {
            let mut party = mention.party.clone();
            self.update_party(&mut party);
            if party != mention.party {
                updated.push_str(&text[copied..mention.range.start]);
                updated.push_str(&crate::mentions::link(&party, mention.label.trim_start_matches('@')));
                copied = mention.range.end;
            }
        }
        updated.push_str(&text[copied..]);
        updated.into()
    }
}

/// Everyone tasks can be for: the operator first, then the others by name.
pub fn all(read: &Reader<'_>) -> Result<Vec<Person>, Error> {
    let mut stored = read.all::<Person>()?;
    let operator = stored.iter().position(Person::is_operator).map_or_else(Person::operator, |at| stored.remove(at));
    stored.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    Ok(std::iter::once(operator).chain(stored).collect())
}

#[cfg(test)]
mod tests {
    use ar_data::{Action, Refused, Tx};

    use super::*;

    #[derive(Debug)]
    struct Put(Vec<Person>);

    impl Action for Put {
        fn name(&self) -> &'static str {
            "test.people"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            for person in &self.0 {
                tx.put(person);
            }
            Ok(())
        }
    }

    #[test]
    fn the_operator_comes_first_then_the_others_by_name() {
        let hub = ar_data::Hub::in_memory().unwrap();
        assert_eq!(hub.read(all).unwrap(), [Person::operator()]);
        let person = |id: &str, name: &str| Person::new(id, name);
        hub.apply(&ar_data::Actor::App, &Put(vec![person("zed", "Zed"), person("ada", "ada")])).unwrap();
        let ids: Vec<String> = hub.read(all).unwrap().into_iter().map(|person| person.id).collect();
        assert_eq!(ids, [OPERATOR, "ada", "zed"]);
        assert_eq!(hub.read(all).unwrap()[1].party(), Party::Person { id: "ada".into() });
    }

    fn account(id: &str, name: Option<&str>, login: &str) -> PersonAccount {
        PersonAccount { name: name.map(str::to_owned), login: Some(login.into()), ..PersonAccount::new(id) }
    }

    /// The person both hosts' words make, in either order.
    fn settled(linear: &PersonAccount, github: &PersonAccount) -> Person {
        let both = [(Host::Linear, linear), (Host::Github, github)];
        let learned = |order: [(Host, &PersonAccount); 2]| {
            let mut person = Person::new("p", "");
            for (host, said) in order {
                person.learn(host, said.clone());
            }
            person
        };
        let [first, second] = both;
        let person = learned([first, second]);
        // The addresses are all there in either order; the rest is the same.
        let mut other = learned([second, first]);
        assert!(person.emails.iter().all(|email| other.has_email(email)));
        other.emails.clone_from(&person.emails);
        assert_eq!(person, other);
        person
    }

    #[test]
    fn linears_name_picture_and_word_on_membership_win_whoever_answered_last() {
        let mut linear = account("l", Some("Vladyslav Example"), "vladyslav");
        (linear.active, linear.avatar, linear.email) =
            (false, Some("/linear.img".into()), Some("vlad@example.test".into()));
        let mut github = account("g", Some("vlad"), "esperix");
        (github.avatar, github.email) = (Some("/github.png".into()), Some("home@example.test".into()));
        let person = settled(&linear, &github);
        assert_eq!((person.name.as_str(), person.active), ("Vladyslav Example", false));
        assert_eq!(person.avatar.as_deref(), Some("/linear.img"));
        assert!(person.has_email("VLAD@example.test") && person.has_email("home@example.test"));

        // Linear has no picture and only an address for a name: GitHub's, then a login.
        (linear.name, linear.avatar) = (Some("vlad@example.test".into()), None);
        let person = settled(&linear, &github);
        assert_eq!((person.name.as_str(), person.avatar.as_deref()), ("vlad", Some("/github.png")));
        github.name = None;
        assert_eq!(settled(&linear, &github).name, "vladyslav");
        (linear.login, github.login) = (Some("vlad@example.test".into()), None);
        assert_eq!(settled(&linear, &github).name, "vlad@example.test");
    }

    #[test]
    fn of_several_accounts_on_a_host_an_active_one_stands_for_them() {
        let mut person = Person::new("ada", "Ada");
        let mut old = account("a-old", Some("Ada (old)"), "ada.old");
        old.active = false;
        person.learn(Host::Linear, old.clone());
        assert!(!person.active);
        person.learn(Host::Linear, account("z-new", Some("Ada Lovelace"), "ada"));
        assert_eq!(person.account(Host::Linear).unwrap().id, "z-new");
        assert_eq!((person.name.as_str(), person.active), ("Ada Lovelace", true));
        assert!(person.has_account(Host::Linear, "a-old") && person.account(Host::Github).is_none());
        // The old one's changes don't come back over the new one.
        old.name = Some("Ada (older)".into());
        person.learn(Host::Linear, old);
        assert_eq!((person.name.as_str(), person.accounts[&Host::Linear].len()), ("Ada Lovelace", 2));
    }

    #[test]
    fn the_operator_keeps_their_name_and_has_their_github_picture() {
        let mut operator = Person::operator();
        let picture = |id: &str, path: &str| PersonAccount {
            avatar: Some(path.into()),
            email: Some(format!("{id}@example.test")),
            ..account(id, Some("Ada Lovelace"), id)
        };
        operator.learn(Host::Github, picture("g", "/github.png"));
        operator.learn(Host::Linear, picture("l", "/linear.img"));
        assert_eq!((operator.name.as_str(), operator.avatar.as_deref()), ("You", Some("/github.png")));
        assert_eq!(operator.emails, ["g@example.test", "l@example.test"]);
        // A picture and an address left out of an answer stay.
        operator.learn(Host::Github, account("g", None, "g"));
        assert_eq!(operator.avatar.as_deref(), Some("/github.png"));
        operator.learn(Host::Github, PersonAccount { app: true, ..account("g", None, "ci[bot]") });
        assert!(operator.can_be_picked());
    }

    #[test]
    fn apps_are_told_by_their_ids_and_addresses() {
        let app = is_app_account;
        assert!(app(Host::Github, "BOT_kgDOx", None, None) && app(Host::Github, "MDM6Qm90MQ==", None, None));
        assert!(app(Host::Github, "1", Some("renovate[bot]"), None));
        assert!(app(Host::Linear, "u", None, Some("a-b@oauthapp.linear.app")));
        assert!(app(Host::Linear, "u", None, Some("linear-1@linear.linear.app")));
        assert!(!app(Host::Github, "U_kgDOx", Some("example-gha-bot"), None));
        assert!(!app(Host::Linear, "u", Some("codex"), Some("codex@example.test")));
        let mut person = Person::new("codex", "Codex");
        person.learn(Host::Linear, PersonAccount { app: true, ..account("c", Some("Codex"), "codex") });
        assert!(person.app && person.active && !person.can_be_picked());
    }
}
