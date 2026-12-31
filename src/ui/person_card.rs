//! A person's hover card: their face and name, the accounts and addresses they're known by, and what
//! the user can say of them ([`ar_tasks::people::by_hand`]): that they're the same person as another,
//! picked from everyone with the likely ones first, or that one of their accounts or addresses isn't
//! theirs. A bot has none.

use gpui::{
    AnyElement, App, Context, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::avatar::{self, Who};
use super::hover_card::{self, Card, HoverCardExt as _, Kind, State, Tone};
use super::icons::{IconName, icon};
use super::outcomes::{Outcome, say};
use super::sizes::{IconSize, RowHeight, SizeExt as _, Text, space};
use super::task_picker::{Choice, Field, Mark, Pick, Target};
use super::workspace::WorkspaceView;
use ar_tasks::people::by_hand::{PersonAction, Someone, likeness};
use ar_tasks::people::matching::Identity;
use ar_tasks::people::{Person, address};
use ar_tasks::{Actor, Host, Party};

/// Whom a card is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whose {
    /// Someone a ticket or pull request names.
    Party(Party),
    /// The author of a commit, who may be nobody known.
    Commit { name: String, email: String },
}

impl Whose {
    /// Whose card `who` has: none for a bot, or without an address.
    fn of(who: Who<'_>) -> Option<Self> {
        match who {
            Who::Party(Party::Bot { .. }) => None,
            Who::Party(party) => Some(Self::Party(party.clone())),
            Who::Commit { name, email } => {
                address(email).map(|_| Self::Commit { name: name.to_owned(), email: email.to_owned() })
            }
        }
    }

    pub fn who(&self) -> Who<'_> {
        match self {
            Self::Party(party) => Who::Party(party),
            Self::Commit { name, email } => Who::commit(name, email),
        }
    }
}

/// `content`, someone's face or name, with their card while the pointer rests on it.
pub fn with_card<'a>(id: impl Into<ElementId>, who: impl Into<Who<'a>>, content: Div) -> AnyElement {
    match Whose::of(who.into()) {
        Some(whose) => content.id(id).hover_card(hover_card::Target::Person(whose)).into_any_element(),
        None => content.into_any_element(),
    }
}

/// The same for whoever did something, who may be no person.
pub fn with_actors_card(id: impl Into<ElementId>, actor: &Actor, content: Div) -> AnyElement {
    match actor.party() {
        Some(party) => with_card(id, &party, content),
        None => content.into_any_element(),
    }
}

/// What a person's card has under their name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonFacts {
    pub whose: Whose,
    /// Whether they're anyone the app knows, not only the author of a commit.
    is_known: bool,
    /// Whether they can be said to be another.
    may_join: bool,
    pub known: Vec<Known>,
}

/// An account or address of theirs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    what: Identity,
    /// Its address, or its login.
    name: String,
    /// The account was closed, while they have another.
    closed: bool,
    /// Whether it can be said not to be theirs.
    can_go: bool,
}

impl Known {
    fn new(what: Identity, name: String) -> Self {
        Self { what, name, closed: false, can_go: false }
    }

    /// It in words: "Linear ada@example.test".
    pub fn label(&self) -> String {
        let of = match &self.what {
            Identity::Account { host, .. } => host.label(),
            Identity::Email(_) => "Address",
        };
        format!("{of} {}", self.said())
    }

    fn said(&self) -> String {
        if self.closed { format!("{} · Deactivated", self.name) } else { self.name.clone() }
    }
}

/// What an account is called to tell it from another: its address in Linear, which has everyone's, and
/// its login on GitHub.
fn account_name(host: Host, account: &ar_tasks::people::PersonAccount) -> String {
    let (login, email) = (account.login.as_ref(), account.email.as_ref());
    let name = if host == Host::Linear { email.or(login) } else { login.or(email) };
    name.or(account.name.as_ref()).unwrap_or(&account.id).clone()
}

/// The accounts and addresses of `person`, each once.
fn known_of(person: &Person, can_go: impl Fn(&Identity) -> bool) -> Vec<Known> {
    let accounts = person.accounts.iter().flat_map(|(host, accounts)| accounts.iter().map(|account| (*host, account)));
    let mut known: Vec<Known> = accounts
        .map(|(host, account)| Known {
            closed: !account.active && person.active,
            ..Known::new(Identity::Account { host, id: account.id.clone() }, account_name(host, account))
        })
        .collect();
    for email in person.emails.iter().filter_map(|email| address(email)) {
        if !known.iter().any(|known| known.name.eq_ignore_ascii_case(&email)) {
            known.push(Known::new(Identity::Email(email.clone()), email));
        }
    }
    for known in &mut known {
        known.can_go = can_go(&known.what);
    }
    known
}

impl PersonFacts {
    pub fn kind(&self) -> &'static str {
        if self.is_known { "Person" } else { "Commit author" }
    }

    /// The accounts and addresses, a row each led by where it is, then who else they are.
    pub(super) fn render(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let rows = self.known.iter().enumerate().map(|(n, known)| {
            let mark = match &known.what {
                Identity::Account { host, .. } => {
                    super::assets::host_icon(*host).size(IconSize::Md.px()).text_color(muted).into_any_element()
                }
                Identity::Email(_) => icon(IconName::AtSign, IconSize::Md).text_color(muted).into_any_element(),
            };
            // A closed account is muted, as a closed one's face is, and says so on hover.
            let tip = SharedString::from(known.said());
            h_flex()
                .id(("person-known", n))
                .role(gpui::Role::ListItem)
                .aria_label(SharedString::from(known.label()))
                .h(RowHeight::Preview.px(cx))
                .gap(space::S)
                .child(slot(mark))
                .child(
                    div()
                        .id(("person-known-name", n))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .when(known.closed, |name| name.text_color(muted))
                        .child(SharedString::from(known.name.clone())),
                )
                .children(known.can_go.then(|| {
                    let (whose, known) = (self.whose.clone(), known.clone());
                    Button::new(("not-them", n))
                        .ghost()
                        .h(RowHeight::Preview.px(cx))
                        .px(space::S)
                        .flex_none()
                        .accessibility_label(format!("Not them: {}", known.name))
                        .child(div().text(Text::Xs, cx).text_color(muted).child("Not them"))
                        .on_click(move |_, _, cx| not_them(&whose, &known, cx))
                }))
        });
        let whose = self.whose.clone();
        let same = self.may_join.then(|| {
            Button::new("same-person")
                .ghost()
                .w_full()
                .h_8()
                .px(space::S)
                .accessibility_label("Same person as…")
                .child(
                    h_flex()
                        .size_full()
                        .gap(space::S)
                        .text(Text::Sm, cx)
                        .text_color(muted)
                        .child(slot(icon(IconName::UserPlus, IconSize::Md)))
                        .child("Same person as…"),
                )
                .on_click(move |_, window, cx| pick_same(&whose, window, cx))
        });
        v_flex()
            .gap(space::XS)
            .child(v_flex().children(rows))
            // Its icon under those above it.
            .children(same.map(|same| div().mx(-space::S).child(same)))
            .into_any_element()
    }
}

/// A mark as wide as the face over it, so what's beside them starts at one edge.
fn slot(mark: impl IntoElement) -> Div {
    div().flex_none().w(IconSize::Xl.px()).flex().justify_center().child(mark)
}

fn not_them(whose: &Whose, known: &Known, cx: &mut App) {
    let Some(workspace) = hover_card::workspace(cx) else { return };
    let done = workspace.update(cx, |workspace, cx| workspace.say_not_them(whose, known, cx));
    if done {
        hover_card::read_again(cx);
    }
}

fn pick_same(whose: &Whose, window: &mut Window, cx: &mut App) {
    let Some(workspace) = hover_card::workspace(cx) else { return };
    workspace.update(cx, |workspace, cx| {
        let back = window.focused(cx);
        workspace.show_picker(Field::Person, Target::Person, Some((whose.clone(), back)), false, window, cx);
    });
    hover_card::pick(window, cx);
}

/// `whose` as what's known of them, or as nobody but their name and address.
fn person_of(whose: &Whose, cx: &App) -> (Person, bool) {
    if let Some(person) = avatar::known(whose.who(), cx) {
        return (person.clone(), true);
    }
    match whose {
        Whose::Party(party) => {
            let (Party::Person { id } | Party::Bot { id }) = party;
            (Person::new(id, id), true)
        }
        Whose::Commit { name, email } => {
            let emails = address(email).into_iter().collect();
            (Person { emails, ..Person::new("", if name.is_empty() { email } else { name }) }, false)
        }
    }
}

/// `whose` as an action names them.
fn someone(whose: &Whose, cx: &App) -> Someone {
    let (person, known) = person_of(whose, cx);
    let address = person.emails.first().cloned().filter(|_| !known).map(Identity::Email);
    address.map_or(Someone::Person(person.id), Someone::With)
}

/// "You" within a sentence.
fn in_words(name: String) -> String {
    if name == avatar::YOU { "you".to_owned() } else { name }
}

/// "Kay and Kay Larsen are one person".
fn joined_words(one: String, other: String) -> String {
    // "You" ends it, as it's the other who was found.
    let (one, other) = if one == avatar::YOU { (other, one) } else { (one, other) };
    if one == other {
        return format!("{one} is one person");
    }
    format!("{one} and {} are one person", in_words(other))
}

impl WorkspaceView {
    pub(super) fn person_card(&self, whose: &Whose, cx: &App) -> Card {
        let (person, is_known) = person_of(whose, cx);
        let own = self.own_identities.read(cx).get();
        let can_go = |what: &Identity| is_known && person.can_lose(what, own);
        // Git's own address here is theirs before anything was matched too.
        let mut shown = person.clone();
        for what in own.iter().filter(|_| person.is_operator()) {
            if let Identity::Email(email) = what
                && !shown.has_email(email)
            {
                shown.emails.push(email.clone());
            }
        }
        let known = known_of(&shown, can_go);
        let state = |label: &str, glyph| State { label: label.into(), tone: Tone::Muted, glyph: Some(glyph) };
        Card {
            id: None,
            title: if is_known { avatar::name_in_full(whose.who(), cx) } else { person.name.clone() },
            state: if person.app {
                Some(state("App", IconName::Cube))
            } else {
                (!person.active).then(|| state("Deactivated", IconName::CircleX))
            },
            facts: Vec::new(),
            excerpt: None,
            lines: None,
            footer: None,
            kind: Kind::Person(PersonFacts {
                whose: whose.clone(),
                is_known,
                may_join: !person.app && !person.identities().is_empty() && self.others(&person).next().is_some(),
                known,
            }),
        }
    }

    /// Who `this` could be joined with.
    fn others<'a>(&'a self, this: &'a Person) -> impl Iterator<Item = &'a Person> {
        let others = self.tasks.people().iter().filter(|person| person.id != this.id && !person.app);
        others.filter(|person| !person.identities().is_empty())
    }

    /// Everyone `whose` could be, those called alike first, each with what tells them from another of the
    /// same name. One a host has deactivated too: that's often whose the old account is.
    pub(super) fn person_choices(&self, whose: &Whose, cx: &App) -> Vec<Choice> {
        let (this, _) = person_of(whose, cx);
        let mut others: Vec<(u8, &Person)> =
            self.others(&this).map(|person| (likeness(&this, person), person)).collect();
        // They're in order otherwise: the user, then by name.
        others.sort_by_key(|(alike, _)| std::cmp::Reverse(*alike));
        let choice = |(alike, person): (u8, &Person)| {
            let party = person.party();
            let note = known_of(person, |_| false).into_iter().next().map(|known| known.name);
            Choice::new(self.party_name(&party), Mark::Party(party), false, Pick::Person(person.id.clone()))
                .known_by(note)
                .group(if alike > 0 { "Likely" } else { "People" })
        };
        others.into_iter().map(choice).collect()
    }

    /// Says that whom the open picker is about is the person `id`, and closes it with its card.
    pub(super) fn pick_person(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((whose, _)) = self.board.picker.as_ref().and_then(|picker| picker.person.clone()) else { return };
        self.close_picker(window, cx);
        hover_card::dismiss(cx);
        let (this, is_known) = person_of(&whose, cx);
        let name = if is_known { self.party_name(&this.party()) } else { this.name.clone() };
        let said = joined_words(name, self.party_name(&Party::Person { id: id.to_owned() }));
        // Taken back, whoever was joined goes: what they're known by, not the id, which they lose.
        let first = |id: &str| {
            let person = self.tasks.people().iter().find(|person| person.id == id)?;
            person.identities().into_iter().next()
        };
        let (mine, theirs) = (this.identities().into_iter().next(), first(id));
        if !self.say_who(&PersonAction::Same(someone(&whose, cx), Someone::Person(id.to_owned())), cx) {
            return;
        }
        let kept = self.tasks.people().iter().find(|person| person.goes_by(id)).map(|person| person.id.clone());
        let what = if kept.as_deref() == Some(id) { mine } else { theirs };
        let undo = kept.zip(what).map(|(person, what)| PersonAction::NotThem { person, what });
        Self::said_who(said, undo, cx);
    }

    /// Says that `known` isn't the person's; whether that's done.
    fn say_not_them(&mut self, whose: &Whose, known: &Known, cx: &mut Context<Self>) -> bool {
        let (person, _) = person_of(whose, cx);
        let name = in_words(self.party_name(&person.party()));
        let what = known.what.clone();
        let done = self.say_who(&PersonAction::NotThem { person: person.id.clone(), what: what.clone() }, cx);
        if done {
            let undo = PersonAction::Same(Someone::Person(person.id), Someone::With(what));
            Self::said_who(format!("{} isn't {name}", known.name), Some(undo), cx);
        }
        done
    }

    /// Closes the picker on a person's card, if that's the one open.
    pub(super) fn close_person_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.board.picker.as_ref().is_some_and(|picker| picker.target == Target::Person) {
            self.close_picker(window, cx);
        }
    }

    fn say_who(&mut self, action: &PersonAction, cx: &mut Context<Self>) -> bool {
        match self.tasks.say_who(action) {
            Ok(()) => {
                self.tasks_followed(cx);
                true
            }
            Err(err) => {
                say(Outcome::error(err.to_string()).about("who-is-who"), cx);
                false
            }
        }
    }

    fn said_who(said: String, undo: Option<PersonAction>, cx: &mut Context<Self>) {
        let mut outcome = Outcome::success(said).about("who-is-who");
        if let Some(undo) = undo {
            let view = cx.weak_entity();
            outcome = outcome.undo(move |_, cx| {
                let _ = view.update(cx, |this, cx| this.say_who(&undo, cx));
                hover_card::read_again(cx);
            });
        }
        say(outcome, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_tasks::people::PersonAccount;

    fn account(id: &str, email: Option<&str>, active: bool) -> PersonAccount {
        PersonAccount {
            login: Some(id.into()),
            email: email.map(str::to_owned),
            active,
            ..PersonAccount::new(format!("id-{id}"))
        }
    }

    #[test]
    fn a_person_is_known_by_their_accounts_then_the_other_addresses() {
        let mut person = Person::new("ivy", "Ivy Larsen");
        person.learn(Host::Github, account("ivylar", Some("hi@example.test"), true));
        person.learn(Host::Linear, account("ivy", Some("Ivy@example.test"), true));
        person.learn(Host::Linear, account("ivy.old", None, false));
        person.emails.push("ivy@home.test".into());
        let known = known_of(&person, |what| person.can_lose(what, &std::collections::BTreeSet::new()));
        let said: Vec<_> = known.iter().map(|known| (known.label(), known.can_go)).collect();
        let said: Vec<_> = said.iter().map(|(label, can_go)| (label.as_str(), *can_go)).collect();
        assert_eq!(
            said,
            [
                ("Linear Ivy@example.test", true),
                ("Linear ivy.old · Deactivated", true),
                ("GitHub ivylar", true),
                // It comes with the account.
                ("Address hi@example.test", false),
                ("Address ivy@home.test", true),
            ]
        );
    }

    #[test]
    fn who_was_joined_is_said_in_words() {
        let said = |one: &str, other: &str| joined_words(one.into(), other.into());
        assert_eq!(said("ivy", "Ivy Larsen"), "ivy and Ivy Larsen are one person");
        assert_eq!(said("Ivy Larsen", "Ivy Larsen"), "Ivy Larsen is one person");
        assert_eq!(said("You", "ada.old"), "ada.old and you are one person");
        assert_eq!(said("ada.old", "You"), "ada.old and you are one person");
    }

    #[test]
    fn a_bot_and_an_author_without_an_address_have_no_card() {
        let bot = Party::Bot { id: "hubie".into() };
        assert_eq!(Whose::of((&bot).into()), None);
        assert_eq!(Whose::of(Who::commit("Kay", " ")), None);
        assert!(Whose::of(Who::commit("", "kay@example.test")).is_some());
        assert!(Whose::of((&Party::operator()).into()).is_some());
    }
}
