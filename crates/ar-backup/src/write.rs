//! Writing a backup.

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use age::secrecy::SecretString;

use crate::{COMPLETE, Failure, MANIFEST, Manifest, Room, Run};

/// How the file is called while it's written: it takes its name once it's whole.
const PARTIAL: (&str, &str) = (".agent-hub-backup-", ".part");
/// How long one left by an app that was killed stays.
const LEFT: Duration = Duration::from_hours(24);
/// How hard a password is to try out: 2^18 rounds of scrypt, about a second and 256 MB each.
const WORK: u8 = if cfg!(test) { 4 } else { 18 };
const LEVEL: i32 = 3;

/// A file or folder that goes in.
#[derive(Debug, Clone)]
pub struct Source {
    pub path: PathBuf,
    /// What it's called in the backup, with `/` between folders.
    pub name: String,
    /// Whether there's no backup without all of it. Of any other, what can't be read is left out and counted.
    pub needed: bool,
}

/// A backup as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub bytes: u64,
    /// The files left out because they couldn't be read.
    pub left_out: Vec<PathBuf>,
}

/// Writes `sources` to `target`, in place only once it's whole, under `password` if there's one.
pub fn write(
    target: &Path,
    manifest: &Manifest,
    sources: &[Source],
    password: Option<&str>,
    run: Run<'_>,
) -> Result<Written, Failure> {
    let folder = target.parent().unwrap_or(Path::new("."));
    remove_left(folder);
    // Only the user reads it from the start, and it goes by itself if this fails.
    let partial = tempfile::Builder::new()
        .prefix(PARTIAL.0)
        .suffix(PARTIAL.1)
        .tempfile_in(folder)
        .map_err(|err| Failure::writing(folder, &err))?;
    let failed = Rc::new(RefCell::new(None));
    let sink = Sink { file: BufWriter::new(partial.as_file()), room: Room(run.room), failed: failed.clone(), run };
    let left_out = pack(sink, manifest, sources, password, run).map_err(|failure| {
        // What the disk said, rather than what each layer above made of it.
        if (run.stop)() {
            return Failure::Stopped;
        }
        match failed.borrow_mut().take() {
            Some(err) => Failure::writing(target, &err),
            None => failure,
        }
    })?;
    partial.as_file().sync_all().map_err(|err| Failure::writing(target, &err))?;
    let bytes = partial.as_file().metadata().map_or(0, |meta| meta.len());
    partial.persist(target).map_err(|err| Failure::writing(target, &err.error))?;
    Ok(Written { bytes, left_out })
}

fn pack(
    sink: Sink<'_>,
    manifest: &Manifest,
    sources: &[Source],
    password: Option<&str>,
    run: Run<'_>,
) -> Result<Vec<PathBuf>, Failure> {
    let other = |err: io::Error| Failure::Io(PathBuf::from("backup"), err.to_string());
    match password {
        None => {
            let (mut sink, left_out) = compress(sink, manifest, sources, run)?;
            sink.flush().map_err(other)?;
            Ok(left_out)
        }
        Some(password) => {
            let mut recipient = age::scrypt::Recipient::new(SecretString::from(password.to_owned()));
            recipient.set_work_factor(WORK);
            let encryptor = age::Encryptor::with_recipients(std::iter::once(&recipient as _))
                .map_err(|err| Failure::Io(PathBuf::from("backup"), err.to_string()))?;
            let encrypted = encryptor.wrap_output(sink).map_err(other)?;
            let (encrypted, left_out) = compress(encrypted, manifest, sources, run)?;
            encrypted.finish().and_then(|mut sink| sink.flush()).map_err(other)?;
            Ok(left_out)
        }
    }
}

fn compress<W: Write>(
    out: W,
    manifest: &Manifest,
    sources: &[Source],
    run: Run<'_>,
) -> Result<(W, Vec<PathBuf>), Failure> {
    let other = |err: io::Error| Failure::Io(PathBuf::from("backup"), err.to_string());
    let mut zstd = zstd::Encoder::new(out, LEVEL).map_err(other)?;
    zstd.include_checksum(true).map_err(other)?;
    let mut tar = tar::Builder::new(zstd);
    let mut packer = Packer { tar: &mut tar, run, left_out: Vec::new() };
    packer.bytes(MANIFEST, &serde_json::to_vec_pretty(manifest).unwrap_or_default())?;
    for source in sources {
        packer.add(&source.path, &source.name, source.needed)?;
    }
    packer.bytes(COMPLETE, b"{}")?;
    let left_out = packer.left_out;
    let out = tar.into_inner().and_then(zstd::Encoder::finish).map_err(other)?;
    Ok((out, left_out))
}

struct Packer<'a, W: Write> {
    tar: &'a mut tar::Builder<W>,
    run: Run<'a>,
    left_out: Vec<PathBuf>,
}

impl<W: Write> Packer<'_, W> {
    fn bytes(&mut self, name: &str, bytes: &[u8]) -> Result<(), Failure> {
        let mut header = header(tar::EntryType::Regular, 0o600, UNIX_EPOCH);
        header.set_size(bytes.len() as u64);
        self.tar.append_data(&mut header, name, bytes).map_err(|err| Failure::Io(name.into(), err.to_string()))
    }

    /// Adds `path` and all in it as `name`. What's gone meanwhile isn't there to back up.
    fn add(&mut self, path: &Path, name: &str, needed: bool) -> Result<(), Failure> {
        if (self.run.stop)() {
            return Err(Failure::Stopped);
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) => return self.unread(path, &err, needed),
        };
        let kind = meta.file_type();
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        let failed = |err: io::Error| Failure::Io(path.to_path_buf(), err.to_string());
        if kind.is_dir() {
            let entries = match std::fs::read_dir(path) {
                Ok(entries) => entries,
                Err(err) => return self.unread(path, &err, needed),
            };
            let mut header = header(tar::EntryType::Directory, mode(&meta), modified);
            self.tar.append_data(&mut header, format!("{name}/"), io::empty()).map_err(failed)?;
            let mut names: Vec<_> = entries.flatten().map(|entry| entry.file_name()).collect();
            names.sort();
            for child in names {
                let Some(text) = child.to_str() else {
                    self.left_out.push(path.join(&child));
                    continue;
                };
                self.add(&path.join(&child), &format!("{name}/{text}"), needed)?;
            }
        } else if kind.is_symlink() {
            let target = match std::fs::read_link(path) {
                Ok(target) => target,
                Err(err) => return self.unread(path, &err, needed),
            };
            let mut header = header(tar::EntryType::Symlink, 0o777, modified);
            self.tar.append_link(&mut header, name, target).map_err(failed)?;
        } else if kind.is_file() {
            let file = match File::open(path) {
                Ok(file) => file,
                Err(err) => return self.unread(path, &err, needed),
            };
            // As long as it is now: its header says so before its bytes, and it may be written to meanwhile.
            let size = file.metadata().map_or(0, |meta| meta.len());
            let mut header = header(tar::EntryType::Regular, mode(&meta), modified);
            header.set_size(size);
            let mut bytes = Exactly { file, left: size, failed: None };
            self.tar.append_data(&mut header, name, &mut bytes).map_err(failed)?;
            if let Some(err) = bytes.failed.take() {
                return self.unread(path, &err, needed);
            }
        }
        // Sockets and pipes hold nothing.
        Ok(())
    }

    fn unread(&mut self, path: &Path, err: &io::Error, needed: bool) -> Result<(), Failure> {
        if needed {
            return Err(Failure::Io(path.to_path_buf(), err.to_string()));
        }
        if err.kind() != io::ErrorKind::NotFound {
            tracing::warn!("Left out of the backup: {}: {err}", path.display());
            self.left_out.push(path.to_path_buf());
        }
        Ok(())
    }
}

fn header(kind: tar::EntryType, mode: u32, modified: SystemTime) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_size(0);
    header.set_mtime(modified.duration_since(UNIX_EPOCH).map_or(0, |at| at.as_secs()));
    header
}

#[cfg(unix)]
fn mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn mode(meta: &std::fs::Metadata) -> u32 {
    if meta.is_dir() { 0o755 } else { 0o644 }
}

/// As many bytes of a file as its header says: no more if it grew since, and zeros if it shrank.
struct Exactly {
    file: File,
    left: u64,
    failed: Option<io::Error>,
}

impl Read for Exactly {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = usize::try_from(self.left).unwrap_or(usize::MAX).min(buf.len());
        if most == 0 {
            return Ok(0);
        }
        let read = match &self.failed {
            Some(_) => 0,
            None => self.file.read(&mut buf[..most]).unwrap_or_else(|err| {
                self.failed = Some(err);
                0
            }),
        };
        let read = if read == 0 {
            buf[..most].fill(0);
            most
        } else {
            read
        };
        self.left -= read as u64;
        Ok(read)
    }
}

/// The file being written, which keeps what the disk said when it failed.
struct Sink<'a> {
    file: BufWriter<&'a File>,
    room: Room,
    failed: Rc<RefCell<Option<io::Error>>>,
    run: Run<'a>,
}

impl Sink<'_> {
    fn keep<T>(&self, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|err| {
            let kind = err.kind();
            self.failed.borrow_mut().get_or_insert(err);
            kind.into()
        })
    }
}

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if (self.run.stop)() {
            return Err(io::Error::other("stopped"));
        }
        let written = self.room.take(buf.len()).and_then(|()| self.file.write(buf));
        self.keep(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let flushed = self.file.flush();
        self.keep(flushed)
    }
}

/// Removes what a backup left in `folder` when the app was killed.
fn remove_left(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let partial = name.to_str().is_some_and(|name| name.starts_with(PARTIAL.0) && name.ends_with(PARTIAL.1));
        let old = || {
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok()?;
            SystemTime::now().duration_since(modified).ok()
        };
        if partial && old().is_some_and(|old| old > LEFT) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
