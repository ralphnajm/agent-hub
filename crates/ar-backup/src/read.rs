//! Unpacking a backup.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write as _};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use age::DecryptError;
use age::secrecy::SecretString;

use crate::{COMPLETE, FORMAT, Failure, MANIFEST, Manifest, Room, Run};

const AGE: &[u8] = b"age-encryption.org/";
const ZSTD: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd];
/// The most work a file may ask for to try a password: 16 times what [`crate::write`] does.
const MOST_WORK: u8 = 22;
/// How large a file is that's waited for to be on the disk, such as the database.
const SYNCED: u64 = 1024 * 1024;

/// Whether the backup `file` has a password; fails when it's no backup.
pub fn needs_password(file: &Path) -> Result<bool, Failure> {
    let read = |err: io::Error| Failure::Io(file.to_path_buf(), err.to_string());
    let mut start = Vec::new();
    File::open(file).map_err(read)?.take(AGE.len() as u64).read_to_end(&mut start).map_err(read)?;
    if start.starts_with(AGE) {
        Ok(true)
    } else if start.starts_with(ZSTD) {
        Ok(false)
    } else if start.is_empty() || AGE.starts_with(&start) || ZSTD.starts_with(&start) {
        Err(Failure::CutOff)
    } else {
        Err(Failure::NotABackup)
    }
}

/// Unpacks the backup `file` into the folder `into`, which must be empty. `check` sees what it's of before the rest
/// is read. What's there after a failure is of no use.
pub fn unpack(
    file: &Path,
    password: Option<&str>,
    into: &Path,
    check: &dyn Fn(&Manifest) -> Result<(), Failure>,
    run: Run<'_>,
) -> Result<Manifest, Failure> {
    let encrypted = needs_password(file)?;
    let opened = File::open(file).map_err(|err| Failure::Io(file.to_path_buf(), err.to_string()))?;
    let input = Input { file: opened, ended: Rc::default(), failed: Rc::default() };
    let (ended, failed) = (input.ended.clone(), input.failed.clone());
    let why = |err: &io::Error| {
        if let Some(err) = failed.borrow_mut().take() {
            Failure::Io(file.to_path_buf(), err.to_string())
        } else if err.kind() == io::ErrorKind::UnexpectedEof {
            Failure::CutOff
        } else if encrypted && ended.get() {
            Failure::CutOffOrDamaged
        } else {
            Failure::Damaged
        }
    };
    let input = BufReader::new(input);
    let mut unpacker = Unpacker { into, check, run, room: Room(run.room), why: &why };
    if !encrypted {
        return unpacker.all(input);
    }
    let decrypting = |err: DecryptError| match err {
        DecryptError::Io(err) => why(&err),
        DecryptError::DecryptionFailed | DecryptError::NoMatchingKeys | DecryptError::KeyDecryptionFailed => {
            Failure::WrongPassword
        }
        DecryptError::UnknownFormat => Failure::NotABackup,
        _ => Failure::Damaged,
    };
    let decryptor = age::Decryptor::new_buffered(input).map_err(&decrypting)?;
    if !decryptor.is_scrypt() {
        return Err(Failure::NotABackup);
    }
    let mut identity = age::scrypt::Identity::new(SecretString::from(password.unwrap_or_default().to_owned()));
    identity.set_max_work_factor(MOST_WORK);
    let plain = decryptor.decrypt(std::iter::once(&identity as _)).map_err(&decrypting)?;
    unpacker.all(BufReader::new(plain))
}

struct Unpacker<'a> {
    into: &'a Path,
    check: &'a dyn Fn(&Manifest) -> Result<(), Failure>,
    run: Run<'a>,
    room: Room,
    /// What a failure to read means.
    why: &'a dyn Fn(&io::Error) -> Failure,
}

impl Unpacker<'_> {
    fn all(&mut self, input: impl BufRead) -> Result<Manifest, Failure> {
        let why = self.why;
        let mut archive = tar::Archive::new(zstd::Decoder::with_buffer(input).map_err(|err| why(&err))?);
        let (mut manifest, mut complete) = (None, false);
        let mut links = Vec::new();
        for entry in archive.entries().map_err(|err| why(&err))? {
            let mut entry = entry.map_err(|err| why(&err))?;
            let name = inside(&entry.path().map_err(|err| why(&err))?).ok_or(Failure::Damaged)?;
            if manifest.is_none() {
                if name != Path::new(MANIFEST) {
                    return Err(Failure::NotABackup);
                }
                let mut text = Vec::new();
                entry.read_to_end(&mut text).map_err(|err| why(&err))?;
                // Of a later layout, only its version and the app's are sure to be there.
                let found: serde_json::Value = serde_json::from_slice(&text).map_err(|_| Failure::NotABackup)?;
                if found["format"].as_u64().is_none_or(|format| format > u64::from(FORMAT)) {
                    return Err(Failure::Newer(found["app"].as_str().unwrap_or_default().to_owned()));
                }
                let found = serde_json::from_value(found).map_err(|_| Failure::Damaged)?;
                (self.check)(&found)?;
                manifest = Some(found);
                continue;
            }
            if name == Path::new(COMPLETE) {
                complete = true;
                continue;
            }
            let path = self.into.join(&name);
            let kind = entry.header().entry_type();
            if kind.is_dir() {
                std::fs::create_dir_all(&path).map_err(|err| Failure::writing(&path, &err))?;
            } else if kind.is_symlink() {
                let target = entry.link_name().ok().flatten().ok_or(Failure::Damaged)?.into_owned();
                links.push((path, target));
            } else if kind.is_file() {
                self.file(&mut entry, &path)?;
            }
        }
        // To its end, where the checksum of it all is.
        io::copy(&mut archive.into_inner(), &mut io::sink()).map_err(|err| why(&err))?;
        let manifest = manifest.filter(|_| complete).ok_or(Failure::CutOff)?;
        // Last, so that nothing was written through one.
        for (path, target) in links {
            link(&target, &path).map_err(|err| Failure::writing(&path, &err))?;
        }
        Ok(manifest)
    }

    fn file(&mut self, entry: &mut tar::Entry<'_, impl Read>, path: &Path) -> Result<(), Failure> {
        let writing = |err: io::Error| Failure::writing(path, &err);
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(writing)?;
        }
        let mut file = File::options().write(true).create_new(true).open(path).map_err(writing)?;
        let mut buffer = vec![0; 128 * 1024];
        loop {
            if (self.run.stop)() {
                return Err(Failure::Stopped);
            }
            let read = entry.read(&mut buffer).map_err(|err| (self.why)(&err))?;
            if read == 0 {
                break;
            }
            self.room.take(read).and_then(|()| file.write_all(&buffer[..read])).map_err(writing)?;
        }
        let modified = UNIX_EPOCH + Duration::from_secs(entry.header().mtime().unwrap_or_default());
        file.set_modified(modified).map_err(writing)?;
        set_mode(&file, entry.header().mode().unwrap_or(0o600)).map_err(writing)?;
        // On the disk before it's said to be there. Thousands of small ones would take minutes.
        if entry.size() >= SYNCED { file.sync_all().map_err(writing) } else { Ok(()) }
    }
}

/// `path` as one inside a folder; none if it leads out of it.
pub(crate) fn inside(path: &Path) -> Option<PathBuf> {
    let parts: Option<PathBuf> = path
        .components()
        .filter(|part| *part != Component::CurDir)
        .map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    parts.filter(|path| !path.as_os_str().is_empty())
}

#[cfg(unix)]
fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    // The user can always write it, to change or remove it later.
    file.set_permissions(std::fs::Permissions::from_mode(mode & 0o777 | 0o600))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn set_mode(_file: &File, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn link(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// Making one needs privileges there, and what it points to is of another computer: it's left out.
#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn link(target: &Path, path: &Path) -> io::Result<()> {
    tracing::warn!("Left out the link {} to {}", path.display(), target.display());
    Ok(())
}

/// The file being read, which keeps whether it came to its end, and what the disk said when it failed.
struct Input {
    file: File,
    ended: Rc<Cell<bool>>,
    failed: Rc<RefCell<Option<io::Error>>>,
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.file.read(buf) {
            Ok(read) => {
                self.ended.set(self.ended.get() || read == 0);
                Ok(read)
            }
            Err(err) => {
                let kind = err.kind();
                self.failed.borrow_mut().get_or_insert(err);
                Err(kind.into())
            }
        }
    }
}
