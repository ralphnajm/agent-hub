//! Actions: the only way anything is written.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::entity::{Entity, Reader, SeqItem};
use crate::hub::Error;
use crate::sync::RemoteField;

/// Who an action is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Actor {
    /// The user, through the interface.
    Operator,
    /// An agent, through the app's tools, in thread `thread`.
    Agent {
        thread: String,
    },
    Bot {
        id: String,
    },
    /// The app itself, such as a scheduler or an import.
    App,
    /// A sync connector, writing what it pulled from an external service.
    Connector {
        name: String,
    },
}

/// Why an action didn't apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    NotAllowed(String),
    Invalid(String),
    NotFound(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAllowed(why) | Self::Invalid(why) | Self::NotFound(why) => f.write_str(why),
        }
    }
}

/// A change to the data: it validates and writes through [`Tx`], all at once
/// or not at all.
pub trait Action {
    /// Such as `usage.record`, for the change log.
    fn name(&self) -> &'static str;
    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused>;
}

/// What happened to an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Put,
    Delete,
}

/// One entity an action changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: &'static str,
    pub id: String,
    pub op: Op,
}

/// What one commit changed, as subscribers hear it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changes {
    /// The change log's position after the commit.
    pub seq: i64,
    pub changes: Vec<Change>,
}

impl Changes {
    /// The kinds of entities changed.
    pub fn kinds(&self) -> BTreeSet<&'static str> {
        self.changes.iter().map(|change| change.kind).collect()
    }

    /// Whether entities of `kind` changed.
    pub fn touches(&self, kind: &str) -> bool {
        self.changes.iter().any(|change| change.kind == kind)
    }
}

/// Something an action asks of an external service, for its connector to
/// carry out after the commit (through the outbox: retried, idempotent by `id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Effect {
    pub id: String,
    pub connector: String,
    pub kind: String,
    pub payload: Value,
}

/// What an applied action did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub changes: Changes,
    pub effects: Vec<Effect>,
}

/// An entity an action wrote or removed, as [`crate::Hub::observe`]'s observers see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Touched {
    pub kind: &'static str,
    pub id: String,
    before: Option<Arc<str>>,
}

impl Touched {
    /// It as it was before the action, if there was one. What it is now is the transaction's to read.
    pub fn before<T: Entity>(&self) -> Result<Option<T>, Error> {
        self.before.as_deref().map(|body| crate::entity::parse(body, &self.id)).transpose()
    }
}

/// An action's transaction: reads and writes, recorded for the change log.
pub struct Tx<'a> {
    pub(crate) tx: Transaction<'a>,
    pub(crate) changes: Vec<Change>,
    pub(crate) effects: Vec<Effect>,
    pub(crate) fields: Vec<(usize, RemoteField, Value)>,
    pub(crate) actor: &'a Actor,
    pub(crate) now: i64,
    pub(crate) error: Option<Error>,
    /// The kinds the observers want, whose rows are kept in `touched` as they were before their first write.
    pub(crate) observed: Vec<&'static str>,
    pub(crate) touched: BTreeMap<(&'static str, String), Option<Arc<str>>>,
}

impl std::fmt::Debug for Tx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tx").field("changes", &self.changes).field("effects", &self.effects).finish_non_exhaustive()
    }
}

impl Tx<'_> {
    /// Reads, seeing this action's own writes.
    pub fn read(&self) -> Reader<'_> {
        Reader { conn: &self.tx }
    }

    /// Who the action is for.
    pub fn actor(&self) -> &Actor {
        self.actor
    }

    /// When the action runs (Unix seconds).
    pub fn now(&self) -> i64 {
        self.now
    }

    /// Writes `entity`, replacing the one with its id.
    pub fn put<T: Entity>(&mut self, entity: &T) {
        self.put_entity(T::KIND, entity.id(), entity);
    }

    /// [`Self::put`], for something from before that's only now brought in, such as by a first import: the
    /// observers don't hear of it, as it's no news.
    pub fn put_unobserved<T: Entity>(&mut self, entity: &T) {
        self.put(entity);
        self.touched.remove(&(T::KIND, entity.id()));
    }

    /// From here on, nothing this action writes is news to the observers: all of it is brought in from before, such
    /// as by a first import.
    pub fn unobserved(&mut self) {
        self.observed.clear();
    }

    /// What `write` writes is no news to the observers, while the rest of the action is: the same facts written
    /// another way, such as under another id. Before the action writes any of them for another reason.
    pub fn quietly<R>(&mut self, write: impl FnOnce(&mut Self) -> R) -> R {
        let observed = std::mem::take(&mut self.observed);
        let done = write(self);
        self.observed = observed;
        done
    }

    /// Keeps entity `id` as it is, before the action's first write to it, when an observer wants its kind.
    fn touch(&mut self, kind: &'static str, id: &str) {
        if !self.observed.contains(&kind) || self.touched.contains_key(&(kind, id.to_owned())) {
            return;
        }
        let before = self
            .tx
            .query_row("SELECT body FROM entities WHERE kind = ?1 AND id = ?2", params![kind, id], |row| {
                row.get::<_, String>(0)
            })
            .optional();
        match before {
            Ok(before) => {
                self.touched.insert((kind, id.to_owned()), before.map(Arc::from));
            }
            Err(err) => self.fail(err.into()),
        }
    }

    /// What the action wrote of the kinds the observers want; from here on nothing more is noted.
    pub(crate) fn take_touched(&mut self) -> Vec<Touched> {
        self.observed.clear();
        let touched = std::mem::take(&mut self.touched);
        touched.into_iter().map(|((kind, id), before)| Touched { kind, id, before }).collect()
    }

    pub(crate) fn put_entity(&mut self, kind: &'static str, id: String, entity: &impl Serialize) {
        self.touch(kind, &id);
        let written = serde_json::to_string(entity).map_err(|err| Error::Corrupt(err.to_string())).and_then(|body| {
            self.tx
                .execute(
                    "INSERT INTO entities (kind, id, body, updated_at) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (kind, id) DO UPDATE SET body = excluded.body, updated_at = excluded.updated_at",
                    params![kind, id, body, self.now],
                )
                .map_err(Error::from)
        });
        match written {
            Ok(_) => self.changes.push(Change { kind, id, op: Op::Put }),
            Err(err) => self.fail(err),
        }
    }

    /// Removes the entity `id` of kind `T`, if there is one.
    pub fn delete<T: Entity>(&mut self, id: &str) {
        self.delete_entity(T::KIND, id);
    }

    pub(crate) fn delete_entity(&mut self, kind: &'static str, id: &str) {
        self.touch(kind, id);
        match self.tx.execute("DELETE FROM entities WHERE kind = ?1 AND id = ?2", params![kind, id]) {
            Ok(0) => {}
            Ok(_) => self.changes.push(Change { kind, id: id.to_owned(), op: Op::Delete }),
            Err(err) => self.fail(err.into()),
        }
    }

    /// Writes `item` at place `index` of `owner`'s sequence of `T`, replacing
    /// what's there. Subscribers hear one change of kind `T::KIND` for `owner`
    /// however many items the action writes.
    pub fn put_at<T: SeqItem>(&mut self, owner: &str, index: usize, item: &T) {
        self.put_sequence_item(T::KIND, owner, index, item);
    }

    pub(crate) fn put_sequence_item(&mut self, kind: &'static str, owner: &str, index: usize, item: &impl Serialize) {
        let written = serde_json::to_string(item).map_err(|err| Error::Corrupt(err.to_string())).and_then(|body| {
            self.tx
                .execute(
                    "INSERT INTO sequences (kind, owner, idx, body) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (kind, owner, idx) DO UPDATE SET body = excluded.body",
                    params![kind, owner, i64::try_from(index).unwrap_or(i64::MAX), body],
                )
                .map_err(Error::from)
        });
        match written {
            Ok(_) => self.sequence_changed(kind, owner, Op::Put),
            Err(err) => self.fail(err),
        }
    }

    /// Removes the items of `owner`'s sequence of `T` from place `from` on.
    pub fn truncate<T: SeqItem>(&mut self, owner: &str, from: usize) {
        let from = i64::try_from(from).unwrap_or(i64::MAX);
        match self.tx.execute(
            "DELETE FROM sequences WHERE kind = ?1 AND owner = ?2 AND idx >= ?3",
            params![T::KIND, owner, from],
        ) {
            Ok(0) => {}
            Ok(_) => self.sequence_changed(T::KIND, owner, Op::Delete),
            Err(err) => self.fail(err.into()),
        }
    }

    fn sequence_changed(&mut self, kind: &'static str, owner: &str, op: Op) {
        if !self.changes.iter().any(|change| change.kind == kind && change.id == owner && change.op == op) {
            self.changes.push(Change { kind, id: owner.to_owned(), op });
        }
    }

    /// Has every path in the data that starts with `from` start with `to`, for data moved to another folder or
    /// computer. Both end with a separator. Nobody hears of it: it's for before anything reads the data.
    pub fn move_paths(&mut self, from: &str, to: &str) -> Result<(), Refused> {
        if *self.actor != Actor::App {
            return Err(Refused::NotAllowed("Only the app moves its data".into()));
        }
        // As they are in JSON, without the quotes.
        let written = |text: &str| {
            let quoted = Value::from(text).to_string();
            quoted[1..quoted.len() - 1].to_owned()
        };
        let (from, to) = (written(from), written(to));
        for table in ["entities", "sequences"] {
            let sql = format!("UPDATE {table} SET body = replace(body, ?1, ?2) WHERE instr(body, ?1)");
            if let Err(err) = self.tx.execute(&sql, params![from, to]) {
                self.fail(err.into());
            }
        }
        Ok(())
    }

    /// Queues `kind` with `payload` for the connector `connector`, after the
    /// commit. Its id (the action's number and its place) is set as it's queued.
    pub fn effect(&mut self, connector: &str, kind: &str, payload: Value) {
        self.effects.push(Effect {
            id: String::new(),
            connector: connector.to_owned(),
            kind: kind.to_owned(),
            payload,
        });
    }

    /// Notes a write that failed; the action then rolls back as a whole.
    pub(crate) fn fail(&mut self, err: Error) {
        self.error.get_or_insert(err);
    }
}
