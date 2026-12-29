//! Cleaning up the app's own old files in the background, as the sync
//! engine's `storage` connector: the copies of the database made before a
//! migration, once the app runs on the migrated file and it's found sound;
//! and what agents left in the scratch pads of closed tickets
//! (`ar_store::storage_sweep`), once the user asked for it in Settings.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ar_data::sync::{Connector, ConnectorStatus, Context, Outcome, Schedule, SyncError, Trigger};
use ar_data::{Action, Effect, Entity as _, Error, Hub, Reader};
use ar_store::settings;
use ar_store::storage_sweep::{self, BotChats, CleanPad, CleanUp, Mentions, StorageAction, Verdict};
use ar_store::thread_data::{self, StoredThread};
use ar_store::threads::{ThreadState, ThreadStore};

use crate::clock::now;

/// How often it sweeps while the app runs, after the sweep at its start.
const SWEEP_EVERY: Duration = Duration::from_hours(24);

/// The folders a sweep reads.
struct Folders {
    threads: PathBuf,
    bots: PathBuf,
    bots_trash: PathBuf,
}

/// Sweeps the app's own old files.
pub struct StorageConnector {
    hub: Arc<Hub>,
    folders: Folders,
    /// Whether the copies of the database are to be looked at: once a run, and
    /// not when a migration of this start failed.
    backups: Cell<bool>,
    mentions: RefCell<Mentions>,
}

impl StorageConnector {
    /// `migrated`: this start's migrations of the data all went through.
    pub fn new(hub: Arc<Hub>, migrated: bool) -> Self {
        let folders = Folders {
            threads: settings::threads_dir(),
            bots: settings::bots_dir(),
            bots_trash: settings::bots_trash_dir(),
        };
        Self { hub, folders, backups: Cell::new(migrated), mentions: RefCell::default() }
    }

    fn remove_backups(&self) {
        if !self.backups.replace(false) {
            return;
        }
        match self.hub.remove_backups() {
            Ok(removed) => {
                for (file, bytes) in removed {
                    tracing::info!(file = %file.display(), bytes, "Removed a backup of the data layer, migrated since");
                }
            }
            Err(err) => tracing::error!("Kept the data layer's backups: {err}"),
        }
    }
}

/// A thread's scratch pad and what a sweep does with it.
struct Planned {
    thread: StoredThread,
    pad: PathBuf,
    verdict: Verdict,
}

/// What a sweep does with the scratch pads there are, `only` one thread's when given.
fn plan(
    read: &Reader<'_>,
    folders: &Folders,
    mentions: &mut Mentions,
    only: Option<&str>,
    now: i64,
) -> Result<Vec<Planned>, Error> {
    let threads = match only {
        Some(id) => read.get::<StoredThread>(id)?.into_iter().collect(),
        None => thread_data::all(read)?,
    };
    let store = ThreadStore::new(folders.threads.clone());
    let bots = BotChats::read(read, &folders.bots)?;
    let mut work = ar_tasks::data::work_by_thread(read)?;
    mentions.update(read, &[folders.bots.clone(), folders.bots_trash.clone()])?;
    let mut planned = Vec::new();
    for thread in threads {
        let pad = store.scratch_of(&thread);
        if !std::fs::symlink_metadata(&pad).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        let tickets = work.remove(&thread.meta.id).unwrap_or_default();
        let facts = storage_sweep::facts(read, &thread, &pad, tickets, &bots, mentions)?;
        planned.push(Planned { verdict: storage_sweep::verdict(&facts, now), thread, pad });
    }
    Ok(planned)
}

/// Whether thread `id` is still there and not running: a clean-up stops as it starts.
fn at_rest(ctx: &Context<'_>, id: &str) -> bool {
    let thread = ctx.read(|read| read.get::<StoredThread>(id));
    !ctx.is_stopping()
        && matches!(thread, Ok(Some(thread)) if !matches!(thread.meta.state, ThreadState::Running | ThreadState::Retrying))
}

impl Connector for StorageConnector {
    fn name(&self) -> &str {
        storage_sweep::CONNECTOR
    }

    fn schedule(&self) -> Schedule {
        Schedule { interval: Some(SWEEP_EVERY), triggers: vec![Trigger::Change(CleanUp::KIND)], ..Schedule::default() }
    }

    /// The files are local: always there to sweep.
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        self.remove_backups();
        let mut mentions = self.mentions.borrow_mut();
        let planned = ctx.read(|read| plan(read, &self.folders, &mut mentions, None, now()))?;
        let mut pads = Vec::new();
        for planned in planned.into_iter().filter(|planned| planned.verdict == Verdict::Clean) {
            if ctx.is_stopping() {
                return Ok(Vec::new());
            }
            let bytes = storage_sweep::doomed(&planned.pad).bytes;
            if bytes > 0 {
                pads.push(CleanPad { thread: planned.thread.meta.id, bytes });
            }
        }
        let bytes: u64 = pads.iter().map(|pad| pad.bytes).sum();
        tracing::info!(pads = pads.len(), bytes, "Looked for old scratch pads");
        Ok(vec![Box::new(StorageAction::Swept { pads })])
    }

    /// Cleans a pad, if every rule still says so.
    fn push(&self, effect: &Effect, ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        if effect.kind != storage_sweep::CLEAN {
            return Ok(Outcome::Rejected { message: format!("The storage sweep doesn't do {}", effect.kind) });
        }
        let pad: CleanPad = serde_json::from_value(effect.payload.clone())
            .map_err(|err| SyncError::Failed(format!("Unreadable request: {err}")))?;
        let mut mentions = self.mentions.borrow_mut();
        let planned = ctx.read(|read| plan(read, &self.folders, &mut mentions, Some(&pad.thread), now()))?;
        let freed = match planned.first() {
            Some(Planned { verdict: Verdict::Clean, pad: folder, .. }) => {
                let freed = storage_sweep::clean(folder, &|| at_rest(ctx, &pad.thread));
                tracing::info!(folder = %folder.display(), freed, "Cleaned up an old scratch pad");
                freed
            }
            Some(Planned { verdict, pad: folder, .. }) => {
                tracing::info!(folder = %folder.display(), "Kept a scratch pad after all: {verdict:?}");
                0
            }
            None => 0,
        };
        ctx.apply_effect(effect, &StorageAction::Cleaned { pad, freed })?;
        Ok(Outcome::Done)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use std::path::Path;
    use std::time::Instant;

    use ar_data::sync::Engine;
    use ar_data::{Actor, Refused, Tx};
    use ar_store::storage_sweep::Doomed;
    use ar_tasks::{Task, ThreadRef};
    use serde_json::json;

    use super::*;

    const LONG_AGO: i64 = 1_000;

    struct Seed(Vec<StoredThread>, Vec<Task>);

    impl Action for Seed {
        fn name(&self) -> &'static str {
            "test.seed"
        }
        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            self.0.iter().for_each(|thread| tx.put(thread));
            self.1.iter().for_each(|task| tx.put(task));
            Ok(())
        }
    }

    /// A thread whose ticket `n` was closed long ago, saying `purpose`.
    fn worked(id: &str, n: u64, purpose: &str) -> (StoredThread, Task) {
        let repo = Path::new("/work/demo");
        let thread = json!({ "repo_key": thread_data::repo_key(repo), "id": id, "agent": "hub", "title": id,
            "created": LONG_AGO, "updated": LONG_AGO, "state": "idle" });
        let task = json!({ "id": format!("t{n}"), "title": id, "purpose": purpose, "status": "done",
            "created_by": { "type": "operator" }, "created": LONG_AGO, "updated": LONG_AGO,
            "threads": { "executing": ThreadRef { repo: repo.into(), id: id.into() } } });
        (serde_json::from_value(thread).unwrap(), serde_json::from_value(task).unwrap())
    }

    /// Runs the connector until nothing is left to clean.
    fn sweep(hub: &Arc<Hub>, connector: StorageConnector, done: impl Fn() -> bool) {
        let engine = Engine::start(hub, vec![Box::new(connector)]).unwrap();
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(30), "the sweep didn't end");
            std::thread::sleep(Duration::from_millis(20));
        }
        engine.shutdown();
    }

    #[test]
    fn a_sweep_removes_nothing_before_it_may_and_checks_again_before_each_pad() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(Hub::open(&dir.path().join("hub.db")).unwrap());
        let folders = || Folders {
            threads: dir.path().join("threads"),
            bots: dir.path().join("bots"),
            bots_trash: dir.path().join("trash"),
        };
        let connector = |migrated| StorageConnector {
            hub: hub.clone(),
            folders: folders(),
            backups: Cell::new(migrated),
            mentions: RefCell::default(),
        };
        // The second's ticket names its pad.
        let rows = [worked("aa-1-0", 1, ""), worked("bb-1-0", 2, "Kept in bb-1-0.scratch")];
        let pads = rows.each_ref().map(|(thread, _)| ThreadStore::new(folders().threads).scratch_of(thread));
        for pad in &pads {
            std::fs::create_dir_all(pad.join("target")).unwrap();
            std::fs::write(pad.join("target/app"), "x".repeat(10_000)).unwrap();
            std::fs::write(pad.join("notes.md"), "notes").unwrap();
        }
        let (threads, tasks) = rows.into_iter().unzip();
        hub.apply(&Actor::App, &Seed(threads, tasks)).unwrap();
        let backup = hub.backup().unwrap().unwrap();
        let summary = || hub.read(storage_sweep::summary).unwrap();

        // Only measured; and the backup stays, as a migration failed.
        sweep(&hub, connector(false), || summary().is_some());
        assert_eq!(summary().unwrap().pads, 1);
        assert!(pads.iter().all(|pad| pad.join("target/app").exists()));
        assert!(backup.exists());

        // Both queued, as if the second was named only since.
        hub.apply(&Actor::Operator, &StorageAction::CleanUp).unwrap();
        let queued = ["aa-1-0", "bb-1-0"].map(|id| CleanPad { thread: id.into(), bytes: 1 });
        let actor = Actor::Connector { name: storage_sweep::CONNECTOR.into() };
        hub.apply(&actor, &StorageAction::Swept { pads: queued.into() }).unwrap();
        sweep(&hub, connector(true), || {
            hub.pending_effects(storage_sweep::CONNECTOR).unwrap().is_empty()
                && !pads[0].join("target").exists()
                && summary().is_some_and(|summary| summary.cleaning == 0)
        });
        assert!(pads[0].join("notes.md").exists());
        assert!(pads[1].join("target/app").exists(), "named: kept whole");
        assert!(!backup.exists(), "migrated, and sound");
    }

    /// What a sweep would do with the scratch pads of a real data folder, only
    /// read, given a copy of its database: a line a pad, then what goes from
    /// each. `AR_STORAGE_DATA` is the folder and `AR_STORAGE_DB` the copy.
    #[test]
    #[ignore = "plans a sweep of a data folder given in the environment"]
    #[allow(clippy::print_stdout)]
    fn plans_a_sweep_of_a_data_folder() {
        let var = |name: &str| PathBuf::from(std::env::var(name).unwrap_or_else(|_| panic!("{name}")));
        let data = var("AR_STORAGE_DATA");
        let db = var("AR_STORAGE_DB");
        assert!(
            !db.starts_with(&data) || db.components().any(|part| part.as_os_str() == "db"),
            "a copy, not the app's"
        );
        let folders =
            Folders { threads: data.join("threads"), bots: data.join("bots"), bots_trash: data.join("trash/bots") };
        let hub = Hub::open(&db).unwrap();
        let mut mentions = Mentions::default();
        let started = Instant::now();
        let planned = hub.read(|read| plan(read, &folders, &mut mentions, None, now())).unwrap();
        println!("# planned in {:?}", started.elapsed());
        let started = Instant::now();
        hub.read(|read| plan(read, &folders, &mut mentions, Some(&planned[0].thread.meta.id), now())).unwrap();
        println!("# checked one again in {:?}", started.elapsed());
        let mut totals = BTreeMap::<String, (usize, u64)>::new();
        for Planned { thread, pad, verdict } in &planned {
            let bytes = ar_repo::worktree::disk_use(pad);
            let goes = if *verdict == Verdict::Clean { storage_sweep::doomed(pad) } else { Doomed::default() };
            let total = totals.entry(format!("{verdict:?}")).or_default();
            *total = (total.0 + 1, total.1 + bytes);
            if goes.bytes > 0 {
                let total = totals.entry("What goes".into()).or_default();
                *total = (total.0 + 1, total.1 + goes.bytes);
            }
            println!("PAD\t{verdict:?}\t{bytes}\t{}\t{}\t{}", goes.bytes, pad.display(), thread.meta.title);
            for path in goes.paths {
                println!("GOES\t{}\t{}", ar_repo::worktree::disk_use_of(std::slice::from_ref(&path)), path.display());
            }
        }
        for (verdict, (pads, bytes)) in totals {
            println!("TOTAL\t{verdict}\t{pads}\t{bytes}");
        }
    }
}
