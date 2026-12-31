//! What the app remembers of its backups (`ar_backup` has the file): the last one, and those made by themselves, of
//! which only the newest stay. Each computer's own: restored data starts without.

use std::path::PathBuf;

use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};

/// How many of the daily backups stay.
pub const KEPT: usize = 7;
/// How long after the last backup the next daily one is made, in seconds.
pub const DAY: i64 = 24 * 60 * 60;

/// A backup that was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    pub file: PathBuf,
    /// Unix seconds.
    pub at: i64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backups {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Made>,
    /// The files made by themselves that are still kept, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub daily: Vec<PathBuf>,
    /// Whether they have a password, so that none is written without it when the keyring no longer has it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub password: bool,
}

const ID: &str = "backups";

impl Entity for Backups {
    const KIND: &'static str = "backups";
    fn id(&self) -> String {
        ID.to_owned()
    }
}

pub fn read(read: &Reader<'_>) -> Result<Backups, Error> {
    Ok(read.get(ID)?.unwrap_or_default())
}

/// Whether a daily backup is due at `now`. A last one from the future is from a clock set back since.
pub fn is_due(backups: &Backups, now: i64) -> bool {
    backups.last.as_ref().is_none_or(|last| !(last.at..last.at + DAY).contains(&now))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupAction {
    Made {
        made: Made,
        daily: bool,
    },
    /// These old daily ones are gone.
    Removed(Vec<PathBuf>),
    /// Whether the next ones have a password.
    Password(bool),
}

impl Action for BackupAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Made { .. } => "backup.made",
            Self::Removed(_) => "backup.removed",
            Self::Password(_) => "backup.password",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !matches!(tx.actor(), Actor::Operator | Actor::App) {
            return Err(Refused::NotAllowed("Only the app and its user make backups".into()));
        }
        let mut backups = read(&tx.read()).map_err(|err| Refused::Invalid(err.to_string()))?;
        match self {
            Self::Made { made, daily } => {
                if *daily {
                    backups.daily.push(made.file.clone());
                }
                backups.last = Some(made.clone());
            }
            Self::Removed(files) => backups.daily.retain(|file| !files.contains(file)),
            Self::Password(on) => backups.password = *on,
        }
        tx.put(&backups);
        Ok(())
    }
}

/// Forgets them, in an action's transaction: they're another computer's.
pub fn forget(tx: &mut Tx<'_>) {
    tx.delete::<Backups>(ID);
}

#[cfg(test)]
mod tests {
    use ar_data::Hub;

    use super::*;

    #[test]
    fn a_daily_backup_is_due_a_day_after_the_last_of_any_kind() {
        let hub = Hub::in_memory().unwrap();
        let now = || hub.read(read).unwrap();
        assert!(is_due(&now(), 5));
        let made = |at| Made { file: format!("/b/{at}").into(), at, bytes: 1 };
        hub.apply(&Actor::Operator, &BackupAction::Made { made: made(100), daily: false }).unwrap();
        assert!(!is_due(&now(), 100 + DAY - 1) && is_due(&now(), 100 + DAY));
        assert!(is_due(&now(), 50), "the clock was set back");
        hub.apply(&Actor::App, &BackupAction::Made { made: made(200), daily: true }).unwrap();
        assert_eq!(now().daily, [PathBuf::from("/b/200")]);
        hub.apply(&Actor::App, &BackupAction::Password(true)).unwrap();
        hub.apply(&Actor::App, &BackupAction::Removed(now().daily)).unwrap();
        assert_eq!(now(), Backups { last: Some(made(200)), daily: Vec::new(), password: true });
        assert!(hub.apply(&Actor::Agent { thread: "t".into() }, &BackupAction::Password(false)).is_err());
    }
}
