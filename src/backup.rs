//! Backing up everything to one file ([`ar_backup`]) and restoring it at the first start of an empty app
//! ([`restore`]). What goes in is named in [`sources`]: the database, attached files and the bots' folders. Never the
//! keyring's values, nor the files that stand in for it, nor what the app makes or fetches again.

pub mod restore;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ar_backup::{FORMAT, Failure, Manifest, Run, Source, Written};
use ar_data::{Actor, Hub};
use ar_store::backups::{self, BackupAction, KEPT, Made};
use ar_store::settings;

use crate::clock::now;
use crate::config;

/// The database's name, in the data folder and in a backup.
const DATABASE: &str = "hub.db";
/// The folders of the data folder that go in whole.
const FOLDERS: [&str; 4] = ["bots", "trash", "tasks", "reviewed"];
/// The one of which only the files attached in chats do: agents' builds and copies fill the rest.
const THREADS: &str = "threads";
/// Where the database is copied to while a backup is made, in the data folder.
const COPY: &str = "backing-up";

/// Set as the app quits.
static QUITTING: AtomicBool = AtomicBool::new(false);

/// Has a backup being made or restored give up, as the app quits.
pub fn quit() {
    QUITTING.store(true, Ordering::Release);
}

fn run() -> Run<'static> {
    Run { stop: &|| QUITTING.load(Ordering::Acquire), room: test_room() }
}

/// A test hook (debug builds), as no check can fill a disk: how many bytes fit, as the file `AR_TEST_DISK_ROOM`
/// names says while it's there.
fn test_room() -> Option<u64> {
    let file = std::env::var_os("AR_TEST_DISK_ROOM").filter(|_| cfg!(debug_assertions))?;
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
}

/// Removes what a backup or a restore cut short left in the data folder.
pub fn clean_up() {
    let copy = settings::data_dir().join(COPY);
    if copy.exists()
        && let Err(err) = std::fs::remove_dir_all(&copy)
    {
        tracing::warn!("Could not remove {}: {err}", copy.display());
    }
}

/// What goes into a backup of the data folder `data`, whose database was copied to `database`.
fn sources(data: &Path, database: PathBuf) -> Vec<Source> {
    let mut sources = vec![Source { path: database, name: DATABASE.into(), needed: true }];
    let whole = |name: String| Source { path: data.join(&name), name, needed: false };
    sources.extend(FOLDERS.map(|name| whole(name.into())));
    let names = |folder: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    };
    for repo in names(&data.join(THREADS)) {
        for pad in names(&data.join(THREADS).join(&repo)) {
            let attached = format!("{THREADS}/{repo}/{pad}/attachments");
            if pad.ends_with(".scratch") && data.join(&attached).is_dir() {
                sources.push(whole(attached));
            }
        }
    }
    sources
}

/// Makes a backup of everything in `folder`, while the app goes on; blocks for as long as it takes. A `daily` one
/// takes the place of the oldest of those before.
pub fn back_up(hub: &Hub, folder: &Path, password: Option<&str>, daily: bool) -> Result<Written, Failure> {
    let data = settings::data_dir();
    let made = make(hub, &data, folder, password, daily);
    clean_up();
    match &made {
        Ok(written) => {
            tracing::info!(bytes = written.bytes, left_out = written.left_out.len(), daily, "Made a backup");
            forget_old(hub);
        }
        Err(err) => tracing::error!(daily, "Could not make a backup: {err}"),
    }
    made
}

fn make(hub: &Hub, data: &Path, folder: &Path, password: Option<&str>, daily: bool) -> Result<Written, Failure> {
    // Never made here: a disk that isn't there would be taken for an empty folder.
    if !folder.is_dir() {
        return Err(Failure::Io(folder.to_path_buf(), "the folder isn't there".into()));
    }
    let real = |path: &Path| ar_repo::canonical(path).unwrap_or_else(|_| path.to_path_buf());
    if real(folder).starts_with(real(data)) {
        return Err(Failure::Io(folder.to_path_buf(), "that's in Agent Hub's own data folder".into()));
    }
    clean_up();
    let copy = data.join(COPY);
    std::fs::create_dir_all(&copy).map_err(|err| Failure::writing(&copy, &err))?;
    let database = copy.join(DATABASE);
    hub.copy_to(&database).map_err(|err| {
        if err.is_disk_full() {
            Failure::Full(data.to_path_buf())
        } else {
            Failure::Io(database.clone(), err.to_string())
        }
    })?;
    let at = now();
    let manifest = Manifest {
        format: FORMAT,
        app: config::VERSION.to_owned(),
        schema: ar_data::migrate::latest(),
        at,
        data_dir: data.to_string_lossy().into_owned(),
    };
    let file = folder.join(file_name(at, password.is_some()));
    let written = ar_backup::write(&file, &manifest, &sources(data, database), password, run())?;
    let made = BackupAction::Made { made: Made { file, at, bytes: written.bytes }, daily };
    if let Err(err) = hub.apply(&Actor::App, &made) {
        tracing::error!("Could not note the backup: {err}");
    }
    Ok(written)
}

/// Such as `Agent Hub 2026-12-31 14.33.05.tar.zst`: what the usual tools know it by.
fn file_name(at: i64, encrypted: bool) -> String {
    let time = jiff::Timestamp::from_second(at).unwrap_or_default().to_zoned_datetime(jiff::tz::TimeZone::system());
    let encrypted = if encrypted { ".age" } else { "" };
    format!("{} {}.tar.zst{encrypted}", config::APP_NAME, time.strftime("%Y-%m-%d %H.%M.%S"))
}

/// Removes the oldest daily backups over [`KEPT`]: only files the app noted as it made them.
fn forget_old(hub: &Hub) {
    let daily = hub.read(backups::read).unwrap_or_default().daily;
    let old = &daily[..daily.len().saturating_sub(KEPT)];
    let gone = |file: &&PathBuf| match std::fs::remove_file(file) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!("Could not remove the old backup {}: {err}", file.display());
            false
        }
        _ => true,
    };
    let removed: Vec<PathBuf> = old.iter().filter(gone).cloned().collect();
    if !removed.is_empty()
        && let Err(err) = hub.apply(&Actor::App, &BackupAction::Removed(removed))
    {
        tracing::error!("Could not note the old backups removed: {err}");
    }
}

#[cfg(test)]
mod tests;
