//! Anthropic's Claude Agent SDK, which Claude Code's adapter needs and Agent Hub may not pass on:
//! it's downloaded from Anthropic's npm package on the machine of a user who has Claude Code.
//!
//! What to fetch is pinned in `adapters/claude-agent-sdk.json`, and `adapters/README.md` has what the
//! adapter expects of the folder. The archive is checked against npm's SHA-512 before anything of it is
//! read, unpacked beside the folder and renamed into place, so the folder is there whole or not at all.
//! Nothing of the package is ever run here.

use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write as _};
use std::path::{Component, Path, PathBuf};

use ar_http::{Http, Request};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde::Deserialize;
use sha2::{Digest as _, Sha512};

/// The pin the adapter was built with.
const PIN: &str = include_str!("../../../adapters/claude-agent-sdk.json");
/// The most an archive may have; the pinned one has under 2 MB.
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// What an unpacking under way is named, beside the versions.
const PARTIAL: &str = ".partial-";

/// Which SDK the adapter wants, and where it is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Pin {
    pub package: String,
    pub version: String,
    pub url: String,
    /// npm's: `sha512-` and the archive's SHA-512 in base64.
    pub integrity: String,
}

impl Pin {
    /// The one this build's adapter wants.
    pub fn built_in() -> Self {
        Self::parse(PIN).expect("adapters/claude-agent-sdk.json is a pin")
    }

    pub fn parse(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }
}

/// npm's integrity of `archive`, as a [`Pin`] has it.
pub fn integrity(archive: &[u8]) -> String {
    format!("sha512-{}", BASE64_STANDARD.encode(Sha512::digest(archive)))
}

/// Why the SDK couldn't be downloaded. Its `Display` ends a sentence for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// npm couldn't be reached.
    Offline,
    /// The download didn't come to its end, with what `curl` said.
    Broken(String),
    /// npm answered with this HTTP status.
    Refused(u16),
    /// What came isn't what's pinned.
    WrongFile,
    /// The archive has something that doesn't belong in the folder.
    BadArchive(String),
    /// It couldn't be written.
    Disk(String),
    /// Whoever asked for it no longer waits.
    Stopped,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline => f.write_str("no connection"),
            Self::Broken(_) => f.write_str("the download broke off"),
            Self::Refused(status) => write!(f, "an error there ({status})"),
            Self::WrongFile | Self::BadArchive(_) => f.write_str("it isn't the file expected"),
            Self::Disk(reason) => write!(f, "it can't be saved ({reason})"),
            Self::Stopped => f.write_str("it was stopped"),
        }
    }
}

impl std::error::Error for Problem {}

impl From<io::Error> for Problem {
    fn from(err: io::Error) -> Self {
        Self::Disk(err.to_string())
    }
}

/// An SDK that's there. Keep it as long as an agent runs with it: a newer Agent Hub doesn't remove its
/// folder meanwhile.
#[derive(Debug)]
pub struct Sdk {
    /// The folder, as an absolute path: `AGENT_HUB_CLAUDE_SDK`.
    pub folder: PathBuf,
    /// Shared by those that use this version; none where the file system has no locks.
    _in_use: Option<File>,
}

/// The versions downloaded, a folder each in `dir`.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
    pin: Pin,
    http: Http,
}

impl Store {
    /// `dir` is an absolute path.
    pub fn new(dir: impl Into<PathBuf>, pin: Pin, http: Http) -> Self {
        Self { dir: dir.into(), pin, http }
    }

    pub fn pin(&self) -> &Pin {
        &self.pin
    }

    fn folder(&self) -> PathBuf {
        self.dir.join(&self.pin.version)
    }

    /// The pinned SDK, if it's there.
    pub fn installed(&self) -> Option<Sdk> {
        // Taken before it looks, so that the folder isn't removed in between.
        let in_use = match self.lock_file(&self.pin.version).map(|file| (file.try_lock_shared(), file)) {
            Ok((Ok(()), file)) => Some(file),
            // It's being removed.
            Ok((Err(TryLockError::WouldBlock), _)) => return None,
            _ => None,
        };
        let folder = self.folder();
        self.is_whole(&folder).then_some(Sdk { folder, _in_use: in_use })
    }

    fn is_whole(&self, folder: &Path) -> bool {
        #[derive(Deserialize)]
        struct Package {
            name: String,
            version: String,
        }
        let package = fs::read(folder.join("package.json")).ok();
        let package = package.and_then(|json| serde_json::from_slice::<Package>(&json).ok());
        package.is_some_and(|package| package.name == self.pin.package && package.version == self.pin.version)
            && folder.join("sdk.mjs").is_file()
    }

    /// Downloads the pinned SDK, in place of what's in its folder. Blocks; ends early once `stop` turns true.
    pub fn install(&self, stop: &dyn Fn() -> bool) -> Result<Sdk, Problem> {
        let archive = self.download(stop)?;
        if integrity(&archive) != self.pin.integrity {
            return Err(Problem::WrongFile);
        }
        fs::create_dir_all(&self.dir)?;
        // Removed when this ends, however it does.
        let partial = tempfile::Builder::new().prefix(PARTIAL).tempdir_in(&self.dir)?;
        let next = partial.path().join("next");
        fs::create_dir(&next)?;
        unpack(&archive, &next)?;
        if !self.is_whole(&next) {
            return Err(Problem::BadArchive(format!("it isn't {} {}", self.pin.package, self.pin.version)));
        }
        let folder = self.folder();
        if folder.exists() {
            fs::rename(&folder, partial.path().join("before"))?;
        }
        fs::rename(&next, &folder)?;
        self.installed().ok_or_else(|| Problem::Disk("the folder is gone".into()))
    }

    fn download(&self, stop: &dyn Fn() -> bool) -> Result<Vec<u8>, Problem> {
        let answer = self.http.send_bytes_until(&Request::download(&self.pin.url, MAX_BYTES), stop);
        if stop() {
            return Err(Problem::Stopped);
        }
        match answer {
            Ok((response, archive)) if response.ok() => Ok(archive),
            Ok((response, _)) => Err(Problem::Refused(response.status)),
            Err(ar_http::Error::Offline(reason)) => {
                tracing::info!("Could not reach npm: {reason}");
                Err(Problem::Offline)
            }
            Err(ar_http::Error::Failed(reason)) => Err(Problem::Broken(reason)),
        }
    }

    /// Removes the versions other than the pinned one that nothing uses, and what an unpacking cut
    /// short left. Not while another [`Self::install`] runs.
    pub fn remove_old(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == self.pin.version || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let in_use = if name.starts_with(PARTIAL) {
                None
            } else {
                match self.lock_file(&name) {
                    Ok(file) if file.try_lock().is_ok() => Some(file),
                    _ => continue,
                }
            };
            match fs::remove_dir_all(entry.path()) {
                Ok(()) if in_use.is_some() => {
                    let _ = fs::remove_file(self.lock_path(&name));
                }
                Ok(()) => {}
                Err(err) => tracing::warn!("Could not remove the Claude Agent SDK in {name}: {err}"),
            }
        }
    }

    fn lock_path(&self, version: &str) -> PathBuf {
        self.dir.join(format!("{version}.lock"))
    }

    fn lock_file(&self, version: &str) -> io::Result<File> {
        // Its folder is made only by a download.
        File::options().read(true).write(true).create(true).truncate(false).open(self.lock_path(version))
    }
}

/// Writes the files in the `package/` of `archive` into `folder`, and nothing if any entry is anything
/// but a file or folder in there.
fn unpack(archive: &[u8], folder: &Path) -> Result<(), Problem> {
    let read = |err: io::Error| Problem::BadArchive(err.to_string());
    let open = || tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in open().entries().map_err(read)? {
        place(&entry.map_err(read)?)?;
    }
    for entry in open().entries().map_err(read)? {
        let mut entry = entry.map_err(read)?;
        let Some((path, is_dir)) = place(&entry)? else { continue };
        let path = folder.join(path);
        if is_dir {
            fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(read)?;
        let mut file = File::create(&path)?;
        file.write_all(&bytes)?;
        // On disk before the folder has its name, which says that it's whole.
        file.sync_all()?;
    }
    Ok(())
}

/// Where `entry` goes in the folder, and whether it's a folder itself; none for the archive's own headers.
fn place<R: Read>(entry: &tar::Entry<'_, R>) -> Result<Option<(PathBuf, bool)>, Problem> {
    let kind = entry.header().entry_type();
    if kind.is_pax_global_extensions() {
        return Ok(None);
    }
    let path = entry.path().map_err(|err| Problem::BadArchive(err.to_string()))?;
    let refused = || Problem::BadArchive(format!("it has {} ({kind:?})", path.display()));
    if !(kind.is_file() || kind.is_dir()) {
        return Err(refused());
    }
    let inside = path.strip_prefix("package").map_err(|_| refused())?;
    if !inside.components().all(|part| matches!(part, Component::Normal(_))) {
        return Err(refused());
    }
    if inside.as_os_str().is_empty() && !kind.is_dir() {
        return Err(refused());
    }
    Ok(Some((inside.to_path_buf(), kind.is_dir())))
}

#[cfg(all(test, unix))]
mod tests;
