//! Data restored from a backup on another computer, or after losing this one's: what was going on when the backup was
//! made goes on nowhere by itself. Every thread is paused, as someone can pause it, so whatever comes for it later
//! waits too; the bots' automations are off; and what the app filed under the old data folder's path is under this
//! one's.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use ar_data::{Action as _, Entity, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};

use crate::bots::invalid;
use crate::policy::Policy;
use crate::processes::ProcessAction;
use crate::thread_data::{StoredDraft, StoredQueue, StoredThread, repo_key};
use crate::threads::{Pause, PausedBy, ThreadState};
use crate::{automations, bots};

/// That this data was restored, written with what follows from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restored {
    /// When the backup was made (Unix seconds).
    pub made: i64,
    /// The data folder it was made of.
    pub from: String,
    /// When it was restored.
    pub at: i64,
}

impl Entity for Restored {
    const KIND: &'static str = "restored";
    fn id(&self) -> String {
        "last".to_owned()
    }
}

/// Whether what follows from restoring the backup made at `made` of the folder `from` is done.
pub fn is_settled(read: &Reader<'_>, made: i64, from: &str) -> Result<bool, ar_data::Error> {
    Ok(read.get::<Restored>("last")?.is_some_and(|last| last.made == made && last.from == from))
}

/// Folders of the data folder `from` that threads are filed under by their path, and where they are in `to`.
fn moved<'a>(from: &str, to: &Path, bots: impl Iterator<Item = &'a str>) -> Vec<(String, PathBuf)> {
    // As the computer it's from writes its paths.
    let separator = if from.contains('/') { '/' } else { '\\' };
    let mut folders = vec![(format!("{from}{separator}no-repo"), to.join("no-repo"))];
    folders.extend(bots.map(|id| (format!("{from}{separator}bots{separator}{id}"), to.join("bots").join(id))));
    folders
}

/// The keys threads are filed under ([`repo_key`]) for folders of the data folder `from`, and those they have in `to`.
/// Nothing when that's the same folder.
pub fn moved_keys(read: &Reader<'_>, from: &str, to: &Path) -> Result<Vec<(String, String)>, ar_data::Error> {
    if Path::new(from) == to {
        return Ok(Vec::new());
    }
    let bots = bots::all(read)?;
    let folders = moved(from, to, bots.iter().map(|bot| bot.id.as_str()));
    Ok(folders.iter().map(|(old, new)| (repo_key(Path::new(old)), repo_key(new))).collect())
}

/// Puts the threads, bots and processes restored from a backup of the data folder `from` to rest, in the data folder
/// `to`, in an action's transaction.
pub fn settle(tx: &mut Tx<'_>, from: &str, to: &Path) -> Result<(), Refused> {
    if Path::new(from) != to {
        let separator = if from.contains('/') { '/' } else { '\\' };
        tx.move_paths(&format!("{from}{separator}"), &format!("{}{MAIN_SEPARATOR}", to.display()))?;
        file_again(tx, &moved_keys(&tx.read(), from, to).map_err(invalid)?)?;
    }
    // What ran there ended there, and nobody is told so now.
    ProcessAction::AppQuit.apply(tx)?;
    ProcessAction::forget_notices(tx)?;
    for bot in bots::all(&tx.read()).map_err(invalid)? {
        automations::pause_all(tx, &bot.id)?;
        automations::forget_notices(tx, &bot.id)?;
    }
    let now = tx.now();
    for mut thread in tx.read().all::<StoredThread>().map_err(invalid)? {
        let meta = &mut thread.meta;
        if meta.state == ThreadState::Done {
            continue;
        }
        let cut_off = match &meta.paused {
            Some(pause) => pause.interrupted,
            None => {
                meta.background
                    || matches!(meta.state, ThreadState::Running | ThreadState::Interrupted | ThreadState::Retrying)
            }
        };
        meta.state = ThreadState::Paused;
        meta.background = false;
        meta.resume_on_start = false;
        meta.retry = None;
        let by = PausedBy { name: "Agent Hub".into(), reason: Some("restored from a backup".into()), operator: false };
        meta.paused = Some(Pause { by: Some(by), ..Pause::limit(now, None, cut_off) });
        tx.put(&thread);
    }
    // What waits for a bot that never had a turn has no thread to be paused.
    for queue in tx.read().all::<StoredQueue>().map_err(invalid)? {
        if !queue.held {
            tx.put(&StoredQueue { held: true, ..queue });
        }
    }
    Ok(())
}

/// Files what's under the first key of each of `keys` under the second.
fn file_again(tx: &mut Tx<'_>, keys: &[(String, String)]) -> Result<(), Refused> {
    let new = |key: &str| keys.iter().find(|(old, _)| old == key).map(|(_, new)| new.clone());
    for mut thread in tx.read().all::<StoredThread>().map_err(invalid)? {
        if let Some(key) = new(&thread.repo_key) {
            thread.repo_key = key;
            tx.put(&thread);
        }
    }
    for mut queue in tx.read().all::<StoredQueue>().map_err(invalid)? {
        if let Some(key) = new(&queue.repo_key) {
            queue.repo_key = key;
            tx.put(&queue);
        }
    }
    for mut draft in tx.read().all::<StoredDraft>().map_err(invalid)? {
        if let Some(key) = new(&draft.repo_key) {
            tx.delete::<StoredDraft>(&draft.id());
            draft.repo_key = key;
            tx.put(&draft);
        }
    }
    for mut policy in tx.read().all::<Policy>().map_err(invalid)? {
        if let Some(key) = new(&policy.repo_key) {
            tx.delete::<Policy>(&policy.id());
            policy.repo_key = key;
            tx.put(&policy);
        }
    }
    Ok(())
}
