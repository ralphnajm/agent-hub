use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ar_store::durable;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const VERSION: u32 = 1;
const MAX_AGE: Duration = Duration::from_hours(24);

pub(crate) struct Cache(pub PathBuf);

#[derive(Serialize, Deserialize)]
pub(crate) struct Entry<T> {
    version: u32,
    saved_at: SystemTime,
    pub value: T,
}

impl<T> Entry<T> {
    pub fn fresh(&self) -> bool {
        is_fresh(self.saved_at)
    }
}

impl Cache {
    pub fn read<T: DeserializeOwned>(&self, path: &Path) -> Option<Entry<T>> {
        let bytes = fs::read(self.0.join(path)).ok()?;
        let entry: Entry<T> = serde_json::from_slice(&bytes).ok()?;
        (entry.version == VERSION).then_some(entry)
    }

    pub fn save<T: Serialize>(&self, path: &Path, value: T) {
        let entry = Entry { version: VERSION, saved_at: SystemTime::now(), value };
        if let Ok(bytes) = serde_json::to_vec(&entry) {
            let _ = self.write(path, &bytes);
        }
    }

    pub fn avatar(&self, login: &str) -> Option<(PathBuf, bool)> {
        let path = self.0.join(avatar_path(login));
        let metadata = path.metadata().ok()?;
        if !metadata.is_file() || metadata.len() == 0 {
            return None;
        }
        let fresh = metadata.modified().is_ok_and(is_fresh);
        Some((path, fresh))
    }

    pub fn save_avatar(&self, login: &str, png: &[u8]) -> Option<PathBuf> {
        let path = avatar_path(login);
        self.write(&path, png).ok()?;
        Some(self.0.join(path))
    }

    /// Removes the answers this kept for each commit once.
    pub fn remove_commits(&self) {
        match fs::remove_dir_all(self.0.join("commits")) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                tracing::warn!("Could not remove the commit authors kept from before: {err}");
            }
            _ => {}
        }
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        fs::create_dir_all(&self.0)?;
        // The durable helper uses a fixed temporary filename. Serialize writes
        // across simultaneous requests and separate app processes.
        let lock: File =
            OpenOptions::new().create(true).truncate(false).write(true).open(self.0.join(".profiles.lock"))?;
        lock.lock()?;
        durable::write_atomic(&self.0.join(path), bytes)
    }
}

fn avatar_path(login: &str) -> PathBuf {
    Path::new("avatars").join(format!("{login}.png"))
}

fn is_fresh(saved_at: SystemTime) -> bool {
    saved_at.elapsed().is_ok_and(|age| age < MAX_AGE)
}
