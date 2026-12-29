//! Agent Hub's data layer: one local database holding everything the app
//! keeps, written only through [`Action`]s.
//!
//! - **Storage**: one SQLite file (`hub.db` in the app's data folder), in WAL
//!   mode so readers (the views, the sync engine, another instance of the
//!   app) never wait on the writer. Entities are typed Rust values kept as
//!   JSON in the `entities` table by kind and id; a domain that needs to
//!   query a field adds an index on it in its migration.
//! - **Writes**: [`Hub::apply`] runs an action in one transaction: the action
//!   validates, puts and deletes entities and queues outbound effects; its
//!   changes go to the change log, its effects to the outbox, and it all
//!   commits or none of it does. The one thing written otherwise is how the
//!   app is used, which is no change to the user's data (see [`app_usage`]).
//! - **Reads**: [`Hub::read`] gives a [`Reader`] over a read connection.
//! - **Changes**: [`Hub::subscribe`] hears every commit's changed entities,
//!   so views re-read what they show.
//! - **Observer**: [`Hub::observe`] installs the one function that sees, inside
//!   the transaction, each entity of its kinds an action wrote with what it was
//!   before, so what follows from a change is written with it.
//! - **Versions**: the schema carries its version; opening an older file
//!   backs it up first, then migrates it (see [`migrate`]); the copy goes once
//!   the app runs on the migrated file ([`Hub::remove_backups`]). Data kept in an
//!   older shape is converted at every start by the app's data migrations
//!   (see [`data_migrations`]).
//!
//! The sync engine (connectors that pull external data in and push queued
//! effects out) sits on top and writes through the same actions.

mod action;
pub mod app_usage;
pub mod catalog;
pub mod data_migrations;
mod entity;
pub mod history;
mod hub;
pub mod import;
mod legacy;
mod mentions;
pub mod migrate;
mod sections;
pub mod settings;
pub mod sync;
pub mod ui_state;
pub mod usage;

pub use action::{Action, Actor, Applied, Change, Changes, Effect, Op, Refused, Touched, Tx};
pub use entity::{Entity, Reader, SeqItem};
pub use hub::{Error, Hub};
pub use legacy::{backup_file, backup_folder};
pub use mentions::Except;
pub use rusqlite::types::ToSql;

#[cfg(test)]
mod tests;
