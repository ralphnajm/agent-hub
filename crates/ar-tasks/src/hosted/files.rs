//! Files in the texts sent to a host. A text on GitHub or Linear can't link a file on this
//! machine, so before a connector sends one, every kept file it embeds (`files/<id>/…`) is
//! uploaded there and its link replaced by the address the host gave, in the place it had
//! ([`upload`]). The text kept here is rewritten the same way, in the same transaction as the
//! queued send, so what comes back from the host is what's here; a [`HostedFile`] says which
//! copy on this machine each address is, and it is drawn from that.
//!
//! Only files Agent Hub keeps are uploaded, which someone deliberately attached: an upload
//! can't be undone. A path merely written in a text is refused rather than sent.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use ar_data::sync::Context;
use ar_data::{Action, Actor, Effect, Entity, Error, Reader, Refused, Tx};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::PullRequestHost;
use crate::connection::connection;
use crate::data::{HistoryEntry, invalid};
use crate::files::{self, Embed, FileStore, Media};
use crate::hosted::images::{self, Fetch};
use crate::model::{Task, TaskId};
use crate::project_updates::ProjectUpdate;
use crate::projects::{Project, ProjectId};
use crate::pull_request::{PullRequest, PullRequestId};
use crate::remote::Host;

const MB: u64 = 1024 * 1024;
/// The most GitHub takes of an image, and of a video.
const GITHUB_IMAGE: u64 = 10 * MB;
const GITHUB_VIDEO: u64 = 100 * MB;

/// A file a host has at an address, and the copy of it on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedFile {
    /// As texts link it.
    pub url: String,
    pub host: Host,
    /// Where it was uploaded: GitHub's `owner/name`, or the Linear connection.
    pub scope: String,
    /// The local copy, from the folder files are kept in, `/` separated.
    pub local: String,
    /// Unix seconds.
    pub at: i64,
    /// Set for someone else's image while there's no copy of it yet
    /// ([`crate::hosted::images`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch: Option<Fetch>,
}

impl HostedFile {
    /// Whether its copy is one fetched into the cache, by its whole path, rather than one of
    /// the kept files.
    pub fn fetched(&self) -> bool {
        Path::new(&self.local).is_absolute()
    }
}

/// `url` without its query or fragment, which a host may change from one read to the next.
pub(crate) fn key(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

impl Entity for HostedFile {
    const KIND: &'static str = "hosted_file";
    fn id(&self) -> String {
        key(&self.url).to_owned()
    }
}

/// Every [`HostedFile`], by its address.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedFiles(BTreeMap<String, HostedFile>);

impl HostedFiles {
    pub fn new(files: impl IntoIterator<Item = HostedFile>) -> Self {
        Self(files.into_iter().map(|file| (file.id(), file)).collect())
    }

    pub fn read(read: &Reader<'_>) -> Result<Self, Error> {
        Ok(Self::new(read.all::<HostedFile>()?))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, url: &str) -> Option<&HostedFile> {
        self.0.get(key(url))
    }

    /// The one at `url`, if there's a copy of it here.
    fn copy(&self, url: &str) -> Option<&HostedFile> {
        self.get(url).filter(|file| file.fetch.is_none())
    }

    /// Where the local copy of what's at `url` is, if there's one.
    pub fn path(&self, url: &str, store: &FileStore) -> Option<PathBuf> {
        self.copy(url).map(|file| files::resolve(store.root(), &file.local))
    }

    /// The embeds of `text`, outside code, of addresses these have a copy of: Markdown's, and a
    /// GitHub upload's bare address on a line of its own, named as its copy is.
    pub fn embeds(&self, text: &str) -> Vec<Embed> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<Embed> =
            files::shown_links(text).into_iter().filter(|embed| self.copy(&embed.link).is_some()).collect();
        found.extend(images::bare(text).into_iter().filter_map(|range| {
            let url = &text[range.clone()];
            let name = Path::new(&self.copy(url)?.local).file_name()?.to_string_lossy().into_owned();
            Some(Embed { name, link: url.to_owned(), image: true, range })
        }));
        found.sort_by_key(|embed| embed.range.start);
        found
    }

    /// `text` as what shows it reads it: each of the uploaded files' addresses it embeds linked
    /// as the file it is (`files/<id>/<name>` where one of `dirs` has it, else its path), so it's
    /// drawn from here. Fetched images keep their address, which the views look up
    /// ([`Self::path`]).
    pub fn localize(&self, text: &str, store: &FileStore, dirs: &[PathBuf]) -> String {
        self.replace(text, |file| {
            if file.fetched() {
                return None;
            }
            let path = files::resolve(store.root(), &file.local);
            let own = dirs.iter().find_map(|dir| files::own_link(dir, &path));
            Some(own.unwrap_or_else(|| files::linked(&path)))
        })
    }

    /// `text` with each of these addresses it embeds linked by its local path, as agents read
    /// files.
    pub fn paths(&self, text: &str, store: &FileStore) -> String {
        let mut text = self.replace(text, |file| Some(files::linked(&files::resolve(store.root(), &file.local))));
        // The `<img>` tags GitHub writes.
        for image in images::shown(&text).into_iter().rev() {
            let Some(path) = self.path(&image.url, store) else { continue };
            if let Some(at) = text[image.range.clone()].find(&image.url) {
                let start = image.range.start + at;
                text.replace_range(start..start + image.url.len(), &files::linked(&path));
            }
        }
        text
    }

    /// `text` with the path of a fetched image or video, as agents were given it, put back as
    /// its address, in the form its host shows: a text they write goes to the host, and isn't a
    /// new file.
    pub fn addresses(&self, text: &str) -> String {
        let mut out = text.to_owned();
        let on_media = files::media_lines(text);
        for link in files::shown_links(text).into_iter().rev() {
            let Some(file) = self.0.values().find(|file| file.fetched() && file.local == link.link) else { continue };
            let place = Place::of(text, &link, &on_media, false);
            point(&mut out, &link, &file.url, files::media(&file.local), place, file.host);
        }
        for file in self.0.values().filter(|file| file.fetched()) {
            if out.contains(&file.local) {
                out = out.replace(&format!("<{}>", file.local), &file.url).replace(&file.local, &file.url);
            }
        }
        out
    }

    /// `text` without what it embeds of the file `file`, by its link or by an address of it.
    pub fn without(&self, text: &str, file: &str) -> String {
        let part = format!("/files/{file}/");
        let hosted = |url: &str| self.get(url).is_some_and(|hosted| hosted.local.contains(&part));
        let mut ranges: Vec<_> = files::shown_links(text)
            .into_iter()
            .filter(|embed| embed.file() == file || hosted(&embed.link))
            .map(|embed| embed.range)
            .collect();
        ranges.extend(images::bare(text).into_iter().filter(|range| hosted(&text[range.clone()])));
        ranges.sort_by_key(|range| range.start);
        files::without_ranges(text, ranges)
    }

    fn replace(&self, text: &str, to: impl Fn(&HostedFile) -> Option<String>) -> String {
        let mut text = text.to_owned();
        for embed in self.embeds(&text).into_iter().rev() {
            let Some(target) = self.copy(&embed.link).and_then(&to) else { continue };
            text.replace_range(embed.range.clone(), &files::embed(&embed.name, &target, embed.image));
        }
        text
    }
}

/// What agents read of a text kept in `home`: the files it embeds, and those it has at a host,
/// linked by their paths.
pub fn readable(text: &str, home: &Path, store: &FileStore, hosted: &HostedFiles) -> String {
    files::absolute(&hosted.paths(text, store), home)
}

/// `text` as it's kept for an item of `host` and `scope`: what it links of the files already
/// uploaded there (by their link or path, as a draft or an agent's rewrite has them) linked by
/// their address again, so it isn't a change, or a second upload.
pub fn as_hosted(read: &Reader<'_>, host: Host, scope: &str, text: &str) -> Result<String, Error> {
    let text = &HostedFiles::read(read)?.addresses(text);
    let links = files::shown_links(text);
    if !links.iter().any(|link| files::kept_tail(&link.link).is_some()) {
        return Ok(text.to_owned());
    }
    let uploaded: Vec<HostedFile> =
        read.all::<HostedFile>()?.into_iter().filter(|file| file.host == host && file.scope == scope).collect();
    let on_media = files::media_lines(text);
    let written = text;
    let mut text = text.to_owned();
    for link in links.into_iter().rev() {
        let Some(tail) = files::kept_tail(&link.link) else { continue };
        let tail = format!("/{tail}");
        let found = uploaded.iter().find(|file| {
            file.local.ends_with(&tail)
                && (files::split_link(&link.link).is_some() || Path::new(&link.link).ends_with(&file.local))
        });
        if let Some(file) = found {
            let place = Place::of(written, &link, &on_media, true);
            point(&mut text, &link, &file.url, files::media(&file.local), place, host);
        }
    }
    Ok(text)
}

/// [`as_hosted`] for a pull request's text.
pub(crate) fn review_text(read: &Reader<'_>, review: &PullRequest, text: &str) -> Result<String, Error> {
    match review
        .remote
        .as_ref()
        .filter(|_| review.host() == PullRequestHost::Github)
        .and_then(|remote| remote.scope.as_deref())
    {
        Some(scope) => as_hosted(read, Host::Github, scope, text),
        None => Ok(text.to_owned()),
    }
}

/// [`as_hosted`] for a text of what `remote` is on Linear.
pub(crate) fn linear_text(read: &Reader<'_>, remote: Option<&crate::Remote>, text: &str) -> Result<String, Error> {
    match remote.filter(|remote| remote.host == Host::Linear) {
        Some(remote) => as_hosted(read, Host::Linear, &remote.connection, text),
        None => Ok(text.to_owned()),
    }
}

/// Points the link `embed` of `text` at `url`, keeping the rest of it as written.
fn retarget(text: &mut String, embed: &Embed, url: &str) {
    let written = &text[embed.range.clone()];
    let wrapped = format!("<{}>", embed.link);
    let (at, length) = match written.rfind(&wrapped) {
        Some(at) => (at, wrapped.len()),
        None => match written.rfind(&embed.link) {
            Some(at) => (at, embed.link.len()),
            None => return,
        },
    };
    let target = if url.contains([' ', '(', ')']) { format!("<{url}>") } else { url.to_owned() };
    let start = embed.range.start + at;
    text.replace_range(start..start + length, &target);
}

/// Where a link stands in its text, for [`point`].
#[derive(Debug, Clone, Copy)]
struct Place {
    /// What it leads to shows where it is.
    shows: bool,
    /// Nothing else is on its line, but perhaps other images and videos.
    alone: bool,
    /// An address left bare is given a paragraph of its own.
    paragraph: bool,
}

impl Place {
    /// That of `link` in `text`, whose [`files::media_lines`] are `lines`.
    fn of(text: &str, link: &Embed, lines: &[Range<usize>], paragraph: bool) -> Self {
        let on_media_line = lines.contains(&link.range);
        Self {
            shows: link.image || on_media_line,
            alone: on_media_line || files::alone_on_line(text, &link.range),
            paragraph,
        }
    }
}

/// Points the link `link` of `text` at `url`, written as `host` shows the `media` it is. Every
/// text that goes to a host is written here, so rewriting one doesn't change it. An image that
/// shows in place is `![name](url)`, and so is a video on Linear. GitHub has no Markdown for a
/// video player: one on a line of its own is its bare address, which GitHub plays, and one in a
/// sentence is a plain link, as `![…]` would be a broken image there.
fn point(text: &mut String, link: &Embed, url: &str, media: Option<Media>, place: Place, host: Host) {
    match media.filter(|_| place.shows) {
        Some(Media::Video) if host == Host::Github && place.alone => {
            bare_address(text, &link.range, url, place.paragraph);
        }
        Some(Media::Video) if host == Host::Github => {
            retarget(text, link, url);
            if link.image {
                text.remove(link.range.start);
            }
        }
        Some(_) => {
            retarget(text, link, url);
            if !link.image {
                text.insert(link.range.start, '!');
            }
        }
        None => retarget(text, link, url),
    }
}

/// Puts `url` on a line of its own where `range` of `text` is, with a blank line on each side
/// of it when it's to be a `paragraph`.
fn bare_address(text: &mut String, range: &Range<usize>, url: &str, paragraph: bool) {
    let from = text[..range.start].trim_end_matches([' ', '\t']).len();
    let to = text.len() - text[range.end..].trim_start_matches([' ', '\t']).len();
    let head = &text[..from];
    let before = match head.strip_suffix('\n') {
        _ if head.is_empty() => "",
        Some(above) if paragraph && !above.rsplit('\n').next().unwrap_or_default().trim().is_empty() => "\n",
        Some(_) => "",
        None if paragraph => "\n\n",
        None => "\n",
    };
    let tail = text[to..].trim_start_matches('\r');
    let after = match tail.strip_prefix('\n') {
        _ if tail.is_empty() => "",
        Some(below) if paragraph && !below.split('\n').next().unwrap_or_default().trim().is_empty() => "\n",
        Some(_) => "",
        None if paragraph => "\n\n",
        None => "\n",
    };
    let written = format!("{before}{url}{after}");
    text.replace_range(from..to, &written);
}

/// `text` with the kept files it embeds linked by the addresses in `links` (by their link), in
/// the form `host` shows each ([`point`]).
pub fn relink(text: &str, links: &BTreeMap<String, String>, host: Host) -> String {
    let on_media = files::media_lines(text);
    let mut out = text.to_owned();
    for embed in files::shown_embeds(text).into_iter().rev() {
        let Some(url) = links.get(&embed.link) else { continue };
        let place = Place::of(text, &embed, &on_media, true);
        point(&mut out, &embed, url, files::media(&embed.link), place, host);
    }
    out
}

/// Why `host` won't take the file `name` of `size` bytes, if it won't. `can_write` is whether
/// the connected account can write to the repository `scope` (GitHub only; unknown is let by).
pub fn refusal(host: Host, scope: &str, can_write: Option<bool>, name: &str, size: u64) -> Option<String> {
    if host == Host::Github && can_write == Some(false) {
        return Some(no_write(scope));
    }
    if size == 0 {
        return Some(format!("{name} is empty"));
    }
    if host != Host::Github {
        // Linear documents no limits: what it refuses, it says when the text is sent.
        return None;
    }
    let (limit, what) = match files::media_type(name) {
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/svg+xml" => (GITHUB_IMAGE, "images"),
        "video/mp4" | "video/quicktime" | "video/webm" => (GITHUB_VIDEO, "videos"),
        _ => return Some(format!("GitHub takes only images and videos, not {name}")),
    };
    (size > limit).then(|| format!("{name} is over GitHub's {} MB for {what}", limit / MB))
}

/// What a repository the account can't write to is refused with.
pub fn no_write(scope: &str) -> String {
    format!("Needs write access to {scope} to attach files")
}

/// Why the file `name` of `size` bytes can't go on `review`'s host, as far as is known before
/// it's sent; none for a review that isn't on GitHub.
pub fn review_refusal(read: &Reader<'_>, review: &PullRequest, name: &str, size: u64) -> Result<Option<String>, Error> {
    let remote = review.remote.as_ref().filter(|_| review.host() == PullRequestHost::Github);
    let Some(scope) = remote.and_then(|remote| remote.scope.as_deref()) else { return Ok(None) };
    let can_write = connection(read, Host::Github)?
        .and_then(|conn| conn.repos.into_iter().find(|repo| repo.name == scope))
        .and_then(|repo| repo.push);
    Ok(refusal(Host::Github, scope, can_write, name, size))
}

/// A file a text embeds, to be uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub path: PathBuf,
    pub name: String,
    pub media_type: &'static str,
    pub size: u64,
}

/// Why a text's files didn't all go up.
#[derive(Debug)]
pub enum Failed<E> {
    /// It can't be sent as it is, and why.
    Refused(String),
    /// A file it embeds isn't there (yet: a new ticket's files are moved to it just after its
    /// send is queued), so it's tried again.
    Missing(String),
    /// The host's upload failed.
    Upload(E),
    Data(Error),
}

impl<E> From<Error> for Failed<E> {
    fn from(error: Error) -> Self {
        Self::Data(error)
    }
}

/// The texts an effect sends.
fn texts<'a>(kind: &str, payload: &'a Value) -> Vec<&'a str> {
    let text = |value: &'a Value| value.as_str();
    let each = |list: &'a Value| list.as_array().into_iter().flatten().filter_map(|item| item["body"].as_str());
    match kind {
        "pr.comment" | "pr.thread.reply" | "pr.comment.edit" | "project_update.post" | "comment.create" => {
            text(&payload["body"]).into_iter().collect()
        }
        "pr.create" => text(&payload["body"]).into_iter().collect(),
        "pr.review" => text(&payload["body"])
            .into_iter()
            .chain(each(&payload["threads"]))
            .chain(each(&payload["replies"]))
            .collect(),
        "pr.edit" if payload["field"] == "summary" => text(&payload["text"]).into_iter().collect(),
        "comment.update" => text(&payload["value"]).into_iter().collect(),
        "document.create" => text(&payload["content"]).into_iter().collect(),
        "document.update" if payload["field"] == "content" => text(&payload["value"]).into_iter().collect(),
        "issue.create" | "project.create" => text(&payload["description"]).into_iter().collect(),
        "issue.update" | "project.update" if payload["field"] == "description" => {
            text(&payload["value"]).into_iter().collect()
        }
        "project_update.edit" if payload["field"] == "body" => text(&payload["value"]).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// The value of the field an effect edits, as its payload says it.
fn field_value(kind: &str, payload: &Value) -> Option<Value> {
    match kind {
        "pr.edit" => Some(payload["text"].clone()),
        "pr.comment.edit" => Some(payload["body"].clone()),
        "comment.update" | "issue.update" | "project.update" | "project_update.edit" | "document.update" => {
            Some(payload["value"].clone())
        }
        _ => None,
    }
}

/// A path on this machine that `text` links without it being a file kept with it.
fn stray(text: &str) -> Option<String> {
    files::shown_links(text).into_iter().map(|embed| embed.link).find(|link| {
        files::split_link(link).is_none()
            && (link.starts_with("file:") || (Path::new(link).is_absolute() && Path::new(link).is_file()))
    })
}

fn field<T: DeserializeOwned>(payload: &Value, name: &str) -> Option<T> {
    serde_json::from_value(payload[name].clone()).ok()
}

/// Where an effect's text is hosted, and the folder its files are kept in.
fn destination(
    read: &Reader<'_>,
    store: &FileStore,
    effect: &Effect,
) -> Result<Option<(Host, String, PathBuf)>, Error> {
    let payload = &effect.payload;
    if effect.kind.starts_with("pr.") {
        let Some(id) = field::<PullRequestId>(&payload["target"], "review") else { return Ok(None) };
        let scope = payload["target"]["scope"].as_str().unwrap_or_default().to_owned();
        return Ok(crate::data::review(read, id)?.map(|review| (Host::Github, scope, store.review_home(&review))));
    }
    let Some(connection) = connection(read, Host::Linear)? else { return Ok(None) };
    let home = if effect.kind.starts_with("project") {
        field::<ProjectId>(payload, "project").map(|id| store.project_dir(id))
    } else {
        field::<TaskId>(payload, "task").map(|id| store.task_dir(id))
    };
    Ok(home.map(|home| (Host::Linear, connection.id, home)))
}

/// Uploads the files the texts of `effect` embed, with `send`, which gives each one's address,
/// and rewrites the queued send and the texts kept here to link them. Returns the effect as it
/// is then, when it changed. Each address is kept as soon as it comes, so a send that's cut off
/// and tried again doesn't upload the file twice.
pub fn upload<E>(
    ctx: &Context<'_>,
    effect: &Effect,
    store: &FileStore,
    mut send: impl FnMut(&LocalFile) -> Result<String, E>,
) -> Result<Option<Effect>, Failed<E>> {
    let texts = texts(&effect.kind, &effect.payload);
    if let Some(path) = texts.iter().find_map(|text| stray(text)) {
        // A document has no files of its own to attach it to.
        let how = if effect.kind.starts_with("document.") { "take it out of" } else { "attach it to" };
        return Err(Failed::Refused(format!("{path} is a file on this computer: {how} the text to send it")));
    }
    let mut embeds: Vec<Embed> = texts.iter().flat_map(|text| files::shown_embeds(text)).collect();
    embeds.sort_by(|a, b| a.link.cmp(&b.link));
    embeds.dedup_by(|a, b| a.link == b.link);
    if embeds.is_empty() {
        return Ok(None);
    }
    // A document has no files of its own to send.
    if effect.kind.starts_with("document.") {
        let path = &embeds[0].link;
        return Err(Failed::Refused(format!("{path} is a file on this computer: take it out of the text to send it")));
    }
    let Some((host, scope, home)) = ctx.read(|read| destination(read, store, effect))? else {
        return Err(Failed::Refused("The files of this text can't be found".into()));
    };
    let known = ctx.read(HostedFiles::read)?;
    let mut links = BTreeMap::new();
    let mut waiting = Vec::new();
    // Every file is checked before any goes: an upload can't be taken back.
    for embed in embeds {
        let path = files::resolve(&home, &embed.link);
        let local = relative(&path, store);
        let found = known.0.values().find(|file| file.host == host && file.scope == scope && file.local == local);
        if let Some(found) = found {
            links.insert(embed.link, found.url.clone());
            continue;
        }
        let name = files::split_link(&embed.link).map_or("", |(_, name)| name).to_owned();
        let Some(size) = std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file).map(|meta| meta.len()) else {
            return Err(Failed::Missing(format!("{name} isn't on this computer")));
        };
        if let Some(why) = refusal(host, &scope, None, &name, size) {
            return Err(Failed::Refused(why));
        }
        let media_type = files::media_type(&name);
        waiting.push((embed.link, local, LocalFile { path, name, media_type, size }));
    }
    for (link, local, file) in waiting {
        let url = send(&file).map_err(Failed::Upload)?;
        let at = jiff::Timestamp::now().as_second();
        ctx.apply(&HostedFileAction::Uploaded(HostedFile {
            url: url.clone(),
            host,
            scope: scope.clone(),
            local,
            at,
            fetch: None,
        }))?;
        links.insert(link, url);
    }
    ctx.apply(&HostedFileAction::Linked { effect: effect.id.clone(), host, links })?;
    let now = ctx.read(|read| read.unsent_effect(&effect.connector, &effect.id))?;
    Ok(now.map(|unsent| unsent.effect))
}

/// `path` from the folder files are kept in, `/` separated.
fn relative(path: &Path, store: &FileStore) -> String {
    let rest = path.strip_prefix(store.root()).unwrap_or(path);
    let parts: Vec<_> = rest.components().map(|part| part.as_os_str().to_string_lossy()).collect();
    parts.join("/")
}

/// What a connector records of the files it uploads.
#[derive(Debug)]
pub enum HostedFileAction {
    /// The host has a file at an address.
    Uploaded(HostedFile),
    /// The files a queued send embeds are at these addresses (by their link): the send, those
    /// queued after it that embed them too, and the texts kept here link them there.
    Linked { effect: String, host: Host, links: BTreeMap<String, String> },
    /// Texts stored before images were fetched show these of `host`'s images.
    Want { host: Host, texts: Vec<String> },
    /// The image at `url` is now at `path`.
    Fetched { url: String, path: String },
    /// The image at this address couldn't be had: it's tried again later.
    Unavailable(String),
    /// The copy of the image at this address is gone: it's wanted again.
    Lost(String),
}

impl Action for HostedFileAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Uploaded(_) => "hosted_file.uploaded",
            Self::Linked { .. } => "hosted_file.linked",
            Self::Want { .. } => "hosted_file.want",
            Self::Fetched { .. } => "hosted_file.fetched",
            Self::Unavailable(_) => "hosted_file.unavailable",
            Self::Lost(_) => "hosted_file.lost",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let Actor::Connector { name } = tx.actor() else {
            return Err(Refused::NotAllowed("Only a connector records what it uploaded".into()));
        };
        let connector = name.clone();
        match self {
            Self::Uploaded(file) => {
                tx.put(file);
                Ok(())
            }
            Self::Linked { effect, host, links } => linked(tx, &connector, effect, *host, links),
            Self::Want { host, texts } => {
                let theirs = texts.iter().filter(|text| {
                    images::shown(text).iter().any(|image| images::image_host(&image.url) == Some(*host))
                });
                images::want(tx, theirs.map(String::as_str))
            }
            Self::Fetched { url, path } => images::fetched(tx, url, path),
            Self::Unavailable(url) => images::wanted_again(tx, url, true),
            Self::Lost(url) => images::wanted_again(tx, url, false),
        }
    }
}

fn linked(
    tx: &mut Tx<'_>,
    connector: &str,
    sending: &str,
    host: Host,
    links: &BTreeMap<String, String>,
) -> Result<(), Refused> {
    for row in tx.read().unsent(connector).map_err(invalid)? {
        let mut payload = row.effect.payload.clone();
        let changed = relink_value(&mut payload, links, host);
        if changed {
            tx.rewrite_unsent(&row.effect.id, &payload, field_value(&row.effect.kind, &payload).as_ref())?;
        }
        if changed || row.effect.id == sending {
            relink_kept(tx, &row.effect.kind, &payload, links, host)?;
        }
    }
    Ok(())
}

/// Relinks the item whose text the effect of `kind` sends.
fn relink_kept(
    tx: &mut Tx<'_>,
    kind: &str,
    payload: &Value,
    links: &BTreeMap<String, String>,
    host: Host,
) -> Result<(), Refused> {
    let key = |name: &str| field::<TaskId>(payload, name).map(TaskId::key);
    if kind.starts_with("pr.") {
        if let Some(id) = field::<PullRequestId>(&payload["target"], "review") {
            relink_entity::<PullRequest>(tx, &id.key(), links, host)?;
        }
    } else if kind.starts_with("comment.") {
        if let Some(id) = payload["entry"].as_str() {
            relink_entity::<HistoryEntry>(tx, id, links, host)?;
        }
    } else if kind.starts_with("issue.") {
        if let Some(id) = key("task") {
            relink_entity::<Task>(tx, &id, links, host)?;
        }
    } else if kind.starts_with("project_update.") {
        if let Some(id) = field::<crate::project_updates::ProjectUpdateId>(payload, "update") {
            relink_entity::<ProjectUpdate>(tx, &id.key(), links, host)?;
        }
    } else if kind.starts_with("project.")
        && let Some(id) = field::<ProjectId>(payload, "project")
    {
        relink_entity::<Project>(tx, &id.key(), links, host)?;
    }
    Ok(())
}

fn relink_entity<T: Entity>(
    tx: &mut Tx<'_>,
    id: &str,
    links: &BTreeMap<String, String>,
    host: Host,
) -> Result<(), Refused> {
    let Some(found) = tx.read().get::<T>(id).map_err(invalid)? else { return Ok(()) };
    let mut value = json!(found);
    if relink_value(&mut value, links, host) {
        let changed: T = serde_json::from_value(value).map_err(|error| Refused::Invalid(error.to_string()))?;
        tx.put(&changed);
    }
    Ok(())
}

/// [`relink`] on every string in `value`; whether one changed.
fn relink_value(value: &mut Value, links: &BTreeMap<String, String>, host: Host) -> bool {
    match value {
        Value::String(text) => {
            let now = relink(text, links, host);
            let changed = now != *text;
            *text = now;
            changed
        }
        // Every one is rewritten, so none is skipped once one changed.
        Value::Array(items) => {
            items.iter_mut().filter_map(|item| relink_value(item, links, host).then_some(())).count() > 0
        }
        Value::Object(fields) => {
            fields.values_mut().filter_map(|item| relink_value(item, links, host).then_some(())).count() > 0
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
    }

    /// What a whole path starts with.
    const ROOT: &str = if cfg!(windows) { "C:" } else { "" };

    #[test]
    fn each_link_is_replaced_where_it_is_and_the_rest_stays() {
        let text = "See ![a b.png](<files/1f/a b.png> \"Before\") and ![again](<files/1f/a b.png>).\n\
                    [n.pdf](files/2e/n.pdf) [doc](docs/x.md) ![web](https://example.com/a.png)\n\
                    `![code](<files/1f/a b.png>)`\n```\n![fence](files/2e/n.pdf)\n```";
        let links = links(&[("files/1f/a b.png", "https://h.test/u/1"), ("files/2e/n.pdf", "https://h.test/u/(2)")]);
        assert_eq!(
            relink(text, &links, Host::Linear),
            "See ![a b.png](https://h.test/u/1 \"Before\") and ![again](https://h.test/u/1).\n\
             [n.pdf](<https://h.test/u/(2)>) [doc](docs/x.md) ![web](https://example.com/a.png)\n\
             `![code](<files/1f/a b.png>)`\n```\n![fence](files/2e/n.pdf)\n```"
        );
    }

    #[test]
    fn each_host_is_given_the_form_it_shows() {
        let links = links(&[("files/1f/a.mp4", "https://h.test/v"), ("files/2e/b.png", "https://h.test/i")]);
        let github = |text: &str| relink(text, &links, Host::Github);
        let linear = |text: &str| relink(text, &links, Host::Linear);
        for written in ["[a.mp4](<files/1f/a.mp4>)", "![a.mp4](<files/1f/a.mp4>)"] {
            let text = format!("Look:\n{written}\nThen.");
            assert_eq!(github(&text), "Look:\n\nhttps://h.test/v\n\nThen.");
            assert_eq!(linear(&text), "Look:\n![a.mp4](https://h.test/v)\nThen.");
            assert_eq!(github(written), "https://h.test/v");
        }
        assert_eq!(github("A\n\n![a](files/1f/a.mp4)\n\nB"), "A\n\nhttps://h.test/v\n\nB");
        // In a sentence a video is a plain link on GitHub, and an image stays as it was written.
        assert_eq!(github("In ![a](files/1f/a.mp4) line"), "In [a](https://h.test/v) line");
        assert_eq!(github("In [a](files/1f/a.mp4) line"), "In [a](https://h.test/v) line");
        assert_eq!(linear("In [a](files/1f/a.mp4) line"), "In [a](https://h.test/v) line");
        assert_eq!(
            github("In ![b](files/2e/b.png) and [b](files/2e/b.png)"),
            "In ![b](https://h.test/i) and [b](https://h.test/i)"
        );
        // An image linked alone on its line shows, so it's sent as one that does.
        assert_eq!(github("[b](files/2e/b.png)"), "![b](https://h.test/i)");
        assert_eq!(github("[b](files/2e/b.png) [a](files/1f/a.mp4)"), "![b](https://h.test/i)\n\nhttps://h.test/v");
    }

    #[test]
    fn a_video_read_by_an_agent_is_written_back_as_it_was() {
        let url = "https://github.com/user-attachments/assets/1";
        let linear = "https://uploads.linear.app/w/a";
        let store = FileStore::new("/data/tasks");
        let file = |url: &str, host, local: &str| HostedFile {
            url: url.into(),
            host,
            scope: String::new(),
            local: local.into(),
            at: 0,
            fetch: None,
        };
        let hosted = HostedFiles::new([
            file(url, Host::Github, &format!("{ROOT}/cache/1/video.mp4")),
            file(linear, Host::Linear, &format!("{ROOT}/cache/2/video.mp4")),
        ]);
        for text in [format!("Look:\n\n{url}\n\nThen."), format!("Look:\n{url}\nThen."), url.to_owned()] {
            let read = hosted.paths(&text, &store);
            assert!(read.contains(&format!("![video.mp4](<{ROOT}/cache/1/video.mp4>)")), "{read}");
            assert_eq!(hosted.addresses(&read), text);
        }
        assert_eq!(hosted.addresses(&format!("[the clip]({ROOT}/cache/1/video.mp4)")), url);
        let text = format!("![demo.mp4]({linear})");
        assert_eq!(hosted.addresses(&hosted.paths(&text, &store)), text);
        // What leads nowhere here stays.
        let other = "https://github.com/user-attachments/assets/2";
        assert_eq!(hosted.paths(other, &store), other);
    }

    #[test]
    fn our_own_video_on_github_reads_and_goes_back_as_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        let url = "https://github.com/user-attachments/assets/upload-1";
        let hosted = HostedFiles::new([HostedFile {
            url: url.into(),
            host: Host::Github,
            scope: "o/demo".into(),
            local: "t3/files/1f/demo.mp4".into(),
            at: 0,
            fetch: None,
        }]);
        let text = format!("Look:\n\n{url}\n\nThen.");
        let shown = hosted.localize(&text, &store, &[store.task_dir(TaskId(3))]);
        assert_eq!(shown, "Look:\n\n![demo.mp4](<files/1f/demo.mp4>)\n\nThen.");
        assert_eq!(relink(&shown, &links(&[("files/1f/demo.mp4", url)]), Host::Github), text);
        assert_eq!(hosted.without(&text, "1f"), "Look:\n\n\nThen.");
    }

    #[test]
    fn what_each_host_refuses_is_said() {
        let github = |can_write, name: &str, size| refusal(Host::Github, "o/demo", can_write, name, size);
        assert_eq!(github(Some(true), "a.png", 10 * MB), None);
        assert_eq!(github(None, "a.mov", 100 * MB), None);
        assert_eq!(github(Some(false), "a.png", 1).as_deref(), Some("Needs write access to o/demo to attach files"));
        assert_eq!(github(None, "a.png", 0).as_deref(), Some("a.png is empty"));
        assert_eq!(github(None, "a.png", 10 * MB + 1).as_deref(), Some("a.png is over GitHub's 10 MB for images"));
        assert_eq!(github(None, "a.mp4", 101 * MB).as_deref(), Some("a.mp4 is over GitHub's 100 MB for videos"));
        assert_eq!(github(None, "a.pdf", 1).as_deref(), Some("GitHub takes only images and videos, not a.pdf"));
        assert_eq!(refusal(Host::Linear, "linear", None, "a.pdf", 50 * MB), None);
        assert_eq!(refusal(Host::Linear, "linear", None, "a.pdf", 0).as_deref(), Some("a.pdf is empty"));
    }

    #[test]
    fn a_fetched_image_is_read_by_its_path_and_written_back_by_its_address() {
        let url = "https://github.com/user-attachments/assets/1";
        let store = FileStore::new("/data/tasks");
        let file = |local: &str, fetch| HostedFile {
            url: url.into(),
            host: Host::Github,
            scope: String::new(),
            local: local.into(),
            at: 0,
            fetch,
        };
        let text = format!("![a]({url}) <img width=\"9\" src=\"{url}\">");
        let wanted = HostedFiles::new([file("", Some(Fetch::default()))]);
        assert_eq!(wanted.paths(&text, &store), text);
        let hosted = HostedFiles::new([file(&format!("{ROOT}/cache/a.png"), None)]);
        // The views keep the address, and look it up.
        assert_eq!(hosted.localize(&text, &store, &[]), text);
        let read = hosted.paths(&text, &store);
        assert_eq!(read, format!("![a](<{ROOT}/cache/a.png>) <img width=\"9\" src=\"{ROOT}/cache/a.png\">"));
        assert_eq!(hosted.addresses(&read), text);
    }

    #[test]
    fn an_address_shows_and_reads_as_its_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        let hosted = HostedFiles::new([HostedFile {
            url: "https://h.test/u/1".into(),
            host: Host::Linear,
            scope: "linear".into(),
            local: "t3/files/1f/a.png".into(),
            at: 0,
            fetch: None,
        }]);
        let text = "![a](https://h.test/u/1?signature=x) ![b](https://h.test/u/2)";
        let shown = hosted.localize(text, &store, &[store.task_dir(TaskId(3))]);
        assert_eq!(shown, "![a](<files/1f/a.png>) ![b](https://h.test/u/2)");
        let path = files::resolve(store.root(), "t3/files/1f/a.png");
        assert!(hosted.paths(text, &store).starts_with(&format!("![a](<{}>)", files::linked(&path))));
        // Another ticket's text gets the path.
        assert!(hosted.localize(text, &store, &[store.task_dir(TaskId(4))]).contains(&files::linked(&path)));
        assert_eq!(hosted.without("x\n![a](https://h.test/u/1)\ny", "1f"), "x\ny");
    }
}
