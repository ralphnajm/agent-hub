//! Putting back what a join changed ([`Undo`]), for [`super::by_hand`]: whoever was found to be someone
//! else is named again where they were ([`PersonJoin::changed`](super::join::PersonJoin)), in what still
//! names the person they were joined with there.
//!
//! What was written since then names only that person. Where it can be told which account it's of, it
//! goes along too: all that's on a host where only the one split off has an account, and a Linear
//! ticket by the account Linear last said has it. The rest stays until the host sends it again.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use ar_data::data_migrations::EntityRow;
use ar_data::sync::{Unsent, Waiting};
use ar_data::{Entity, Reader, Refused, Tx};

use super::join::{ChangedField, PersonJoin, Rewrite, merge, renamed, rewrite_all};
use crate::data::{HistoryEntry, invalid};
use crate::model::{OPERATOR, Task};
use crate::remote::Host;

/// Who is split off whom, with what of theirs is known to be whose.
pub(super) struct Undo<'a> {
    /// The id of the one split off.
    pub former: &'a str,
    /// The id of the one who stays.
    pub kept: &'a str,
    /// The join that's undone; none for an account that never was someone of its own.
    pub join: Option<&'a PersonJoin>,
    /// The hosts where only the one split off has an account.
    pub hosts: &'a [Host],
    /// The Linear accounts of each.
    pub accounts: [BTreeSet<String>; 2],
}

/// Names the one split off where they are meant.
pub(super) fn undo(tx: &mut Tx<'_>, undo: &Undo<'_>) -> Result<(), Refused> {
    let mut changed: BTreeMap<(String, String), Vec<ChangedField>> = BTreeMap::new();
    for place in undo.join.into_iter().flat_map(|join| &join.changed) {
        changed.entry((place.kind.clone(), place.id.clone())).or_default().extend(place.fields.iter().cloned());
    }
    // What the operator did here on an item of a host is theirs, whosever the account.
    let hosts = if undo.kept == OPERATOR { &[][..] } else { undo.hosts };
    let hosted = hosts.iter().map(|host| hosted(&tx.read(), *host)).collect::<Result<Vec<_>, _>>()?;
    let [theirs, others] = &undo.accounts;
    let mut pass = Pass {
        former: undo.former,
        kept: undo.kept,
        changed,
        hosted: hosted.into_iter().flatten().collect(),
        theirs: crate::hosted::issues_held_by(tx, theirs)?,
        others: crate::hosted::issues_held_by(tx, others)?,
    };
    rewrite_all(tx, &mut pass)
}

/// All that's on `host` and names people, by kind and id.
fn hosted(read: &Reader<'_>, host: Host) -> Result<Vec<(String, String)>, Refused> {
    const ITEMS: [&str; 4] =
        [Task::KIND, crate::PullRequest::KIND, crate::Project::KIND, crate::documents::Document::KIND];
    let of = |kind: &str| {
        format!("(SELECT i.id FROM entities i WHERE i.kind = '{kind}' AND json_extract(i.body, '$.remote.host') = ?2)")
    };
    let subject =
        |name: &str, kind: &str| format!("(id LIKE '{name}:%' AND substr(id, {}) IN {})", name.len() + 2, of(kind));
    let conditions =
        ITEMS.map(|kind| (kind, "json_extract(body, '$.remote.host') = ?2".to_owned())).into_iter().chain([
            (HistoryEntry::KIND, format!("json_extract(body, '$.task') IN {}", of(Task::KIND))),
            (
                crate::documents::DocVersion::KIND,
                format!("json_extract(body, '$.document') IN {}", of(crate::documents::Document::KIND)),
            ),
            (crate::ProjectUpdate::KIND, format!("json_extract(body, '$.project') IN {}", of(crate::Project::KIND))),
            (
                crate::InboxEntry::KIND,
                format!("{} OR {}", subject("ticket", Task::KIND), subject("pull_request", crate::PullRequest::KIND)),
            ),
        ]);
    let mut found = Vec::new();
    for (kind, condition) in conditions {
        let rows = EntityRow::matching(read, kind, &condition, &[&host.key()]).map_err(invalid)?;
        found.extend(rows.into_iter().map(|row| (kind.to_owned(), row.id)));
    }
    Ok(found)
}

struct Pass<'a> {
    former: &'a str,
    kept: &'a str,
    /// Where the join changed who's named, by kind and id.
    changed: BTreeMap<(String, String), Vec<ChangedField>>,
    /// What only the one split off can be meant in.
    hosted: BTreeSet<(String, String)>,
    /// The tickets that are assigned in Linear to an account of the one split off, and of the other.
    theirs: BTreeSet<String>,
    others: BTreeSet<String>,
}

impl Rewrite for Pass<'_> {
    fn rows(&self, read: &Reader<'_>, kind: &str) -> Result<Vec<EntityRow>, Refused> {
        // The filters of a view call the operator `me`.
        let me = if self.kept == OPERATOR { "\"me\"" } else { self.kept };
        let named = "instr(body, ?2) OR instr(body, ?3)";
        let mut rows = EntityRow::matching(read, kind, named, &[&self.kept, &me]).map_err(invalid)?;
        rows.retain(|row| {
            let key = (kind.to_owned(), row.id.clone());
            self.changed.contains_key(&key)
                || self.hosted.contains(&key)
                || (kind == Task::KIND && self.theirs.contains(&row.id))
        });
        Ok(rows)
    }

    fn body(&mut self, kind: &str, id: &str, body: &mut Value, _: Option<&str>) -> bool {
        let before = body.clone();
        let key = (kind.to_owned(), id.to_owned());
        let fields = self.changed.get(&key).map_or(&[][..], Vec::as_slice);
        self.put_back(body, fields);
        // Where both were in a list, one of them was here before the join.
        if self.hosted.contains(&key) && fields.iter().all(|field| field.was.is_none()) {
            let all = BTreeMap::from([(self.kept.to_owned(), self.former.to_owned())]);
            renamed(&all, body, None);
        }
        if kind == Task::KIND
            && let Some(assignee) = body.get_mut("assignee")
        {
            if self.theirs.contains(id) && names(assignee, self.kept) {
                name(assignee, self.former);
            } else if self.others.contains(id) && names(assignee, self.former) {
                name(assignee, self.kept);
            }
        }
        *body != before
    }

    fn effect(&mut self, effect: &mut Waiting) -> bool {
        let Some(fields) = self.changed.get(&(Unsent::KIND.to_owned(), effect.id.clone())) else { return false };
        let before = (effect.payload.clone(), effect.field.clone());
        self.put_back(&mut effect.payload, fields);
        if effect.payload.get("person").is_some_and(|person| person == self.former)
            && effect.field.as_deref() == Some(&format!("watcher:{}", self.kept))
        {
            effect.field = Some(format!("watcher:{}", self.former));
        }
        before.0 != effect.payload || before.1 != effect.field
    }
}

impl Pass<'_> {
    /// Names the one split off at each of `fields` that still names the other. The lists both were in
    /// come first: with the entry that went back in its place, the rest are where they were.
    fn put_back(&self, body: &mut Value, fields: &[ChangedField]) {
        let mut lists: BTreeMap<&str, Vec<(usize, &Value)>> = BTreeMap::new();
        for field in fields {
            let (Some(was), Some((within, last))) = (&field.was, field.at.rsplit_once('/')) else { continue };
            match (body.pointer_mut(within), last.parse()) {
                (Some(Value::Array(_)), Ok(n)) => lists.entry(within).or_default().push((n, was)),
                // Where a board's column was scrolled to, which the other's took over if it had no place.
                (Some(Value::Object(columns)), _) => {
                    let column = last.replace("~1", "/").replace("~0", "~");
                    let took = column.replace(&format!("-{}", self.former), &format!("-{}", self.kept));
                    if columns.get(&took) == Some(was) {
                        columns.remove(&took);
                    }
                    columns.entry(column).or_insert_with(|| was.clone());
                }
                _ => {}
            }
        }
        for (list, mut entries) in lists {
            entries.sort_by_key(|(n, _)| *n);
            if let Some(Value::Array(items)) = body.pointer_mut(list) {
                self.part(items, &entries);
            }
        }
        for field in fields.iter().filter(|field| field.was.is_none()) {
            // The watcher of an effect is only an id.
            if field.at == "/person" && body.get("person").is_some_and(|person| person == self.kept) {
                body["person"] = json!(self.former);
                continue;
            }
            if let Some(value) = body.pointer_mut(&field.at)
                && names(value, self.kept)
            {
                name(value, self.former);
                continue;
            }
            // It moved in its list since, in which each person is once.
            let place = field.at.strip_suffix("/party").unwrap_or(&field.at);
            if let Some((list, _)) = place.rsplit_once('/')
                && let Some(Value::Array(items)) = body.pointer_mut(list)
                && let Some(entry) = items.iter_mut().find(|entry| names(whom(entry), self.kept))
            {
                name(whom_mut(entry), self.former);
            }
        }
    }

    /// Has a list both were in, `entries` of it as they were, name each again. Nothing when the one who
    /// stays was taken off since: then both were.
    fn part(&self, items: &mut Vec<Value>, entries: &[(usize, &Value)]) {
        let at = |id: &str| items.iter().position(|entry| names(whom(entry), id));
        let (Some(place), None) = (at(self.kept), at(self.former)) else { return };
        let of = |id: &str| entries.iter().filter(|(_, was)| names(whom(was), id)).copied().collect::<Vec<_>>();
        let (kept, former) = (of(self.kept), of(self.former));
        // Untouched since: what the other one said goes back to them.
        if let Some((_, own)) = kept.first() {
            let ids = BTreeMap::from([(self.former.to_owned(), self.kept.to_owned())]);
            let mut both = entries.iter().map(|(_, was)| {
                let mut entry = (*was).clone();
                renamed(&ids, &mut entry, None);
                plain(entry)
            });
            let mut merged = both.next().unwrap_or_default();
            both.for_each(|other| merge(&mut merged, &other));
            if plain(items[place].clone()) == merged {
                items[place] = (*own).clone();
            }
        }
        for (n, was) in former {
            items.insert(n.min(items.len()), was.clone());
        }
    }
}

/// Whom an entry of a list is: itself, or its party, as a reviewer has.
fn whom(entry: &Value) -> &Value {
    entry.get("party").unwrap_or(entry)
}

fn whom_mut(entry: &mut Value) -> &mut Value {
    if entry.get("party").is_some() { &mut entry["party"] } else { entry }
}

/// Whether `value` is the name of the person `id`, in any of the ways there are ([`super::join`]).
fn names(value: &Value, id: &str) -> bool {
    match value {
        Value::Object(fields) => match fields.get("type").and_then(Value::as_str) {
            Some("person") => fields.get("id").is_some_and(|other| other == id),
            Some("operator") => id == OPERATOR,
            _ => false,
        },
        Value::String(text) => match text.split_once(':') {
            Some(("person" | "watcher", other)) => other == id,
            _ => id == OPERATOR && matches!(text.as_str(), "me" | OPERATOR),
        },
        _ => false,
    }
}

/// Has `value`, which names someone, name the person `id`.
fn name(value: &mut Value, id: &str) {
    *value = match value {
        Value::String(text) if text.starts_with("watcher:") => json!(format!("watcher:{id}")),
        Value::String(_) => json!(format!("person:{id}")),
        _ => json!({"type": "person", "id": id}),
    };
}

/// `value` with the operator named in one way, as an actor and as a party.
fn plain(value: Value) -> Value {
    match value {
        Value::Object(fields) if fields.get("type").is_some_and(|kind| kind == OPERATOR) => {
            json!({"type": "person", "id": OPERATOR})
        }
        Value::Object(fields) => fields.into_iter().map(|(key, value)| (key, plain(value))).collect(),
        Value::Array(items) => items.into_iter().map(plain).collect(),
        value => value,
    }
}
