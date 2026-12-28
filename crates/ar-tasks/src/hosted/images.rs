//! The images and videos other people put in texts on a host, fetched so they show here without
//! the UI ever going to the network. Storing what a host said marks the images of its open items as
//! wanted ([`want`]): a [`HostedFile`] with no copy yet. An [`ImageFetcher`] for each host
//! gets them in the background, a few at a time, into the cache, what's on screen first; one
//! that can't be had is tried again later, after longer each time.
//!
//! Only the hosts' own uploads are fetched ([`image_host`]); images elsewhere stay as written.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ar_data::sync::{Connector, ConnectorStatus, Context, Outcome, Schedule, SyncError};
use ar_data::{Action, Effect, Error, Reader, Refused, Tx};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::PullRequestHost;
use crate::connection::connection;
use crate::data::{HistoryEntry, invalid};
use crate::files;
use crate::history::Change;
use crate::hosted::files::{HostedFile, HostedFileAction};
use crate::model::{PullRequestChange, Task, TaskId};
use crate::project_updates::ProjectUpdate;
use crate::projects::Project;
use crate::pull_request::{PullRequest, PullRequestId};
use crate::remote::Host;

/// The largest image or video kept.
pub const MAX_BYTES: u64 = 25 * 1024 * 1024;
/// How many are fetched at a time, so a big workspace fills in gradually.
const PER_PULL: usize = 4;
/// The first wait after one couldn't be fetched, and the longest.
const BACK_OFF: (i64, i64) = (60, 24 * 60 * 60);
/// How long nothing is asked after the host couldn't be reached.
const OFFLINE: Duration = Duration::from_mins(1);

const LINEAR: &str = "https://uploads.linear.app/";
const GITHUB: &str = "https://github.com/user-attachments/assets/";

/// What of the texts stored is looked through when a fetcher first runs; raised when more of
/// it is found, so it's looked through again.
const SCAN: u32 = 1;

/// An image or video that isn't here yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fetch {
    /// How often it couldn't be had.
    pub tries: u32,
    /// Not asked for again before this, in Unix seconds.
    pub next: i64,
    /// Written as a video is, so it's fetched after the images waiting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub video: bool,
}

/// The host whose upload `url` is, if it's one of the addresses fetched.
pub fn image_host(url: &str) -> Option<Host> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '{' | '}' | '[' | ']')) {
        return None;
    }
    if url.strip_prefix(LINEAR).is_some_and(|rest| !rest.is_empty()) {
        return Some(Host::Linear);
    }
    let id = url.strip_prefix(GITHUB)?.split(['?', '#']).next().unwrap_or_default();
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then_some(Host::Github)
}

/// An image or video of a host's that a text shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// Where it is in the text.
    pub range: Range<usize>,
    pub url: String,
    pub name: String,
    /// The size its `<img>` tag gives, in pixels.
    pub size: (Option<u32>, Option<u32>),
    /// Written as a video is; what it is, only its copy says.
    pub video: bool,
}

/// The GitHub uploads whose bare address is all their line has, outside code: how GitHub
/// writes a video.
pub(crate) fn bare(text: &str) -> Vec<Range<usize>> {
    if !text.contains(GITHUB) {
        return Vec::new();
    }
    let code = files::code_ranges(text);
    let mut found = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let url = line.trim();
        let start = at + (line.len() - line.trim_start().len());
        if image_host(url) == Some(Host::Github) && !code.iter().any(|range| range.contains(&start)) {
            found.push(start..start + url.len());
        }
        at += line.len();
    }
    found
}

/// The hosts' images and videos `text` shows outside code, in order: Markdown's images, its
/// links alone on their line that are named as one, the `<img>` tags GitHub's editor writes and
/// the bare addresses it writes videos as.
pub fn shown(text: &str) -> Vec<Shown> {
    let lines = files::media_lines(text);
    let mut found: Vec<Shown> = files::shown_links(text)
        .into_iter()
        .filter(|link| image_host(&link.link).is_some() && (link.image || lines.contains(&link.range)))
        .map(|link| {
            let video = files::media(&link.name) == Some(files::Media::Video);
            Shown { range: link.range, url: link.link, name: link.name, size: (None, None), video }
        })
        .collect();
    found.extend(bare(text).into_iter().map(|range| Shown {
        url: text[range.clone()].to_owned(),
        range,
        name: "video".to_owned(),
        size: (None, None),
        video: true,
    }));
    let code = files::code_ranges(text);
    let mut at = 0;
    while let Some(offset) = text[at..].find("<img") {
        let start = at + offset;
        at = start + 4;
        if code.iter().any(|range| range.contains(&start)) {
            continue;
        }
        let Some((attributes, end)) = tag(&text[at..]) else { continue };
        let range = start..at + end;
        at = range.end;
        let of =
            |name: &str| attributes.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| *value);
        let Some(url) = of("src").filter(|url| image_host(url).is_some()) else { continue };
        let pixels = |value: &str| value.trim_end_matches("px").parse::<u32>().ok().filter(|pixels| *pixels > 0);
        found.push(Shown {
            range,
            url: url.to_owned(),
            name: of("alt").unwrap_or("image").to_owned(),
            size: (of("width").and_then(pixels), of("height").and_then(pixels)),
            video: false,
        });
    }
    found.sort_by_key(|image| image.range.start);
    found
}

/// The attributes of a tag from just after its name, and where it ends.
fn tag(text: &str) -> Option<(Vec<(&str, &str)>, usize)> {
    if !text.starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>') {
        return None;
    }
    let mut attributes = Vec::new();
    let mut at = 0;
    loop {
        at += text[at..].len() - text[at..].trim_start_matches(|c: char| c.is_whitespace() || c == '/').len();
        if text[at..].starts_with('>') {
            return Some((attributes, at + 1));
        }
        let length = text[at..].find(|c: char| c.is_whitespace() || matches!(c, '=' | '>' | '/'))?;
        let name = &text[at..at + length];
        at += length.max(1);
        let rest = text[at..].trim_start();
        let Some(value) = rest.strip_prefix('=') else { continue };
        let value = value.trim_start();
        at = text.len() - value.len();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
        let (value, length) = if let Some(quote) = quote {
            let end = value[1..].find(quote)?;
            (&value[1..=end], end + 2)
        } else {
            let end = value.find(|c: char| c.is_whitespace() || c == '>')?;
            (&value[..end], end)
        };
        attributes.push((name, value));
        at += length;
    }
}

/// Marks the images `texts` show as wanted, those not known yet.
pub(crate) fn want<'a>(tx: &mut Tx<'_>, texts: impl IntoIterator<Item = &'a str>) -> Result<(), Refused> {
    let now = tx.now();
    let urls: BTreeMap<String, bool> =
        texts.into_iter().flat_map(shown).map(|image| (image.url, image.video)).collect();
    for (url, video) in urls {
        let Some(host) = image_host(&url) else { continue };
        let wanted = HostedFile {
            url,
            host,
            scope: String::new(),
            local: String::new(),
            at: now,
            fetch: Some(Fetch { video, ..Fetch::default() }),
        };
        if tx.read().get::<HostedFile>(&ar_data::Entity::id(&wanted)).map_err(invalid)?.is_none() {
            tx.put(&wanted);
        }
    }
    Ok(())
}

/// What's said on `review`: its summary, conversation and threads.
pub(crate) fn review_texts(review: &PullRequest) -> Vec<&str> {
    let request = &review.request;
    let mut texts = vec![request.summary.as_str()];
    for event in &request.timeline {
        match &event.what {
            PullRequestChange::Comment { text, .. }
            | PullRequestChange::Submitted { comment: Some(text), .. }
            | PullRequestChange::ReviewerAdded { note: Some(text), .. } => texts.push(text),
            _ => {}
        }
    }
    texts.extend(request.threads.iter().flat_map(|thread| thread.comments.iter().map(|comment| comment.text.as_str())));
    texts
}

fn task_texts(read: &Reader<'_>, task: &Task) -> Result<Vec<String>, Error> {
    let key = task.id.key();
    let history: Vec<HistoryEntry> = read.filter("json_extract(body, '$.task') = ?2", &[&key])?;
    let comments = history.into_iter().filter_map(|entry| match entry.entry.change {
        Change::Comment { text, .. } => Some(text),
        _ => None,
    });
    Ok(std::iter::once(task.purpose.clone()).chain(comments).collect())
}

/// Every text already stored of what's open on a host.
pub(crate) fn open_texts(read: &Reader<'_>) -> Result<Vec<String>, Error> {
    let mut texts = Vec::new();
    for task in read.all::<Task>()? {
        if task.remote.is_some() && task.is_open() {
            texts.extend(task_texts(read, &task)?);
        }
    }
    for review in read.all::<PullRequest>()? {
        if review.host() == PullRequestHost::Github && review.is_open() {
            texts.extend(review_texts(&review).into_iter().map(str::to_owned));
        }
    }
    let open: BTreeSet<_> = read
        .all::<Project>()?
        .into_iter()
        .filter(|project| project.remote.is_some() && !project.archived && !project.status.is_closed())
        .map(|project| {
            texts.push(project.description.clone());
            project.id
        })
        .collect();
    let updates = read.all::<ProjectUpdate>()?;
    texts.extend(
        updates.into_iter().filter(|u| u.deleted.is_none() && open.contains(&u.project)).map(|update| update.body),
    );
    Ok(texts)
}

/// Applies what a fetcher found (see [`HostedFileAction`]).
pub(crate) fn fetched(tx: &mut Tx<'_>, url: &str, path: &str) -> Result<(), Refused> {
    let Some(mut file) = tx.read().get::<HostedFile>(crate::hosted::files::key(url)).map_err(invalid)? else {
        return Ok(());
    };
    path.clone_into(&mut file.local);
    file.fetch = None;
    file.at = tx.now();
    tx.put(&file);
    Ok(())
}

/// The copy of what's at `url` isn't here: it's wanted again.
pub(crate) fn wanted_again(tx: &mut Tx<'_>, url: &str, failed: bool) -> Result<(), Refused> {
    let Some(mut file) = tx.read().get::<HostedFile>(crate::hosted::files::key(url)).map_err(invalid)? else {
        return Ok(());
    };
    let mut fetch = file.fetch.unwrap_or_default();
    if failed {
        let wait = BACK_OFF.0.saturating_mul(1 << fetch.tries.min(20)).min(BACK_OFF.1);
        fetch = Fetch { tries: fetch.tries.saturating_add(1), next: tx.now() + wait, ..fetch };
    }
    file.local.clear();
    file.fetch = Some(fetch);
    tx.put(&file);
    Ok(())
}

/// Why a file didn't come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missed {
    /// The host wasn't reached: nothing is wrong with the image.
    Offline,
    /// The host asks to wait.
    Later(Duration),
    /// This one can't be had (now), and why.
    Failed(String),
}

type Download = Box<dyn Fn(&str, &dyn Fn() -> bool) -> Result<Vec<u8>, Missed> + Send>;
type Status = Box<dyn Fn() -> ConnectorStatus + Send>;
/// The tickets and reviews on screen.
pub type OnScreen = Box<dyn Fn() -> (Vec<TaskId>, Vec<PullRequestId>) + Send>;

/// Fetches one host's wanted images, as a connector of its own, so a big file holds up no
/// sync.
pub struct ImageFetcher {
    host: Host,
    name: &'static str,
    dir: PathBuf,
    status: Status,
    download: Download,
    on_screen: OnScreen,
    /// Whether this run has looked for copies the cache lost.
    checked: Cell<bool>,
    /// Nothing is asked before this.
    hold: Cell<Option<Instant>>,
}

impl std::fmt::Debug for ImageFetcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageFetcher").field("name", &self.name).finish_non_exhaustive()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cursor {
    /// How far the texts already stored have been looked through ([`SCAN`]).
    #[serde(default)]
    seen: u32,
}

impl ImageFetcher {
    /// A connector `name` keeping `host`'s images in `dir`. `download` gets the bytes at one
    /// of its addresses, sending the credentials to that address only.
    pub fn new(
        host: Host,
        name: &'static str,
        dir: PathBuf,
        status: impl Fn() -> ConnectorStatus + Send + 'static,
        download: impl Fn(&str, &dyn Fn() -> bool) -> Result<Vec<u8>, Missed> + Send + 'static,
    ) -> Self {
        Self {
            host,
            name,
            dir,
            status: Box::new(status),
            download: Box::new(download),
            on_screen: Box::new(|| (Vec::new(), Vec::new())),
            checked: Cell::new(false),
            hold: Cell::new(None),
        }
    }

    #[must_use]
    pub fn with_on_screen(mut self, on_screen: OnScreen) -> Self {
        self.on_screen = on_screen;
        self
    }

    fn connected(&self, ctx: &Context<'_>) -> Result<bool, Error> {
        Ok(ctx.read(|read| connection(read, self.host))?.is_some_and(|connection| connection.on))
    }

    fn files(&self, ctx: &Context<'_>) -> Result<Vec<HostedFile>, Error> {
        fn every(read: &Reader<'_>) -> Result<Vec<HostedFile>, Error> {
            read.all()
        }
        let all = ctx.read(every)?;
        Ok(all.into_iter().filter(|file| file.host == self.host).collect())
    }

    /// The addresses of the images of what's on screen.
    fn showing(&self, ctx: &Context<'_>) -> Result<BTreeSet<String>, Error> {
        let (tasks, reviews) = (self.on_screen)();
        ctx.read(|read| {
            let mut texts = Vec::new();
            for id in tasks {
                if let Some(task) = read.get::<Task>(&id.key())? {
                    texts.extend(task_texts(read, &task)?);
                }
            }
            for id in reviews {
                if let Some(review) = crate::data::review(read, id)? {
                    texts.extend(review_texts(&review).into_iter().map(str::to_owned));
                }
            }
            Ok(texts.iter().flat_map(|text| shown(text)).map(|image| image.url).collect())
        })
    }

    /// Keeps `bytes`, if they're an image or a video, as what's at `url`.
    fn keep(&self, url: &str, bytes: &[u8]) -> Result<String, Missed> {
        let (stem, extension) = kind(bytes).ok_or_else(|| Missed::Failed("Not an image or video".into()))?;
        let id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, crate::hosted::files::key(url).as_bytes());
        // A folder of its own, so the lightbox and agents see a short name.
        let dir = self.dir.join(id.simple().to_string());
        let file = dir.join(format!("{stem}.{extension}"));
        let part = dir.join("part");
        let done = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&part, bytes))
            .and_then(|()| std::fs::rename(&part, &file));
        match done {
            Ok(()) => Ok(file.to_string_lossy().into_owned()),
            Err(err) => {
                let _ = std::fs::remove_file(&part);
                tracing::warn!("Could not keep an image of {}: {err}", self.host);
                Err(Missed::Failed(err.to_string()))
            }
        }
    }

    fn fetch(&self, ctx: &mut Context<'_>) -> Result<(), Error> {
        let mut cursor: Cursor =
            ctx.cursor().cloned().and_then(|cursor| serde_json::from_value(cursor).ok()).unwrap_or_default();
        if cursor.seen < SCAN {
            let texts = ctx.read(open_texts)?;
            ctx.apply(&HostedFileAction::Want { host: self.host, texts })?;
            cursor.seen = SCAN;
            ctx.set_cursor(Some(json!(cursor)));
        }
        if !self.checked.replace(true) {
            for file in self.files(ctx)? {
                if file.fetch.is_none() && file.fetched() && !Path::new(&file.local).is_file() {
                    ctx.apply(&HostedFileAction::Lost(file.url))?;
                }
            }
        }
        let now = jiff::Timestamp::now().as_second();
        let mut wanted = self.files(ctx)?;
        wanted.retain(|file| file.fetch.is_some_and(|fetch| fetch.next <= now));
        if wanted.len() > PER_PULL {
            let showing = self.showing(ctx)?;
            // Images first; what's on screen, then what hasn't failed, then the newest.
            wanted.sort_by_key(|file| {
                let fetch = file.fetch.unwrap_or_default();
                (fetch.video, !showing.contains(&file.url), fetch.tries, -file.at)
            });
        }
        for file in wanted.into_iter().take(PER_PULL) {
            if ctx.is_stopping() {
                break;
            }
            let got = (self.download)(&file.url, &|| ctx.is_stopping());
            match got.and_then(|bytes| self.keep(&file.url, &bytes)) {
                Ok(path) => {
                    ctx.apply(&HostedFileAction::Fetched { url: file.url, path })?;
                }
                Err(_) if ctx.is_stopping() => break,
                Err(Missed::Offline) => {
                    self.hold.set(Some(Instant::now() + OFFLINE));
                    break;
                }
                Err(Missed::Later(delay)) => {
                    self.hold.set(Some(Instant::now() + delay));
                    break;
                }
                Err(Missed::Failed(why)) => {
                    tracing::debug!("An image of {} didn't come: {why}", self.host);
                    ctx.apply(&HostedFileAction::Unavailable(file.url))?;
                }
            }
        }
        Ok(())
    }
}

/// What `bytes` are named, if they're an image or a video the app shows.
fn kind(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    let image = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "jpg"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        return ar_video::container(bytes).map(|container| ("video", container.extension()));
    };
    Some(("image", image))
}

impl Connector for ImageFetcher {
    fn name(&self) -> &str {
        self.name
    }

    fn schedule(&self) -> Schedule {
        // It follows the data: see `next_pull`.
        Schedule::default()
    }

    fn status(&self) -> ConnectorStatus {
        (self.status)()
    }

    fn next_pull(&self, ctx: &Context<'_>) -> Option<Instant> {
        if !self.connected(ctx).unwrap_or(false) {
            return None;
        }
        let now = Instant::now();
        let due = if self.checked.get() {
            let next = self.files(ctx).ok()?.into_iter().filter_map(|file| file.fetch.map(|fetch| fetch.next)).min()?;
            let wait = next.saturating_sub(jiff::Timestamp::now().as_second());
            now + Duration::from_secs(u64::try_from(wait).unwrap_or(0))
        } else {
            now
        };
        Some(self.hold.get().map_or(due, |hold| due.max(hold)))
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        if self.connected(ctx)? && self.hold.get().is_none_or(|hold| hold <= Instant::now()) {
            self.fetch(ctx)?;
        }
        Ok(Vec::new())
    }

    fn push(&self, _: &Effect, _: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Rejected { message: "Nothing is sent here".into() })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use ar_data::sync::Engine;
    use ar_data::{Actor, Hub};

    use super::*;
    use crate::connection::ConnectionAction;
    use crate::hosted::files::HostedFiles;

    const ONE: &str = "https://github.com/user-attachments/assets/11111111-aaaa";
    const TWO: &str = "https://uploads.linear.app/w/a/b";

    #[test]
    fn only_the_hosts_own_uploads_are_theirs() {
        assert_eq!(image_host(ONE), Some(Host::Github));
        assert_eq!(image_host(TWO), Some(Host::Linear));
        for url in [
            "http://github.com/user-attachments/assets/1",
            "https://github.com.evil.test/user-attachments/assets/1",
            "https://user@github.com/user-attachments/assets/1",
            "https://github.com:443/user-attachments/assets/1",
            "https://github.com/user-attachments/assets/../../o/r",
            "https://github.com/user-attachments/assets/{1,2}",
            "https://github.com/o/r/raw/main/a.png",
            "https://uploads.linear.app.evil.test/a",
            "https://uploads.linear.app@evil.test/a",
            "https://uploads.linear.app/a[1-9]",
            "https://example.test/a.png",
        ] {
            assert_eq!(image_host(url), None, "{url}");
        }
    }

    #[test]
    fn a_texts_images_are_found_outside_code() {
        let text = format!(
            "![a]({ONE}) and <img width=\"300\" alt=\"Two\" height='80px' src=\"{TWO}\" />\n\
             `![code]({ONE})`\n```\n<img src=\"{ONE}\">\n```\n<imgx src=\"{ONE}\"> ![web](https://example.test/a.png) [link]({ONE})"
        );
        let found = shown(&text);
        assert_eq!(found.iter().map(|image| image.url.as_str()).collect::<Vec<_>>(), [ONE, TWO]);
        assert_eq!((found[1].name.as_str(), found[1].size), ("Two", (Some(300), Some(80))));
        assert!(text[found[1].range.clone()].starts_with("<img ") && text[found[1].range.clone()].ends_with("/>"));
        assert_eq!(shown("<img src="), []);
    }

    fn hub(texts: &[String]) -> Arc<Hub> {
        let hub = Arc::new(Hub::in_memory().unwrap());
        for host in [Host::Github, Host::Linear] {
            hub.apply(&Actor::App, &ConnectionAction::TokenSaved { host }).unwrap();
        }
        let actor = Actor::Connector { name: "github".into() };
        hub.apply(&actor, &HostedFileAction::Want { host: Host::Github, texts: texts.to_vec() }).unwrap();
        hub
    }

    /// Runs a fetcher answering with `answer` until `done`; the addresses it asked for.
    fn run(
        hub: &Arc<Hub>,
        dir: &Path,
        answer: impl Fn(&str) -> Result<Vec<u8>, Missed> + Send + 'static,
        done: impl Fn(&HostedFiles, &[String]) -> bool,
    ) -> Vec<String> {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        let fetcher = ImageFetcher::new(
            Host::Github,
            "github-images",
            dir.to_path_buf(),
            || ConnectorStatus::Synced { at: 0 },
            move |url, _| {
                log.lock().unwrap().push(url.to_owned());
                answer(url)
            },
        );
        let engine = Engine::start(hub, vec![Box::new(fetcher)]).unwrap();
        let started = Instant::now();
        loop {
            let files = hub.read(HostedFiles::read).unwrap();
            if done(&files, &asked.lock().unwrap()) {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "{files:?} {:?}", asked.lock().unwrap());
            std::thread::sleep(Duration::from_millis(10));
        }
        engine.shutdown();
        let asked = asked.lock().unwrap();
        asked.clone()
    }

    fn file(hub: &Hub, url: &str) -> HostedFile {
        hub.read(|read| read.get::<HostedFile>(url)).unwrap().unwrap()
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    #[test]
    fn a_wanted_image_is_kept_and_another_hosts_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(&[format!("![a]({ONE}) ![b]({TWO})")]);
        let asked = run(&hub, dir.path(), |_| Ok(PNG.to_vec()), |files, _| files.get(ONE).unwrap().fetch.is_none());
        assert_eq!(asked, [ONE]);
        let kept = file(&hub, ONE);
        assert!(kept.fetched() && kept.local.ends_with("image.png"), "{kept:?}");
        assert_eq!(std::fs::read(&kept.local).unwrap(), PNG);
        assert!(file(&hub, TWO).fetch.is_some());

        // A copy the cache lost is fetched again.
        std::fs::remove_file(&kept.local).unwrap();
        let again = run(&hub, dir.path(), |_| Ok(PNG.to_vec()), |_, asked| !asked.is_empty());
        assert_eq!(again, [ONE]);
    }

    #[test]
    fn a_video_is_found_where_github_writes_one_and_kept_as_one() {
        let other = "https://github.com/user-attachments/assets/33333333-cccc";
        let text = format!(
            "Look:\n\n{ONE}\n\n[demo.mp4]({TWO})\nSee [clip.mov]({other}) and {other} here.\n\
             [notes]({other})\n```\n{other}\n```"
        );
        let found = shown(&text);
        let found: Vec<_> = found.iter().map(|image| (image.url.as_str(), image.video)).collect();
        assert_eq!(found, [(ONE, true), (TWO, true)]);

        let dir = tempfile::tempdir().unwrap();
        let hub = hub(&[ONE.to_owned()]);
        assert!(file(&hub, ONE).fetch.unwrap().video);
        let mp4 = b"\0\0\0\x20ftypisomrest";
        run(&hub, dir.path(), |_| Ok(mp4.to_vec()), |files, _| files.get(ONE).unwrap().fetch.is_none());
        assert!(file(&hub, ONE).local.ends_with("video.mp4"));
    }

    #[test]
    fn what_cant_be_had_waits_longer_each_time_and_offline_is_no_fault() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(&[format!("![a]({ONE})")]);
        run(&hub, dir.path(), |_| Err(Missed::Offline), |_, asked| !asked.is_empty());
        assert_eq!(file(&hub, ONE).fetch, Some(Fetch::default()));
        let before = jiff::Timestamp::now().as_second();
        run(&hub, dir.path(), |_| Ok(b"<html>".to_vec()), |files, _| files.get(ONE).unwrap().fetch.unwrap().tries == 1);
        let fetch = file(&hub, ONE).fetch.unwrap();
        assert!(fetch.next >= before + BACK_OFF.0, "{fetch:?}");
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none(), "only images and videos are kept");
        let actor = Actor::Connector { name: "github-images".into() };
        for _ in 0..20 {
            hub.apply(&actor, &HostedFileAction::Unavailable(ONE.into())).unwrap();
        }
        let fetch = file(&hub, ONE).fetch.unwrap();
        assert!(fetch.next <= jiff::Timestamp::now().as_second() + BACK_OFF.1, "{fetch:?}");
    }
}
