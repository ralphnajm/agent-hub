//! Joining the people [`matching`](super::matching) finds to be one, in the action that stored what tells it
//! ([`run`]), and in a migration for those stored before ([`JoinPeople`]).
//!
//! One of them is kept and takes the other's accounts, addresses and id (as a former one,
//! [`Person::aliases`]). Everything that names the other then names the kept one: tickets and their
//! history, projects, updates, documents, plans, pull requests, drafts, the inbox, the filters of views and
//! automations, and what waits to be sent. All of these name people with the same JSON ([`Moved`]), so
//! no field of theirs has to be listed here, only their kinds ([`rewrite_all`]). What isn't rewritten,
//! such as a mention in a comment, finds them by the former id ([`super::Former`]).
//!
//! Nothing of it is news: nobody is told, no automation runs and nothing is sent. Each join keeps a
//! [`PersonJoin`], which holds what undoing it takes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use ar_data::data_migrations::EntityRow;
use ar_data::sync::{OverrideNote, Waiting};
use ar_data::{Action, Actor, Entity, Error, Reader, Refused, ToSql, Tx};

use super::Person;
use super::matching::{Facts, Matched, PersonChoice, Rule, matched};
use crate::data::invalid;
use crate::git_authors::GitAuthor;
use crate::model::OPERATOR;

/// Someone who was found to be someone else, as they were, for undoing it. Under their former id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonJoin {
    pub former: Person,
    /// Who they were found to be. That person may have been found to be another since
    /// ([`super::Former`]).
    pub kept: String,
    pub rule: Rule,
    /// What told it: the account, number or address.
    pub by: String,
    /// Unix seconds.
    pub at: i64,
    /// What named them and names the kept person since.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<Changed>,
}

impl Entity for PersonJoin {
    const KIND: &'static str = "person_join";
    fn id(&self) -> String {
        self.former.id.clone()
    }
}

/// An entity, or an effect waiting in the outbox, that named someone joined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changed {
    /// The entity's kind; `outbox` for an effect.
    pub kind: String,
    pub id: String,
    pub fields: Vec<ChangedField>,
}

/// A place in it that named them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedField {
    /// Where, as a JSON pointer into what it was.
    pub at: String,
    /// What was there, when putting the former id back isn't enough: one entry of a list that both
    /// were in, which is one now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<Value>,
}

/// The part of the profile connector's `operator_profile` that says who the operator is. That
/// crate is above this one. One without an address says nothing, and holds no sync up.
#[derive(Serialize, Deserialize)]
struct GitIdentity {
    #[serde(default)]
    profile: GitProfile,
}

#[derive(Default, Serialize, Deserialize)]
struct GitProfile {
    #[serde(default)]
    email: Option<String>,
}

impl Entity for GitIdentity {
    const KIND: &'static str = "operator_profile";
    fn id(&self) -> String {
        String::new()
    }
}

/// The addresses Git has for the operator here, in each repo.
pub(super) fn git_emails(read: &Reader<'_>) -> Result<Vec<String>, Error> {
    Ok(read.all::<GitIdentity>()?.into_iter().filter_map(|identity| identity.profile.email).collect())
}

/// Who is to be joined in what's stored now, and whose the addresses in commits are.
pub fn pending(read: &Reader<'_>) -> Result<Matched, Error> {
    Ok(matched(Facts {
        people: &read.all::<Person>()?,
        authors: &read.all::<GitAuthor>()?,
        git_emails: &git_emails(read)?,
        choices: &read.all::<PersonChoice>()?,
    }))
}

/// Joins who is found to be one person now; whether there was anything to change. For the actions that
/// store what tells it, right after they did and before they write anything that names a person.
pub fn run(tx: &mut Tx<'_>) -> Result<bool, Refused> {
    let found = pending(&tx.read()).map_err(invalid)?;
    for refused in &found.refused {
        let (rule, by, why) = (refused.rule, &refused.by, refused.why);
        tracing::debug!(?rule, by, "{} aren't joined: {why}", refused.people.join(" and "));
    }
    if found.is_nothing() {
        return Ok(false);
    }
    tx.quietly(|tx| store(tx, found))?;
    Ok(true)
}

fn store(tx: &mut Tx<'_>, found: Matched) -> Result<(), Refused> {
    let before = tx.read().all::<Person>().map_err(invalid)?;
    for person in found.people.iter().filter(|person| !before.contains(person)) {
        tx.put(person);
    }
    if found.joins.is_empty() {
        return Ok(());
    }
    let ids = found.joins.iter().map(|join| (join.former.id.clone(), join.kept.clone())).collect();
    let mut moved = Moved { ids, changed: BTreeMap::new() };
    rewrite_all(tx, &mut moved)?;
    for join in found.joins {
        tracing::info!(rule = ?join.rule, "{} is the same person as {}", join.former.id, join.kept);
        tx.delete::<Person>(&join.former.id);
        let changed = moved.changed.remove(&join.former.id).unwrap_or_default();
        tx.put(&PersonJoin {
            former: join.former,
            kept: join.kept,
            rule: join.rule,
            by: join.by,
            at: tx.now(),
            changed,
        });
    }
    Ok(())
}

/// [`run`] on its own, for the people stored before anything matched them.
#[derive(Debug)]
pub struct JoinPeople;

impl Action for JoinPeople {
    fn name(&self) -> &'static str {
        "person.join"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !matches!(tx.actor(), Actor::App) {
            return Err(Refused::NotAllowed("Only the app joins people".into()));
        }
        run(tx).map(|_| ())
    }
}

/// Has every kind that names people name those joined by who they are.
pub(super) fn rewrite_all(tx: &mut Tx<'_>, pass: &mut impl Rewrite) -> Result<(), Refused> {
    rewrite::<crate::Task>(tx, pass, None)?;
    rewrite::<crate::data::HistoryEntry>(tx, pass, None)?;
    rewrite::<crate::Project>(tx, pass, None)?;
    rewrite::<crate::ProjectUpdate>(tx, pass, None)?;
    rewrite::<crate::documents::Document>(tx, pass, None)?;
    rewrite::<crate::documents::DocVersion>(tx, pass, None)?;
    rewrite::<crate::plan::PlanRecord>(tx, pass, None)?;
    rewrite::<crate::PullRequest>(tx, pass, None)?;
    rewrite::<crate::reviews::ReviewDraft>(tx, pass, None)?;
    rewrite::<crate::pull_request_git::MergeClaim>(tx, pass, None)?;
    rewrite::<crate::inbox::InboxEntry>(tx, pass, None)?;
    rewrite::<OverrideNote>(tx, pass, None)?;
    // The filters of automations call the operator `operator`, as events do; a view's call them `me`.
    rewrite::<ar_store::automations::StoredAutomation>(tx, pass, Some(OPERATOR))?;
    rewrite::<ar_store::automation_pending::Pending>(tx, pass, Some(OPERATOR))?;
    for mut row in pass.rows(&tx.read(), ar_data::ui_state::KIND)? {
        // A section of it, whatever is in it.
        if pass.body(ar_data::ui_state::KIND, &row.id, &mut row.body, Some("me")) {
            row.put(tx, ar_data::ui_state::KIND);
        }
    }
    tx.rewrite_waiting(|effect| pass.effect(effect)).map_err(invalid)
}

/// Something that goes through all that names people ([`rewrite_all`]) and changes who it names.
pub(super) trait Rewrite {
    /// The rows of `kind` to look at.
    fn rows(&self, read: &Reader<'_>, kind: &str) -> Result<Vec<EntityRow>, Refused>;
    /// Changes the entity `id` of `kind`; whether it did. `operator` is what the filters in it call the
    /// operator, when it has filters.
    fn body(&mut self, kind: &str, id: &str, body: &mut Value, operator: Option<&str>) -> bool;
    /// Changes an effect that waits to be sent; whether it did.
    fn effect(&mut self, effect: &mut Waiting) -> bool;
}

fn rewrite<T: Entity>(tx: &mut Tx<'_>, pass: &mut impl Rewrite, operator: Option<&str>) -> Result<(), Refused> {
    for mut row in pass.rows(&tx.read(), T::KIND)? {
        if pass.body(T::KIND, &row.id, &mut row.body, operator) {
            // Read as it's written: the operator is an actor of their own.
            let entity: T = serde_json::from_value(row.body)
                .map_err(|err| Refused::Invalid(format!("{} {}: {err}", T::KIND, row.id)))?;
            tx.put(&entity);
        }
    }
    Ok(())
}

/// The people who are someone else now, and what named them. A person is named by
/// `{"type": "person", "id": …}`, as a [`crate::Party`], [`crate::Assignee`] and [`crate::Actor`] are written;
/// in a filter by `person:<id>`; in the name of a board's column by `assignee-person-<id>`; and in the
/// field of an effect by `watcher:<id>`.
struct Moved {
    /// Who each is.
    ids: BTreeMap<String, String>,
    /// What named each.
    changed: BTreeMap<String, Vec<Changed>>,
}

impl Rewrite for Moved {
    /// Those that may name someone of these.
    fn rows(&self, read: &Reader<'_>, kind: &str) -> Result<Vec<EntityRow>, Refused> {
        let ids: Vec<&String> = self.ids.keys().collect();
        let named: Vec<String> = (2..ids.len() + 2).map(|n| format!("instr(body, ?{n})")).collect();
        let ids: Vec<&dyn ToSql> = ids.iter().map(|id| id as &dyn ToSql).collect();
        EntityRow::matching(read, kind, &named.join(" OR "), &ids).map_err(invalid)
    }

    /// Has `body` name them as who they are, noting where it didn't.
    fn body(&mut self, kind: &str, id: &str, body: &mut Value, operator: Option<&str>) -> bool {
        let fields = renamed(&self.ids, body, operator);
        self.note(kind, id, fields)
    }

    fn effect(&mut self, effect: &mut Waiting) -> bool {
        let kind = ar_data::sync::Unsent::KIND;
        let mut said = self.body(kind, &effect.id, &mut effect.payload, None);
        if effect.kind.starts_with("issue.") {
            said |= self.rewrite_subscriber(kind, &effect.id, &mut effect.payload);
        }
        if let Some(field) = effect.field.as_deref().and_then(|field| self.watcher(field)) {
            effect.field = Some(field);
            said = true;
        }
        said
    }
}

impl Moved {
    /// The person of an effect that has them watch an issue, or not.
    fn rewrite_subscriber(&mut self, kind: &str, id: &str, payload: &mut Value) -> bool {
        let Some(Value::String(person)) = payload.get_mut("person") else { return false };
        let Some(kept) = self.ids.get(person.as_str()) else { return false };
        let former = std::mem::replace(person, kept.clone());
        self.note(kind, id, vec![(former, ChangedField { at: "/person".into(), was: None })])
    }

    fn watcher(&self, field: &str) -> Option<String> {
        Some(format!("watcher:{}", self.ids.get(field.strip_prefix("watcher:")?)?))
    }

    fn note(&mut self, kind: &str, id: &str, fields: Vec<(String, ChangedField)>) -> bool {
        let changed = !fields.is_empty();
        for (former, field) in fields {
            let all = self.changed.entry(former).or_default();
            match all.last_mut().filter(|last| last.kind == kind && last.id == id) {
                Some(last) => last.fields.push(field),
                None => all.push(Changed { kind: kind.to_owned(), id: id.to_owned(), fields: vec![field] }),
            }
        }
        changed
    }
}

/// Has `body` name each of `ids` as who they are, and says where it didn't.
pub(super) fn renamed(ids: &BTreeMap<String, String>, body: &mut Value, operator: Option<&str>) -> Found {
    let mut found = Found::new();
    Walk { ids, operator }.value(body, String::new(), &mut found);
    found
}

/// Goes through a value, collecting the former ids it found with where they were.
struct Walk<'a> {
    ids: &'a BTreeMap<String, String>,
    operator: Option<&'a str>,
}

pub(super) type Found = Vec<(String, ChangedField)>;

impl Walk<'_> {
    fn value(&self, value: &mut Value, at: String, found: &mut Found) {
        match value {
            Value::Object(fields) => {
                if fields.get("type").is_some_and(|kind| kind == "person") {
                    if let Some(Value::String(id)) = fields.get_mut("id")
                        && let Some(kept) = self.ids.get(id.as_str())
                    {
                        found.push((std::mem::replace(id, kept.clone()), ChangedField { at, was: None }));
                    }
                    return;
                }
                if self.operator.is_some() {
                    self.keys(fields, &at, found);
                }
                for (key, value) in fields {
                    self.value(value, format!("{at}/{}", pointer(key)), found);
                }
            }
            Value::Array(items) => self.list(items, &at, found),
            Value::String(text) => {
                if let Some((former, now)) = self.name(text) {
                    *text = now;
                    found.push((former, ChangedField { at, was: None }));
                }
            }
            _ => {}
        }
    }

    /// Who `text` is the whole name of, by their former id, and what names them now.
    fn name(&self, text: &str) -> Option<(String, String)> {
        let of = |prefix: &str| {
            let (id, kept) = self.ids.get_key_value(text.strip_prefix(prefix)?)?;
            Some((id.clone(), kept))
        };
        if let Some((former, kept)) = of("watcher:") {
            return Some((former, format!("watcher:{kept}")));
        }
        let operator = self.operator?;
        let (former, kept) = of("person:")?;
        Some((former, if kept == OPERATOR { operator.to_owned() } else { format!("person:{kept}") }))
    }

    /// The columns of a board by assignee are named with them, in where each is scrolled to.
    fn keys(&self, fields: &mut Map<String, Value>, at: &str, found: &mut Found) {
        const COLUMN: &str = "assignee-person-";
        let columns: Vec<String> = fields.keys().filter(|key| key.contains(COLUMN)).cloned().collect();
        for key in columns {
            let Some((before, rest)) = key.split_once(COLUMN) else { continue };
            // A project's board has its id after it.
            let (id, after) = rest.find(':').map_or((rest, ""), |end| rest.split_at(end));
            let Some(kept) = self.ids.get(id) else { continue };
            let Some(value) = fields.remove(&key) else { continue };
            found.push((
                id.to_owned(),
                ChangedField { at: format!("{at}/{}", pointer(&key)), was: Some(value.clone()) },
            ));
            fields.entry(format!("{before}{COLUMN}{kept}{after}")).or_insert(value);
        }
    }

    /// A list, in which a person that two of those it names were is there once.
    fn list(&self, items: &mut Vec<Value>, at: &str, found: &mut Found) {
        // Each entry as it was, with who in it is someone else now.
        let entries: Vec<(Value, Value, Found)> = std::mem::take(items)
            .into_iter()
            .enumerate()
            .map(|(n, was)| {
                let (mut now, mut inside) = (was.clone(), Found::new());
                self.value(&mut now, format!("{at}/{n}"), &mut inside);
                (was, now, inside)
            })
            .collect();
        // Whom an entry is, where it's one person each: a party, a reviewer or a name in a filter.
        let reviewers = at.ends_with("/reviewers");
        let whom = |entry: &Value| match entry {
            Value::Object(fields) if fields.get("type").is_some_and(|kind| kind == "person") => Some(entry.clone()),
            Value::Object(fields) if reviewers => fields.get("party").cloned(),
            Value::String(_) => Some(entry.clone()),
            _ => None,
        };
        let mut kept: Vec<(usize, Option<Value>)> = Vec::new();
        let mut notes: Vec<Found> = Vec::new();
        for (n, (_, now, inside)) in entries.iter().enumerate() {
            let who = whom(now);
            let place = kept.iter().position(|(_, other)| who.is_some() && *other == who);
            let joined = place.and_then(|place| {
                let first = kept[place].0;
                // Two that were the same before are no business of a join.
                let former = |n: usize| {
                    let (own, party) = (format!("{at}/{n}"), format!("{at}/{n}/party"));
                    let named = entries[n].2.iter().find(|(_, field)| field.at == own || field.at == party);
                    named.map(|(former, _)| former.clone())
                };
                let (one, other) = (former(first), former(n));
                Some((place, first, one.clone().or(other.clone())?, other.or(one)?))
            });
            let Some((place, first, one, other)) = joined else {
                kept.push((n, who));
                items.push(now.clone());
                notes.push(inside.clone());
                continue;
            };
            let whole = |n: usize| ChangedField { at: format!("{at}/{n}"), was: Some(entries[n].0.clone()) };
            if !notes[place].iter().any(|(_, field)| *field == whole(first)) {
                notes[place] = vec![(one, whole(first))];
            }
            notes[place].push((other, whole(n)));
            merge(&mut items[place], now);
        }
        found.extend(notes.into_iter().flatten());
    }
}

/// What `entry` doesn't say and `other`, which is of the same person, does: such as a reviewer's answer.
pub(super) fn merge(entry: &mut Value, other: &Value) {
    if let (Value::Object(entry), Value::Object(other)) = (entry, other) {
        for (field, value) in other {
            entry.entry(field).or_insert_with(|| value.clone());
        }
    }
}

/// `key` as a step of a JSON pointer.
fn pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
pub(super) mod tests;
