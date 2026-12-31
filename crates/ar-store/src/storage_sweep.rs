//! Cleaning up the scratch pads agents left behind: at the start, once a day
//! and when the user asks, the `storage` connector looks at the scratch pad of
//! every thread the app knows and finds what may go ([`verdict`], [`doomed`]).
//! It only measures until the user first asks for it (Clean up in Settings,
//! [`CleanUp`]); from then on every sweep cleans.
//!
//! Two safeguards keep what was made for the user. A pad anything names is
//! left whole ([`Mentions`]): a ticket, comment, document, pull request, a
//! message in any conversation, a bot's file. And documents, pictures and what
//! was pasted into the chat always stay, but inside build output and copies of
//! repositories.
//!
//! What a sweep finds lands as one [`StorageAction::Swept`], which queues an
//! effect a pad; the connector asks everything again just before it removes.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use ar_data::{Action, Actor, Entity, Error, Except, Reader, Refused, Tx};
use ar_repo::worktree;

use crate::bots::Bot;
use crate::thread_data::{self, StoredThread, repo_key};
use crate::threads::{SCRATCH_PAD, ThreadState};
use crate::{processes, thread_data::TRANSCRIPT};

/// The connector's name.
pub const CONNECTOR: &str = "storage";
/// The effect that cleans a thread's scratch pad (`{thread}`).
pub const CLEAN: &str = "clean_scratch_pad";
/// How long a thread's tickets must have been closed, and the thread quiet (seconds).
pub const WAIT: i64 = 14 * 86_400;

/// What a scratch pad's folder is called, after its thread's id.
const SUFFIX: &str = ".scratch";
/// How long what names the pads is followed by its changes before it's all read again.
const MENTIONS_FOR: Duration = Duration::from_hours(1);

/// The user asked for old scratch pads to be cleaned up: once there, every sweep does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanUp {
    /// When they last asked (Unix seconds).
    pub at: i64,
}

impl CleanUp {
    const ID: &'static str = "scratch_pads";
}

impl Entity for CleanUp {
    const KIND: &'static str = "storage_clean_up";
    fn id(&self) -> String {
        Self::ID.to_owned()
    }
}

/// What the last sweep found, for Settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageSummary {
    /// When it was made (Unix seconds).
    pub at: i64,
    /// The scratch pads with something that can go, and the disk it takes.
    pub pads: usize,
    pub bytes: u64,
    /// The pads it queued that aren't cleaned yet.
    #[serde(default)]
    pub cleaning: usize,
    /// The last clean-up that had something to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freed: Option<Freed>,
}

/// What a clean-up gave back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Freed {
    pub at: i64,
    pub bytes: u64,
}

impl StorageSummary {
    const ID: &'static str = "scratch_pads";
}

impl Entity for StorageSummary {
    const KIND: &'static str = "storage_summary";
    fn id(&self) -> String {
        Self::ID.to_owned()
    }
}

/// What the last sweep found, if there was one.
pub fn summary(read: &Reader<'_>) -> Result<Option<StorageSummary>, Error> {
    read.get(StorageSummary::ID)
}

/// The user's go-ahead, once they gave it.
pub fn asked(read: &Reader<'_>) -> Result<Option<CleanUp>, Error> {
    read.get(CleanUp::ID)
}

/// What decides whether a thread's scratch pad may be cleaned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Facts {
    /// When each ticket it worked on or planned was closed; none for an open one.
    pub tickets: Vec<Option<i64>>,
    /// It's a bot's chat.
    pub bot: bool,
    /// It works or waits: running, paused, with messages for its agent, or a process in the pad.
    pub busy: bool,
    /// Something names the pad.
    pub named: bool,
    /// When the thread last did anything (Unix seconds).
    pub active: i64,
}

/// What a sweep does with a scratch pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    /// Cleans it: all but its documents goes.
    Clean,
    /// Leaves it whole.
    Keep(Reason),
}

/// Why a sweep leaves a scratch pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
    /// It's a bot's.
    Bot,
    /// Its thread never worked on a ticket: the user's own chat.
    NoTicket,
    /// A ticket of its thread is open.
    Open,
    /// Its tickets were closed, or its thread used, less than [`WAIT`] ago.
    Recent,
    /// Its thread works or waits, or a process runs in it.
    Busy,
    /// Something names it.
    Named,
}

/// What a sweep at `now` (Unix seconds) does with the pad of a thread with these `facts`.
pub fn verdict(facts: &Facts, now: i64) -> Verdict {
    if facts.bot {
        return Verdict::Keep(Reason::Bot);
    }
    if facts.tickets.is_empty() {
        return Verdict::Keep(Reason::NoTicket);
    }
    let Some(closed) = facts.tickets.iter().copied().collect::<Option<Vec<i64>>>() else {
        return Verdict::Keep(Reason::Open);
    };
    let last = closed.into_iter().fold(facts.active, i64::max);
    if now - last < WAIT {
        Verdict::Keep(Reason::Recent)
    } else if facts.busy {
        Verdict::Keep(Reason::Busy)
    } else if facts.named {
        Verdict::Keep(Reason::Named)
    } else {
        Verdict::Clean
    }
}

/// The facts of `thread`, whose scratch pad is `pad`, given when its tickets were closed.
pub fn facts(
    read: &Reader<'_>,
    thread: &StoredThread,
    pad: &Path,
    tickets: Vec<Option<i64>>,
    bots: &BotChats,
    mentions: &Mentions,
) -> Result<Facts, Error> {
    let meta = &thread.meta;
    let queue = thread_data::queue(read, &meta.id)?;
    let working = matches!(meta.state, ThreadState::Running | ThreadState::Paused | ThreadState::Retrying)
        || meta.resume_on_start
        || meta.background
        || meta.paused.is_some()
        || meta.retry.is_some()
        || meta.open_questions.is_some();
    let busy = working
        || !queue.items.is_empty()
        || queue.notices.is_some()
        || processes::of_thread(read, &meta.id)?.iter().any(|process| process.status.is_live())
        || !processes::live_in(read, pad)?.is_empty();
    Ok(Facts {
        tickets,
        bot: bots.has(thread),
        busy,
        named: mentions.name(&meta.id),
        active: meta.updated.max(meta.finished_at.unwrap_or_default()),
    })
}

/// Which threads are bots' chats.
#[derive(Debug, Default)]
pub struct BotChats {
    threads: HashSet<String>,
    /// The keys of the bots' homes, where their chats are kept, those they had besides the main one too.
    homes: HashSet<String>,
}

impl BotChats {
    /// Those of every bot, deleted ones included, whose homes are in `bots_dir`.
    pub fn read(read: &Reader<'_>, bots_dir: &Path) -> Result<Self, Error> {
        let bots = read.all::<Bot>()?;
        Ok(Self {
            homes: bots.iter().map(|bot| repo_key(&bots_dir.join(&bot.id))).collect(),
            threads: bots.into_iter().map(|bot| bot.thread).collect(),
        })
    }

    fn has(&self, thread: &StoredThread) -> bool {
        self.threads.contains(&thread.meta.id) || self.homes.contains(&thread.repo_key)
    }
}

/// The kinds that name a scratch pad whenever an agent works in it, which
/// says nothing of whether someone needs it: what an agent's session is given
/// to go on, and git's readings of folders. Any other kind counts, a new one too.
const INTERNAL: &[&str] = &[
    <thread_data::StoredEntry as ar_data::SeqItem>::KIND,
    crate::git_data::GitState::KIND,
    crate::git_data::GitRequest::KIND,
    crate::git_data::WorktreeRemoval::KIND,
    crate::worktree_sweep::WorktreeSummary::KIND,
    crate::worktree_sweep::SweepRequest::KIND,
    crate::git_history::GitHistory::KIND,
    crate::git_refs::GitRefs::KIND,
    "review_git",
    "review_git_request",
];

/// The scratch pads something names: by the folder's name (`<thread>.scratch`),
/// so however its path is written.
#[derive(Debug, Default)]
pub struct Mentions {
    /// What comes right before each `.scratch`; it ends with the thread's id.
    before: HashSet<String>,
    /// The commit the data was read up to, and when it was last read whole.
    read: Option<(i64, Instant)>,
    /// What the bots' files name, as each was when it was read.
    files: HashMap<PathBuf, (u64, Option<SystemTime>, Vec<String>)>,
}

impl Mentions {
    /// Whether something names the scratch pad of `thread`.
    pub fn name(&self, thread: &str) -> bool {
        let named = |before: &String| before.ends_with(thread);
        self.before.iter().any(named) || self.files.values().any(|(_, _, before)| before.iter().any(named))
    }

    /// Reads what names a pad now: in the data, and in the files under
    /// `folders` (the bots' homes). Only what changed since the last time, when
    /// that isn't long ago; what a pad was named in then still counts.
    pub fn update(&mut self, read: &Reader<'_>, folders: &[PathBuf]) -> Result<(), Error> {
        let since = self.read.filter(|(_, at)| at.elapsed() < MENTIONS_FOR);
        if since.is_none() {
            self.before.clear();
        }
        let except = Except { kinds: INTERNAL, items: Some((TRANSCRIPT, "tool")) };
        let before = &mut self.before;
        let seq = read.bodies_with(SUFFIX, except, since.map(|(seq, _)| seq), |body| {
            before.extend(names(body));
        })?;
        self.read = Some((seq, since.map_or_else(Instant::now, |(_, at)| at)));
        let mut files = HashMap::new();
        for folder in folders {
            self.read_files(folder, &mut files)
                .map_err(|err| Error::Corrupt(format!("{} couldn't be read: {err}", folder.display())))?;
        }
        self.files = files;
        Ok(())
    }

    /// What the files under `folder` name. One that can't be read fails it: it might name any pad.
    fn read_files(
        &mut self,
        folder: &Path,
        files: &mut HashMap<PathBuf, (u64, Option<SystemTime>, Vec<String>)>,
    ) -> io::Result<()> {
        let mut stack = vec![folder.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Some(entries) = present(std::fs::read_dir(&dir))? else { continue };
            for entry in entries {
                let path = entry?.path();
                let Some(meta) = present(std::fs::symlink_metadata(&path))? else { continue };
                if meta.is_dir() {
                    stack.push(path);
                    continue;
                }
                let (size, modified) = (meta.len(), meta.modified().ok());
                let known =
                    self.files.remove(&path).filter(|(len, at, _)| *len == size && at.is_some() && *at == modified);
                let before = if let Some((_, _, before)) = known {
                    before
                } else if meta.is_symlink() {
                    present(std::fs::read_link(&path))?.map_or_else(Vec::new, |to| names(&to.to_string_lossy()))
                } else if meta.is_file() {
                    present(std::fs::read(&path))?.map_or_else(Vec::new, |text| names(&String::from_utf8_lossy(&text)))
                } else {
                    Vec::new()
                };
                files.insert(path, (size, modified, before));
            }
        }
        Ok(())
    }
}

/// What `result` gave, or none when the file is gone.
fn present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// What comes right before each `.scratch` in `text`, as far back as an id goes, but where a
/// ticket's first message only tells its thread of its own pad ([`SCRATCH_PAD`]).
fn names(text: &str) -> Vec<String> {
    let id = |c: char| c.is_ascii_alphanumeric() || c == '-';
    let told = |at: usize| {
        let from = text[..at].rfind(SCRATCH_PAD).map(|from| from + SCRATCH_PAD.len());
        from.is_some_and(|from| !text[from..at].contains(SUFFIX))
    };
    text.match_indices(SUFFIX)
        .filter(|(at, _)| !told(*at))
        .map(|(at, _)| text[..at].rsplit(|c| !id(c)).next().unwrap_or_default().to_owned())
        .filter(|before| !before.is_empty())
        .collect()
}

/// The endings of files made to be read or looked at: they stay, wherever they
/// are in a pad but inside what's [`remade`].
const DOCUMENTS: &[&str] = &[
    // Text
    "pdf",
    "doc",
    "docx",
    "dotx",
    "odt",
    "rtf",
    "pages",
    "epub",
    "tex",
    "md",
    "markdown",
    "mdx",
    "txt",
    "rst",
    "adoc",
    "html",
    "htm",
    "mht",
    "mhtml",
    "eml",
    "ipynb",
    // Tables and slides
    "csv",
    "tsv",
    "xls",
    "xlsx",
    "xlsm",
    "xltx",
    "ods",
    "numbers",
    "ppt",
    "pptx",
    "potx",
    "odp",
    "key",
    // Pictures
    "png",
    "jpg",
    "jpeg",
    "gif",
    "webp",
    "bmp",
    "svg",
    "tif",
    "tiff",
    "ico",
    "heic",
    "avif",
    "psd",
    "ai",
    "xcf",
    "sketch",
    "fig",
    // Sound and video
    "mp3",
    "wav",
    "ogg",
    "oga",
    "opus",
    "flac",
    "m4a",
    "aac",
    "mp4",
    "webm",
    "mov",
    "mkv",
    "avi",
    "m4v",
    "ogv",
    // Diagrams
    "drawio",
    "excalidraw",
    "mmd",
    "mermaid",
    "d2",
    "dot",
    "gv",
    "puml",
    "plantuml",
    "vsdx",
    "bpmn",
    // Changes to apply
    "patch",
    "diff",
];

fn is_document(path: &Path) -> bool {
    let ending = path.extension().and_then(|ending| ending.to_str()).unwrap_or_default();
    DOCUMENTS.iter().any(|document| ending.eq_ignore_ascii_case(document))
}

/// Whether the folder at `path` is made again by a command, documents and all:
/// build output, installed packages, a copy of a repository.
fn remade(path: &Path) -> bool {
    let named = path.file_name().is_some_and(|name| name == "target" || name == "node_modules" || name == ".git");
    named
        || ["CACHEDIR.TAG", "pyvenv.cfg", ".git"].iter().any(|mark| std::fs::symlink_metadata(path.join(mark)).is_ok())
}

/// What goes from a scratch pad: whole folders where nothing in them stays.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Doomed {
    pub paths: Vec<PathBuf>,
    /// The disk they take.
    pub bytes: u64,
}

/// What cleaning the scratch pad at `pad` removes: all but documents and what
/// was pasted into the chat. Links are never followed. Nothing when it isn't a folder.
pub fn doomed(pad: &Path) -> Doomed {
    let mut paths = Vec::new();
    if std::fs::symlink_metadata(pad).is_ok_and(|meta| meta.is_dir()) {
        find_doomed(pad, true, &mut paths);
    }
    paths.sort();
    let bytes = worktree::disk_use_of(&paths);
    Doomed { paths, bytes }
}

/// Adds what goes from `folder` to `paths`; whether anything in it stays. A
/// folder that can't be read stays.
fn find_doomed(folder: &Path, top: bool, paths: &mut Vec<PathBuf>) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else { return true };
    let mut stays = false;
    for entry in entries {
        let Ok(entry) = entry else {
            stays = true;
            continue;
        };
        let path = entry.path();
        // Of the entry itself: a link is a file here.
        let kept = match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                if top && entry.file_name() == "attachments" {
                    true
                } else if remade(&path) {
                    false
                } else {
                    let mut within = Vec::new();
                    let kept = find_doomed(&path, false, &mut within);
                    if kept {
                        paths.append(&mut within);
                    }
                    kept
                }
            }
            Ok(_) => is_document(&path),
            Err(_) => true,
        };
        if kept {
            stays = true;
        } else {
            paths.push(path);
        }
    }
    stays
}

/// Removes what's [`doomed`] in `pad`, while `go_on` says so (asked as it
/// goes): the disk given back. What can't be removed is left, and logged.
pub fn clean(pad: &Path, go_on: &dyn Fn() -> bool) -> u64 {
    let Doomed { paths, bytes } = doomed(pad);
    for path in &paths {
        let Some(folder) = path.parent() else { continue };
        let removed = with_write(folder, || remove(path, device(pad), go_on));
        match removed {
            Ok(true) => {}
            Ok(false) => break,
            Err(err) => tracing::warn!("Could not remove {}: {err}", path.display()),
        }
    }
    bytes.saturating_sub(doomed(pad).bytes)
}

/// Removes `path`, following no links and never leaving the disk it's on;
/// whether it did, rather than being told to stop.
fn remove(path: &Path, on: Option<u64>, go_on: &dyn Fn() -> bool) -> io::Result<bool> {
    let Some(meta) = present(std::fs::symlink_metadata(path))? else { return Ok(true) };
    if !meta.is_dir() {
        make_writable(path, &meta);
        // A link to a folder is removed as one on Windows.
        let removed = std::fs::remove_file(path)
            .or_else(|err| if cfg!(windows) && meta.is_symlink() { std::fs::remove_dir(path) } else { Err(err) });
        return present(removed).map(|_| true);
    }
    if device(path) != on {
        return Err(io::Error::other(format!("{} is another disk", path.display())));
    }
    if !go_on() {
        return Ok(false);
    }
    make_writable(path, &meta);
    for entry in std::fs::read_dir(path)? {
        if !remove(&entry?.path(), on, go_on)? {
            return Ok(false);
        }
    }
    std::fs::remove_dir(path)?;
    Ok(true)
}

/// Runs `change` with `folder` writable (some tools make theirs read-only), then as it was again.
fn with_write<T>(folder: &Path, change: impl FnOnce() -> T) -> T {
    let before = std::fs::symlink_metadata(folder).ok();
    if let Some(before) = &before {
        make_writable(folder, before);
    }
    let result = change();
    if let Some(before) = before {
        let _ = std::fs::set_permissions(folder, before.permissions());
    }
    result
}

/// Lets the user remove what's in a folder they own.
#[cfg(unix)]
fn make_writable(path: &Path, meta: &std::fs::Metadata) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = meta.permissions().mode();
    if meta.is_dir() && mode & 0o700 != 0o700 {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | 0o700));
    }
}

/// Lets a read-only file be removed, which Windows otherwise refuses.
#[cfg(not(unix))]
#[allow(clippy::permissions_set_readonly_false)]
fn make_writable(path: &Path, meta: &std::fs::Metadata) {
    let mut permissions = meta.permissions();
    if permissions.readonly() && !meta.is_symlink() {
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

/// The disk `path` is on, where the system says.
#[cfg(unix)]
fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::symlink_metadata(path).ok().map(|meta| meta.dev())
}

#[cfg(not(unix))]
fn device(_: &Path) -> Option<u64> {
    None
}

/// The pad a [`CLEAN`] effect is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanPad {
    pub thread: String,
    /// What it was to give back, as the summary counts it.
    pub bytes: u64,
}

/// The changes to clean-ups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageAction {
    /// The user wants old scratch pads cleaned up: now, and by every sweep from now on.
    CleanUp,
    /// What a sweep found: the pads with something that can go. They're queued
    /// to be cleaned if the user wants that.
    Swept { pads: Vec<CleanPad> },
    /// A queued pad was cleaned, giving back `freed`; none when it's kept after all.
    Cleaned { pad: CleanPad, freed: u64 },
}

impl Action for StorageAction {
    fn name(&self) -> &'static str {
        match self {
            Self::CleanUp => "storage.clean_up",
            Self::Swept { .. } => "storage.swept",
            Self::Cleaned { .. } => "storage.cleaned",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let invalid = |err: Error| Refused::Invalid(err.to_string());
        let allowed = match self {
            Self::CleanUp => matches!(tx.actor(), Actor::Operator),
            _ => matches!(tx.actor(), Actor::Connector { name } if name == CONNECTOR),
        };
        if !allowed {
            return Err(Refused::NotAllowed("Only the user has scratch pads cleaned up".into()));
        }
        let at = tx.now();
        let kept = summary(&tx.read()).map_err(invalid)?;
        match self {
            Self::CleanUp => tx.put(&CleanUp { at }),
            Self::Swept { pads } => {
                let clean = !pads.is_empty() && asked(&tx.read()).map_err(invalid)?.is_some();
                if clean {
                    for pad in pads {
                        let payload = serde_json::to_value(pad).map_err(|err| Refused::Invalid(err.to_string()))?;
                        tx.effect(CONNECTOR, CLEAN, payload);
                    }
                }
                tx.put(&StorageSummary {
                    at,
                    pads: pads.len(),
                    bytes: pads.iter().map(|pad| pad.bytes).sum(),
                    cleaning: if clean { pads.len() } else { 0 },
                    freed: if clean { Some(Freed { at, bytes: 0 }) } else { kept.and_then(|kept| kept.freed) },
                });
            }
            Self::Cleaned { pad, freed } => {
                let Some(mut summary) = kept else { return Ok(()) };
                summary.pads = summary.pads.saturating_sub(1);
                summary.cleaning = summary.cleaning.saturating_sub(1);
                summary.bytes = summary.bytes.saturating_sub(pad.bytes);
                let before = summary.freed.map_or(0, |freed| freed.bytes);
                summary.freed = Some(Freed { at, bytes: before + freed });
                tx.put(&summary);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
