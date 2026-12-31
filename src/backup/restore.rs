//! Restoring a backup, in two halves. While the app runs on its empty data, the backup is unpacked beside it and
//! looked at ([`stage`]). Then the app starts again and, before it opens anything, puts that in place of its own
//! ([`put_in_place`]) and to rest ([`settle`]). Stopped anywhere, the next start goes on or starts over: the data is
//! the empty one or the whole restored one, never half of it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use ar_backup::{Failure, Manifest};
use ar_data::{Actor, Error, Hub, Refused};
use ar_store::bots::Bot;
use ar_store::settings;
use ar_store::settings::store::Store;
use ar_store::thread_data::StoredThread;
use ar_store::{durable, restored};
use ar_tasks::Task;

use super::{DATABASE, FOLDERS, THREADS};

/// Where a backup is unpacked, in the data folder.
const STAGED: &str = "restoring";
/// In it once all of it is there; beside the data until what follows from restoring is done.
const READY: &str = "restored.json";

/// Whether the app is to start again as it quits.
static RESTART: AtomicBool = AtomicBool::new(false);
/// Whether this start put a backup in place.
static RESTORED: AtomicBool = AtomicBool::new(false);

/// Whether nothing is there yet that a backup would take the place of.
pub fn is_offered(hub: &Hub) -> bool {
    hub.read(|read| Ok(read.count::<StoredThread>()? + read.count::<Task>()? + read.count::<Bot>()? == 0))
        .unwrap_or_default()
}

/// Unpacks the backup `file` beside the data, for the next start to put in place; blocks for as long as it takes.
pub fn stage(file: &Path, password: Option<&str>) -> Result<(), Failure> {
    let data = settings::data_dir();
    let staged = data.join(STAGED);
    let done = stage_in(&staged, file, password);
    if let Err(err) = &done {
        tracing::error!("Could not restore {}: {err}", file.display());
        let _ = std::fs::remove_dir_all(&staged);
    }
    done
}

fn stage_in(staged: &Path, file: &Path, password: Option<&str>) -> Result<(), Failure> {
    let _ = std::fs::remove_dir_all(staged);
    std::fs::create_dir_all(staged).map_err(|err| Failure::writing(staged, &err))?;
    let readable = |manifest: &Manifest| {
        if manifest.schema > ar_data::migrate::latest() {
            return Err(Failure::Newer(manifest.app.clone()));
        }
        Ok(())
    };
    let manifest = ar_backup::unpack(file, password, staged, &readable, super::run())?;
    // It opens and has what a database of the app's has.
    Hub::read_file(&staged.join(DATABASE), |read| read.count_where::<StoredThread>("1", &[]))
        .map_err(|_| Failure::Damaged)?;
    let ready = staged.join(READY);
    let manifest = serde_json::to_vec(&manifest).unwrap_or_default();
    durable::write_atomic(&ready, &manifest).map_err(|err| Failure::writing(&ready, &err))
}

/// Puts what's staged in place of the data, before anything opens it. What was restored, while what follows from
/// that isn't done ([`settle`]).
pub fn put_in_place() -> Result<Option<Manifest>, Error> {
    let data = settings::data_dir();
    put_in(&data).map_err(|err| {
        Error::Refused(Refused::Invalid(format!("The backup couldn't be put in place in {}: {err}", data.display())))
    })
}

fn put_in(data: &Path) -> std::io::Result<Option<Manifest>> {
    let staged = data.join(STAGED);
    if staged.join(READY).is_file() {
        // Each once: what was moved already isn't staged any more.
        for name in FOLDERS.into_iter().chain([THREADS]) {
            let (from, to) = (staged.join(name), data.join(name));
            if from.exists() {
                if to.exists() {
                    std::fs::remove_dir_all(&to)?;
                }
                std::fs::rename(from, to)?;
            }
        }
        let from = staged.join(DATABASE);
        if from.exists() {
            // The log of the one it takes the place of, first: it would be taken for this one's.
            for log in ["-wal", "-shm"] {
                match std::fs::remove_file(data.join(format!("{DATABASE}{log}"))) {
                    Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
                    _ => {}
                }
            }
            std::fs::rename(from, data.join(DATABASE))?;
        }
        std::fs::rename(staged.join(READY), data.join(READY))?;
    }
    if staged.exists() {
        std::fs::remove_dir_all(&staged)?;
    }
    match std::fs::read(data.join(READY)) {
        Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Has nothing of the data just restored go on by itself, before anything reads it.
pub fn settle(hub: &Hub, manifest: &Manifest) -> Result<(), Error> {
    settle_in(hub, manifest, &settings::data_dir())?;
    RESTORED.store(true, Ordering::Release);
    tracing::info!(made = manifest.at, from = manifest.data_dir, app = manifest.app, "Restored a backup");
    Ok(())
}

fn settle_in(hub: &Hub, manifest: &Manifest, data: &Path) -> Result<(), Error> {
    let failed =
        |err: std::io::Error| Error::Refused(Refused::Invalid(format!("The backup isn't all in place: {err}")));
    let (from, to) = (&manifest.data_dir, data.to_path_buf());
    for (old, new) in hub.read(|read| restored::moved_keys(read, from, &to))? {
        let (old, new) = (data.join(THREADS).join(old), data.join(THREADS).join(new));
        if old.is_dir() && !new.exists() {
            std::fs::rename(old, new).map_err(failed)?;
        }
    }
    let settle = ar_tasks::restored::Settle { made: manifest.at, from: from.clone(), to };
    hub.apply(&Actor::App, &settle)?;
    std::fs::remove_file(data.join(READY)).map_err(failed)
}

/// Turns off the daily backup, which went to a folder of the other computer's. Of a hub that isn't the app's yet.
pub fn turn_off_daily(hub: &std::sync::Arc<Hub>) {
    if let Err(err) = Store::new(hub.clone()).try_update(|settings| settings.backup.daily = false) {
        tracing::error!("Could not turn off the daily backup: {err}");
    }
}

/// Whether this start restored a backup.
pub fn was_restored() -> bool {
    RESTORED.load(Ordering::Acquire)
}

/// Has the app start again once it has quit.
pub fn start_again() {
    RESTART.store(true, Ordering::Release);
}

/// Becomes the app anew, if it's to start again: the same process, so nothing waits for it to end. Called as the
/// last thing before it would exit.
#[cfg(target_os = "linux")]
pub fn become_new() {
    use std::os::unix::process::CommandExt as _;

    if !RESTART.load(Ordering::Acquire) {
        return;
    }
    // The AppImage rather than the program in it, whose folder goes with it.
    let program = std::env::var_os("APPIMAGE").map(std::path::PathBuf::from).or_else(|| std::env::current_exe().ok());
    if let Some(program) = program {
        tracing::info!(program = %program.display(), "Starting again with the restored data");
        let err = std::process::Command::new(&program).args(std::env::args_os().skip(1)).exec();
        tracing::error!("Could not start {} again: {err}", program.display());
    }
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;
