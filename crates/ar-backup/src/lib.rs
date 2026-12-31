//! A backup: one file with everything given to it, which says when it isn't whole.
//!
//! It's a tar compressed with zstd, and with a password that encrypted by age, so the usual tools open it without
//! Agent Hub (`age -d`, `zstd -d`, `tar -x`). The first entry, `backup.json`, is the [`Manifest`], and the last,
//! `complete.json`, is there only once all the others are. zstd checks what it unpacks and age every part of what it
//! decrypts, so a file that's cut off or changed is found out before anything of it is used ([`Failure`]).

mod read;
mod write;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use read::{needs_password, unpack};
pub use write::{Source, Written, write};

/// The latest version of the file's own layout.
pub const FORMAT: u32 = 1;

const MANIFEST: &str = "backup.json";
const COMPLETE: &str = "complete.json";

/// What a backup is of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// The version of the app that wrote it.
    pub app: String,
    /// The version of the database's schema.
    pub schema: i64,
    /// When it was made (Unix seconds).
    pub at: i64,
    /// The folder the data was in, which paths kept in the data start with.
    pub data_dir: String,
}

/// How a run goes on.
#[derive(Clone, Copy)]
pub struct Run<'a> {
    /// Asked between parts: whether to give up, as the app quits.
    pub stop: &'a dyn Fn() -> bool,
    /// How much fits before the disk counts as full, for tests: none for what the disk has.
    pub room: Option<u64>,
}

impl std::fmt::Debug for Run<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Run").field("room", &self.room).finish_non_exhaustive()
    }
}

/// Why there's no backup, or why one can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// No room is left on the disk of this folder.
    Full(PathBuf),
    /// The end of the file is missing.
    CutOff,
    /// The end of the file is missing or changed: encrypted, one can't be told from the other.
    CutOffOrDamaged,
    Damaged,
    WrongPassword,
    /// It's some other file.
    NotABackup,
    /// A newer version of the app wrote it.
    Newer(String),
    /// The app is quitting.
    Stopped,
    /// A file or folder can't be read or written, and why.
    Io(PathBuf, String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full(folder) => write!(f, "There's no room left on the disk of {}", folder.display()),
            Self::CutOff => f.write_str("This backup is cut off: the end of the file is missing"),
            Self::CutOffOrDamaged => f.write_str("This backup is cut off or damaged at its end"),
            Self::Damaged => f.write_str("This backup is damaged"),
            Self::WrongPassword => f.write_str("That isn't this backup's password"),
            Self::NotABackup => f.write_str("That file isn't a backup of Agent Hub"),
            Self::Newer(app) => {
                write!(f, "This backup is from a newer Agent Hub ({app}): update the app to restore it")
            }
            Self::Stopped => f.write_str("The app quit before it was done"),
            Self::Io(path, why) => write!(f, "{}: {why}", path.display()),
        }
    }
}

impl std::error::Error for Failure {}

impl Failure {
    /// Why writing to `path` failed.
    pub fn writing(path: &Path, err: &std::io::Error) -> Self {
        use std::io::ErrorKind::{QuotaExceeded, StorageFull};
        if matches!(err.kind(), StorageFull | QuotaExceeded) {
            let folder = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
            Self::Full(folder.to_path_buf())
        } else {
            Self::Io(path.to_path_buf(), err.to_string())
        }
    }
}

/// How much a run may still write, for tests of a full disk.
#[derive(Debug, Clone, Copy)]
struct Room(Option<u64>);

impl Room {
    fn take(&mut self, bytes: usize) -> std::io::Result<()> {
        let Some(left) = &mut self.0 else { return Ok(()) };
        *left = left
            .checked_sub(bytes as u64)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::StorageFull, "no room left"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
