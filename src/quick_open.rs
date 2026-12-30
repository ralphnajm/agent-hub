//! What the global search (Ctrl+P) finds: a source per tab turns its local
//! data into [`Row`]s, and [`Index::search`] ranks them for what's typed, with
//! the matched letters for marking. What has the words as typed comes before what only
//! has their letters, so nothing a list's own search finds is crowded out. Text in files
//! isn't ranked: [`found_rows`] has the lines `ar_repo::grep` finds, in its order; and the
//! text of chats is found by `ar_data::history`, as History finds it. No GPUI here: the palette in
//! `ui::quick_open` draws the hits and opens the [`Target`] of the one chosen.
//!
//! GitHub and Linear items (a pull request, an issue) can come in as rows of
//! their own through the same sources: `host` says where one lives.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use ar_data::app_usage::SearchTab;
use ar_data::history;
use ar_data::settings::schema::Def;
use ar_repo::files::Entry;
use ar_repo::fuzzy;
use ar_repo::grep::Match;
use ar_tasks::documents::DocId;
use ar_tasks::projects::{Project, ProjectId, ProjectStatus};
use ar_tasks::{Host, PullRequestId, Status, TaskId, ThreadRef};

/// The most results shown.
pub const LIMIT: usize = 100;

/// A line found is cut to this many characters before its first match when more come before it...
const LEAD: usize = 20;
/// ...and to this many in all, more than a row has room for.
const LINE: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    Files,
    /// The text in the files.
    Contents,
    Tickets,
    Documents,
    Reviews,
    Conversations,
    Projects,
    Settings,
}

impl Tab {
    pub const ALL: [Self; 8] = [
        Self::Files,
        Self::Contents,
        Self::Tickets,
        Self::Documents,
        Self::Reviews,
        Self::Conversations,
        Self::Projects,
        Self::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Contents => "Contents",
            Self::Tickets => "Tickets",
            Self::Documents => "Documents",
            Self::Reviews => "Pull requests",
            Self::Conversations => "Conversations",
            Self::Projects => "Projects",
            Self::Settings => "Settings",
        }
    }

    /// What it's counted as.
    pub fn counted(self) -> SearchTab {
        match self {
            Self::Files => SearchTab::Files,
            Self::Contents => SearchTab::Contents,
            Self::Tickets => SearchTab::Tickets,
            Self::Documents => SearchTab::Documents,
            Self::Reviews => SearchTab::PullRequests,
            Self::Conversations => SearchTab::Conversations,
            Self::Projects => SearchTab::Projects,
            Self::Settings => SearchTab::Settings,
        }
    }

    fn position(self) -> usize {
        Self::ALL.iter().position(|tab| *tab == self).unwrap_or_default()
    }

    /// The tab after this one, the first after the last.
    pub fn next(self) -> Self {
        Self::ALL[(self.position() + 1) % Self::ALL.len()]
    }

    /// The tab before this one, the last before the first.
    pub fn previous(self) -> Self {
        Self::ALL[(self.position() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// What Enter on a row opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `path`, relative to `folder`, at `line` if one was found in it.
    File {
        folder: Arc<Path>,
        path: String,
        line: Option<u32>,
    },
    /// A changed file of the pull request on screen, in its Files.
    Changed {
        review: PullRequestId,
        path: String,
    },
    Ticket(TaskId),
    Document(DocId),
    Review(PullRequestId),
    Conversation(ThreadRef),
    Project(ProjectId),
    /// The setting with this id.
    Setting(&'static str),
    /// Not an item: the repo the files are narrowed to, picked from the repo chip; none for all repos.
    Repo(Option<PathBuf>),
}

/// One thing the search can find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub target: Target,
    /// Its key, such as `AH-237` or `CR-12`.
    pub key: Option<String>,
    /// A file's name, or the title of anything else.
    pub title: String,
    /// What's muted beside the title: a file's folder, a review's state.
    pub detail: String,
    /// The repo it belongs to, muted before the detail; none for an item without one.
    pub repo: Option<String>,
    /// Its assignee or who it waits on, for the row's end.
    pub badge: Option<String>,
    /// A ticket's status, drawn as its icon.
    pub status: Option<Status>,
    /// A project's status, drawn as its icon.
    pub project: Option<ProjectStatus>,
    /// Where it lives when not here; none for a local item.
    pub host: Option<Host>,
    /// More it's found by, after the title and key.
    pub words: String,
    /// Whether it comes after everything else that matches, as a deleted ticket does.
    pub last: bool,
}

impl Row {
    pub fn new(target: Target, title: impl Into<String>) -> Self {
        Self {
            target,
            key: None,
            title: title.into(),
            detail: String::new(),
            repo: None,
            badge: None,
            status: None,
            project: None,
            host: None,
            words: String::new(),
            last: false,
        }
    }

    #[must_use]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    #[must_use]
    pub fn repo(mut self, repo: impl Into<String>) -> Self {
        self.repo = Some(repo.into());
        self
    }

    #[must_use]
    pub fn badge(mut self, badge: impl Into<String>) -> Self {
        self.badge = Some(badge.into());
        self
    }

    #[must_use]
    pub fn status(mut self, status: Status) -> Self {
        self.status = Some(status);
        self
    }

    #[must_use]
    pub fn host(mut self, host: Host) -> Self {
        self.host = Some(host);
        self
    }

    #[must_use]
    pub fn words(mut self, words: impl Into<String>) -> Self {
        self.words = words.into();
        self
    }

    #[must_use]
    pub fn last(mut self) -> Self {
        self.last = true;
        self
    }
}

/// A row that matched, and which of its letters to mark (char indices).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hit {
    /// Its place among the index's rows.
    pub index: usize,
    pub key_marks: Vec<usize>,
    pub title_marks: Vec<usize>,
    /// Letters of the detail, or of the excerpt in its place.
    pub detail_marks: Vec<usize>,
    /// The part of a chat's text that was found, in place of the row's detail.
    pub excerpt: Option<String>,
}

/// Rows with the text each is matched against, made once so every keystroke
/// only ranks: by the first search for something typed, in the background, so
/// opening doesn't wait for it.
#[derive(Debug, Default)]
struct Part {
    rows: Vec<Row>,
    files: bool,
    texts: OnceLock<Vec<String>>,
    /// Whether its rows that have what's typed come before the other parts'.
    first: bool,
    /// Each row's text, then its text with its words, in lowercase.
    lower: OnceLock<Vec<(String, String)>>,
}

impl Part {
    fn new(rows: Vec<Row>, files: bool, first: bool) -> Self {
        Self { rows, files, texts: OnceLock::new(), first, lower: OnceLock::new() }
    }

    fn texts(&self) -> &[String] {
        self.texts.get_or_init(|| self.rows.iter().map(|row| text_of(row, self.files)).collect())
    }

    fn lower(&self) -> &[(String, String)] {
        self.lower.get_or_init(|| {
            let lower = |(row, text): (&Row, &String)| {
                let text = text.to_lowercase();
                let all = format!("{text}\n{}", row.words.to_lowercase());
                (text, all)
            };
            self.rows.iter().zip(self.texts()).map(lower).collect()
        })
    }
}

/// How a row matched, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum How {
    /// Its key and title have every word typed.
    Text,
    /// Every word is somewhere in it.
    Words,
    /// Its key and title have the letters typed, in order.
    Letters,
}

/// A row that matched, before it's known whether it's among those shown.
struct Found {
    index: usize,
    /// What it's sorted by: how it matched, then how well.
    order: (bool, How, Reverse<i32>),
    positions: Vec<usize>,
}

/// A tab's rows, in one part or several shared ones (the files of each repo,
/// kept by the repo and borrowed by the index of all of them).
#[derive(Debug, Clone, Default)]
pub struct Index {
    files: bool,
    parts: Vec<Arc<Part>>,
}

impl Index {
    pub fn new(tab: Tab, rows: Vec<Row>) -> Self {
        let files = tab == Tab::Files;
        Self { files, parts: vec![Arc::new(Part::new(rows, files, false))] }
    }

    /// The files a pull request changes: those with what's typed in their path come before any
    /// other file, once merged with the rest.
    pub fn changed_files(review: PullRequestId, key: &str, paths: &[String]) -> Self {
        let row = |path: &String| {
            let (detail, name) = path.rsplit_once('/').unwrap_or(("", path));
            Row::new(Target::Changed { review, path: path.clone() }, name).detail(detail).repo(key)
        };
        Self { files: true, parts: vec![Arc::new(Part::new(paths.iter().map(row).collect(), true, true))] }
    }

    /// The rows of `indexes` one after the other, sharing their rows and texts.
    pub fn merge<'a>(indexes: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut merged = Self::default();
        for index in indexes {
            merged.files = index.files;
            merged.parts.extend(index.parts.iter().cloned());
        }
        merged
    }

    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.parts.iter().flat_map(|part| part.rows.iter())
    }

    /// The row at `index`, counted over all the parts.
    pub fn row(&self, mut index: usize) -> Option<&Row> {
        for part in &self.parts {
            if index < part.rows.len() {
                return part.rows.get(index);
            }
            index -= part.rows.len();
        }
        None
    }

    /// The rows `query` matches, best first, at most `limit`. Without a query,
    /// the first rows in the order they were given. First come those with every word in their
    /// key and title, then those with every word somewhere, such as a ticket's description,
    /// then those with only the letters.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        self.search_chats(query, Vec::new(), limit)
    }

    /// The chats among the rows: their ids and titles, as [`history::search`] takes them.
    pub fn chats(&self) -> Vec<(String, String)> {
        self.rows()
            .filter_map(|row| match &row.target {
                Target::Conversation(thread) => Some((thread.id.clone(), row.title.clone())),
                _ => None,
            })
            .collect()
    }

    /// As [`Self::search`], with the chats [`history::search`] found by their text for the same
    /// query, which come in its order after those with every word in their title.
    pub fn search_chats(&self, query: &str, chats: Vec<history::Hit>, limit: usize) -> Vec<Hit> {
        let chats: HashMap<String, (usize, history::Hit)> =
            chats.into_iter().enumerate().map(|(at, hit)| (hit.id.clone(), (at, hit))).collect();
        let hits = self.ranked(query, &chats, limit);
        // A pull request asked for by the key it had.
        match PullRequestId::current_query(query) {
            Some(current) if hits.is_empty() => self.ranked(&current, &chats, limit),
            _ => hits,
        }
    }

    fn ranked(&self, query: &str, chats: &HashMap<String, (usize, history::Hit)>, limit: usize) -> Vec<Hit> {
        if query.trim().is_empty() {
            let rows = 0..self.rows().count().min(limit);
            return rows.map(|index| Hit { index, ..Hit::default() }).collect();
        }
        let lower = query.to_lowercase();
        let words: Vec<&str> = lower.split_whitespace().collect();
        let mut found = Vec::new();
        let mut offset = 0;
        for part in &self.parts {
            if self.files && !part.first {
                // There can be very many files, and their letters are what they're found by.
                found.extend(fuzzy::rank(query, part.texts(), limit).into_iter().map(|ranked| Found {
                    index: offset + ranked.index,
                    order: (false, How::Letters, Reverse(ranked.score)),
                    positions: ranked.positions,
                }));
            } else {
                let rows = part.rows.iter().zip(part.texts()).zip(part.lower()).enumerate();
                found.extend(rows.filter_map(|(at, ((row, text), lowered))| {
                    let (how, score, positions) = matched(query, &words, row, text, lowered, chats)?;
                    Some(Found { index: offset + at, order: (row.last, how, Reverse(score)), positions })
                }));
            }
            offset += part.rows.len();
        }
        // Stable, so equals keep the parts' order.
        found.sort_by_key(|found| found.order);
        found.truncate(limit);
        found
            .into_iter()
            .filter_map(|found| {
                let row = self.row(found.index)?;
                let chat = chat_of(row, chats).filter(|_| found.order.1 == How::Words);
                Some(match chat {
                    Some((_, chat)) => Hit {
                        index: found.index,
                        title_marks: chars_in(&row.title, &chat.title_matches),
                        detail_marks: chars_in(&chat.excerpt.text, &chat.excerpt.matches),
                        excerpt: Some(chat.excerpt.text.clone()),
                        ..Hit::default()
                    },
                    None => self.split(found.index, row, &found.positions),
                })
            })
            .collect()
    }

    /// Where the matched letters of `row`'s text (`positions`) fall in its parts.
    fn split(&self, index: usize, row: &Row, positions: &[usize]) -> Hit {
        let mut hit = Hit { index, ..Hit::default() };
        if self.files {
            // `folder/name`: the folder's letters, a slash, then the name's.
            let folder = row.detail.chars().count();
            for &at in positions {
                if at < folder {
                    hit.detail_marks.push(at);
                } else if at > folder {
                    hit.title_marks.push(at - folder - 1);
                }
            }
            if row.detail.is_empty() {
                hit.title_marks = positions.to_vec();
            }
        } else {
            // `KEY title`, or just the title.
            let key = row.key.as_ref().map(|key| key.chars().count());
            for &at in positions {
                match key {
                    Some(key) if at < key => hit.key_marks.push(at),
                    Some(key) if at > key => hit.title_marks.push(at - key - 1),
                    Some(_) => {}
                    None => hit.title_marks.push(at),
                }
            }
        }
        hit
    }
}

fn chat_of<'a>(row: &Row, chats: &'a HashMap<String, (usize, history::Hit)>) -> Option<&'a (usize, history::Hit)> {
    match &row.target {
        Target::Conversation(thread) => chats.get(&thread.id),
        _ => None,
    }
}

/// How `row` matches `query`, whose lowercase words are `words`: how well, and the letters of its text to mark.
fn matched(
    query: &str,
    words: &[&str],
    row: &Row,
    text: &str,
    (lower, all): &(String, String),
    chats: &HashMap<String, (usize, history::Hit)>,
) -> Option<(How, i32, Vec<usize>)> {
    let score = |words: &[&str]| fuzzy::score(&words.join(" "), text).map(|found| (found.score, found.positions));
    if words.iter().all(|word| lower.contains(word)) {
        let (score, positions) = score(words).unwrap_or_default();
        return Some((How::Text, score, positions));
    }
    if let Some((at, _)) = chat_of(row, chats) {
        // In the order found.
        return Some((How::Words, -i32::try_from(*at).unwrap_or(i32::MAX), Vec::new()));
    }
    if words.iter().all(|word| all.contains(word)) {
        let here: Vec<&str> = words.iter().copied().filter(|word| lower.contains(word)).collect();
        return Some((How::Words, 0, score(&here).unwrap_or_default().1));
    }
    let found = fuzzy::score(query, text)?;
    Some((How::Letters, found.score, found.positions))
}

/// The characters of `text` in the byte `ranges`, as char indices.
fn chars_in(text: &str, ranges: &[Range<usize>]) -> Vec<usize> {
    let within = |at: usize| ranges.iter().any(|range| range.contains(&at));
    text.char_indices().enumerate().filter(|(_, (at, _))| within(*at)).map(|(index, _)| index).collect()
}

/// What a row is matched against: a file's whole path, or its key and title.
fn text_of(row: &Row, file: bool) -> String {
    if file {
        if row.detail.is_empty() { row.title.clone() } else { format!("{}/{}", row.detail, row.title) }
    } else {
        match &row.key {
            Some(key) => format!("{key} {}", row.title),
            None => row.title.clone(),
        }
    }
}

/// A row for each file of `entries`, those in `changed` first: with nothing
/// typed, the files being worked on are what's offered.
pub fn file_rows(folder: &Arc<Path>, repo: Option<&str>, entries: &[Entry], changed: &[String]) -> Vec<Row> {
    let files: HashSet<&str> = entries.iter().filter(|entry| !entry.is_dir).map(|entry| entry.path.as_str()).collect();
    let first = changed.iter().map(String::as_str).filter(|path| files.contains(path));
    let first: Vec<&str> = {
        let mut seen = HashSet::new();
        first.filter(|path| seen.insert(*path)).collect()
    };
    let already: HashSet<&str> = first.iter().copied().collect();
    let rest = entries
        .iter()
        .filter(|entry| !entry.is_dir && !already.contains(entry.path.as_str()))
        .map(|entry| entry.path.as_str());
    first.iter().copied().chain(rest).map(|path| file_row(folder, repo, path)).collect()
}

fn file_row(folder: &Arc<Path>, repo: Option<&str>, path: &str) -> Row {
    let (detail, name) = path.rsplit_once('/').unwrap_or(("", path));
    let row = Row::new(Target::File { folder: folder.clone(), path: path.to_owned(), line: None }, name).detail(detail);
    match repo {
        Some(repo) => row.repo(repo),
        None => row,
    }
}

/// A document to be found: its title, its folder's path, whether it's archived, and its host.
#[derive(Debug, Clone)]
pub struct FoundDocument {
    pub id: DocId,
    pub title: String,
    pub folder: String,
    pub archived: bool,
    pub host: Option<Host>,
}

/// A row for each document, found by title and key as in Documents.
pub fn document_rows(docs: Vec<FoundDocument>) -> Vec<Row> {
    let row = |FoundDocument { id, title, folder, archived, host }| {
        let detail = match (folder.is_empty(), archived) {
            (_, false) => folder,
            (true, true) => "Archived".to_owned(),
            (false, true) => format!("{folder} · Archived"),
        };
        let mut row = Row::new(Target::Document(id), title).key(id.key()).detail(detail);
        row.host = host;
        row
    };
    docs.into_iter().map(row).collect()
}

/// A row for each project, the archived ones last, found by name as in the list of projects.
pub fn project_rows(projects: &[Project]) -> Vec<Row> {
    let (archived, current): (Vec<&Project>, Vec<&Project>) = projects.iter().partition(|project| project.archived);
    let row = |project: &Project| {
        let status = project.status.label();
        let mut row = Row::new(Target::Project(project.id), project.name.clone());
        row.detail = if project.archived { format!("{status} · Archived") } else { status.to_owned() };
        row.project = Some(project.status);
        row.host = project.remote.as_ref().map(|remote| remote.host);
        row
    };
    current.into_iter().chain(archived).map(row).collect()
}

/// A row for each setting, found by all that Settings' own search looks at.
pub fn setting_rows(defs: &'static [Def]) -> Vec<Row> {
    let row = |def: &'static Def| {
        let place = match &def.group {
            Some(group) => format!("{} · {group}", def.tab.label()),
            None => def.tab.label().to_owned(),
        };
        let words = format!("{place} {}", def.description);
        Row::new(Target::Setting(&def.id), def.label.clone()).detail(place).words(words)
    };
    defs.iter().map(row).collect()
}

/// A row for each line found in the files of `repos` (their folders and what
/// they're called), with its hit: `found` says which repo a match is in. In the
/// order found, not ranked.
pub fn found_rows(repos: &[(Arc<Path>, String)], found: Vec<(usize, Match)>) -> (Index, Vec<Hit>) {
    let mut rows = Vec::new();
    let mut hits = Vec::new();
    for (at, found) in found {
        let Some((folder, repo)) = repos.get(at) else { continue };
        let (text, title_marks) = excerpt(&found.text, &found.marks);
        hits.push(Hit { index: rows.len(), title_marks, ..Hit::default() });
        let detail = format!("{}:{}", found.path, found.line);
        let target = Target::File { folder: folder.clone(), path: found.path, line: Some(found.line) };
        rows.push(Row::new(target, text).detail(detail).repo(repo.clone()));
    }
    (Index::new(Tab::Contents, rows), hits)
}

/// A line of a file as its row shows it, with its marks: without the space
/// around it, and cut before its first match when that's far in.
fn excerpt(line: &str, marks: &[usize]) -> (String, Vec<usize>) {
    let first = marks.first().copied().unwrap_or_default();
    // Space that was searched for stays.
    let indent = line.chars().take_while(|c| c.is_whitespace()).count().min(first);
    let (start, lead) = if first - indent > LEAD * 2 { (first - LEAD, "…") } else { (indent, "") };
    let shown = line.trim_end().chars().skip(start).take(LINE).map(|c| if c.is_control() { ' ' } else { c });
    let text: String = lead.chars().chain(shown).collect();
    let length = text.chars().count();
    let marks = marks.iter().map(|mark| mark - start + lead.chars().count()).filter(|mark| *mark < length).collect();
    (text, marks)
}

/// The folder's own name.
fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// What each of `paths` is called in the search: its folder's name, with the
/// parent folder's before it (`work/demo`) when another has the same name.
pub fn repo_labels(paths: &[PathBuf]) -> Vec<String> {
    let names: Vec<String> = paths.iter().map(|path| folder_name(path)).collect();
    paths
        .iter()
        .zip(&names)
        .map(|(path, name)| {
            let same = names.iter().filter(|other| *other == name).count() > 1;
            match path.parent().filter(|_| same) {
                Some(parent) => format!("{}/{name}", folder_name(parent)),
                None => name.clone(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> Entry {
        Entry { name: path.rsplit('/').next().unwrap().to_owned(), path: path.to_owned(), is_dir: false }
    }

    fn folder() -> Arc<Path> {
        Arc::from(Path::new("/repo"))
    }

    fn files(paths: &[&str], changed: &[&str]) -> Index {
        let entries: Vec<Entry> = paths.iter().map(|path| entry(path)).collect();
        let changed: Vec<String> = changed.iter().map(|path| (*path).to_owned()).collect();
        Index::new(Tab::Files, file_rows(&folder(), None, &entries, &changed))
    }

    fn ticket(id: u64, title: &str, purpose: &str) -> Row {
        Row::new(Target::Ticket(TaskId(id)), title).key(TaskId(id).to_string()).words(purpose)
    }

    #[test]
    fn a_file_is_its_name_with_its_folder() {
        let index = files(&["src/ui/chat.rs", "README.md"], &[]);
        let rows: Vec<&Row> = index.rows().collect();
        assert_eq!((rows[0].title.as_str(), rows[0].detail.as_str()), ("chat.rs", "src/ui"));
        assert_eq!((rows[1].title.as_str(), rows[1].detail.as_str()), ("README.md", ""));
        assert_eq!(rows[0].target, Target::File { folder: folder(), path: "src/ui/chat.rs".into(), line: None });
    }

    #[test]
    fn matched_letters_fall_in_the_name_and_the_folder() {
        let index = files(&["src/ui/chat.rs"], &[]);
        let hits = index.search("uichat", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].detail_marks, vec![4, 5]);
        assert_eq!(hits[0].title_marks, vec![0, 1, 2, 3]);
        let top = files(&["README.md"], &[]).search("read", 10);
        assert_eq!(top[0].title_marks, vec![0, 1, 2, 3]);
        assert_eq!(top[0].detail_marks, Vec::<usize>::new());
    }

    #[test]
    fn the_name_beats_a_folder_match() {
        let index = files(&["chat/other.rs", "src/chat.rs"], &[]);
        let hits = index.search("chat", 10);
        assert_eq!(index.row(hits[0].index).unwrap().title, "chat.rs");
    }

    #[test]
    fn no_query_keeps_the_order_with_changed_files_first() {
        let index = files(&["a.rs", "b.rs", "c/d.rs"], &["c/d.rs", "gone.rs", "c/d.rs"]);
        let order: Vec<&str> =
            index.search("", 10).iter().map(|hit| index.row(hit.index).unwrap().title.as_str()).collect();
        assert_eq!(order, ["d.rs", "a.rs", "b.rs"]);
    }

    #[test]
    fn folders_are_not_files() {
        let entries = vec![Entry { name: "src".into(), path: "src".into(), is_dir: true }, entry("src/main.rs")];
        let rows = file_rows(&folder(), None, &entries, &[]);
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn only_the_limit_is_returned() {
        let paths: Vec<String> = (0..300).map(|n| format!("dir/file{n}.rs")).collect();
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        let index = files(&paths, &[]);
        assert_eq!(index.search("", LIMIT).len(), LIMIT);
        assert_eq!(index.search("file", LIMIT).len(), LIMIT);
    }

    #[test]
    fn a_ticket_is_found_by_number_key_or_title() {
        let index = Index::new(Tab::Tickets, vec![ticket(236, "Reviews inbox", ""), ticket(237, "Global search", "")]);
        for query in ["237", "ah237", "AH-237", "glob", "ah-237 search"] {
            let hits = index.search(query, 10);
            assert_eq!(hits.first().map(|hit| hit.index), Some(1), "{query}");
        }
        let hit = &index.search("ah237", 10)[0];
        assert_eq!(hit.key_marks, vec![0, 1, 3, 4, 5]);
        assert_eq!(hit.title_marks, Vec::<usize>::new());
        let by_title = &index.search("glob", 10)[0];
        assert_eq!(by_title.title_marks, vec![0, 1, 2, 3]);
        assert_eq!(by_title.key_marks, Vec::<usize>::new());
    }

    #[test]
    fn the_words_find_a_ticket_after_the_titles() {
        let index = Index::new(
            Tab::Tickets,
            vec![ticket(1, "Palette", "a quick way to jump to files"), ticket(2, "Jump to files", "")],
        );
        let hits = index.search("jump files", 10);
        assert_eq!(hits.iter().map(|hit| hit.index).collect::<Vec<_>>(), vec![1, 0]);
        assert!(hits[1].title_marks.is_empty(), "found by purpose, nothing to mark");
        assert_eq!(index.search("jump nothing", 10), Vec::<Hit>::new());
    }

    fn titles<'a>(index: &'a Index, hits: &[Hit]) -> Vec<&'a str> {
        hits.iter().map(|hit| index.row(hit.index).unwrap().title.as_str()).collect()
    }

    #[test]
    fn what_has_the_words_is_never_crowded_out_by_letters() {
        // More titles with the letters of "sync" in order than are shown.
        let mut rows: Vec<Row> = (1..=300).map(|id| ticket(id, "Save your name once", "")).collect();
        rows.push(ticket(301, "Imports", "Keep them in SYNC with Linear"));
        rows.push(ticket(302, "Linear sync", ""));
        let index = Index::new(Tab::Tickets, rows);
        let hits = index.search("sync", LIMIT);
        assert_eq!(hits.len(), LIMIT);
        assert_eq!(titles(&index, &hits)[..3], ["Linear sync", "Imports", "Save your name once"]);
        // Words in the title and in the rest together, whatever the case.
        let hits = index.search("Imports LINEAR", LIMIT);
        assert_eq!(titles(&index, &hits), ["Imports"]);
        assert_eq!(hits[0].title_marks, vec![0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn a_deleted_ticket_comes_after_the_others() {
        let rows = vec![ticket(1, "Export", "").last(), ticket(2, "Old board", "has an export")];
        let index = Index::new(Tab::Tickets, rows);
        assert_eq!(titles(&index, &index.search("export", 10)), ["Old board", "Export"]);
    }

    #[test]
    fn documents_are_found_by_title_and_key_the_archived_ones_too() {
        let doc = |id, title: &str, folder: &str, archived| FoundDocument {
            id: DocId(id),
            title: title.to_owned(),
            folder: folder.to_owned(),
            archived,
            host: None,
        };
        let docs = vec![
            FoundDocument { host: Some(Host::Linear), ..doc(12, "Release guide", "Guides", false) },
            doc(1, "Old plan", "Plans", true),
            doc(3, "Loose note", "", true),
        ];
        let index = Index::new(Tab::Documents, document_rows(docs));
        let details: Vec<&str> = index.rows().map(|row| row.detail.as_str()).collect();
        assert_eq!(details, ["Guides", "Plans · Archived", "Archived"]);
        assert_eq!(index.rows().filter_map(|row| row.host).collect::<Vec<_>>(), [Host::Linear]);
        assert_eq!(titles(&index, &index.search("PLAN", 10)), ["Old plan"]);
        assert_eq!(titles(&index, &index.search("doc-1", 10)), ["Old plan", "Release guide"]);
    }

    #[test]
    fn projects_are_found_by_name_the_archived_ones_too() {
        let project = |id: u64, name: &str, status: &str, archived: bool| -> Project {
            let body = serde_json::json!({
                "id": ProjectId(id), "name": name, "status": status, "created": 0, "updated": 0, "archived": archived,
            });
            serde_json::from_value(body).unwrap()
        };
        let projects = [project(1, "Old website", "completed", true), project(2, "Website", "started", false)];
        let index = Index::new(Tab::Projects, project_rows(&projects));
        assert_eq!(titles(&index, &index.search("", 10)), ["Website", "Old website"]);
        assert_eq!(titles(&index, &index.search("WEBSITE", 10)), ["Website", "Old website"]);
        let hits = index.search("old", 10);
        let row = index.row(hits[0].index).unwrap();
        assert_eq!((&row.target, row.project), (&Target::Project(ProjectId(1)), Some(ProjectStatus::Completed)));
        assert!(row.detail.ends_with(" · Archived"), "{}", row.detail);
    }

    #[test]
    fn every_setting_its_own_search_finds_is_found() {
        use ar_data::settings::schema;
        let index = Index::new(Tab::Settings, setting_rows(schema::defs()));
        // By label, description, group, tab, and several of them at once.
        for query in ["Theme file", "caches", "needs your input", "startup", "keyboard", "claude", "general repo"] {
            let wanted = schema::search(query);
            assert!(!wanted.is_empty(), "{query}");
            let hits = index.search(query, LIMIT);
            let found: Vec<&Target> = hits.iter().map(|hit| &index.row(hit.index).unwrap().target).collect();
            for def in wanted {
                assert!(found.contains(&&Target::Setting(&def.id)), "{query}: {}", def.id);
            }
        }
        let hits = index.search("theme file", LIMIT);
        assert_eq!(index.row(hits[0].index).unwrap().target, Target::Setting("theme"));
    }

    fn chat(id: &str, title: &str) -> Row {
        Row::new(Target::Conversation(ThreadRef { repo: "/repo".into(), id: id.into() }), title)
    }

    #[test]
    fn chats_are_found_by_their_text_between_titles_and_letters() {
        let index = Index::new(
            Tab::Conversations,
            vec![chat("a", "Mend a row kept in English"), chat("b", "Café notes"), chat("c", "Fix the marker")],
        );
        assert_eq!(index.chats()[1], ("b".to_owned(), "Café notes".to_owned()));
        let text = "A café with a marker.";
        let found = history::Hit {
            id: "b".into(),
            title_matches: std::iter::once(0..5).collect(),
            excerpt: history::Excerpt { text: text.into(), matches: vec![2..7, 15..21] },
        };
        let hits = index.search_chats("marke", vec![found], 10);
        assert_eq!(titles(&index, &hits), ["Fix the marker", "Café notes", "Mend a row kept in English"]);
        assert_eq!(hits[0].excerpt, None, "its title says it");
        assert_eq!(hits[1].excerpt.as_deref(), Some(text));
        assert_eq!(hits[1].title_marks, [0, 1, 2, 3]);
        assert_eq!(hits[1].detail_marks, [2, 3, 4, 5, 14, 15, 16, 17, 18, 19], "as characters, not bytes");
        // Nothing found by text: titles as before.
        assert_eq!(titles(&index, &index.search_chats("fxmk", Vec::new(), 10)), ["Fix the marker"]);
    }

    #[test]
    fn a_pull_requests_files_come_first() {
        let paths = ["src/Main.rs".to_owned(), "docs/remains.md".to_owned(), "gone.rs".to_owned()];
        let changed = Index::changed_files(PullRequestId(3), "PR-3", &paths);
        let all = Index::merge([&changed, &repo_files("demo", &["main.rs", "src/Main.rs", "domain/a.rs"])]);
        assert_eq!(titles(&all, &all.search("", 4)), ["Main.rs", "remains.md", "gone.rs", "main.rs"]);
        let hits = all.search("main", 10);
        assert_eq!(titles(&all, &hits)[..2], ["Main.rs", "remains.md"], "before a better match elsewhere");
        assert_eq!(repo_of(&all, &hits[0]), "PR-3");
        assert_eq!(hits[0].title_marks, vec![0, 1, 2, 3]);
        assert_eq!(
            all.row(hits[0].index).unwrap().target,
            Target::Changed { review: PullRequestId(3), path: "src/Main.rs".into() }
        );
        // Whatever the case, as its own filter; letters alone aren't enough to go first.
        assert_eq!(titles(&all, &all.search("SRC/main", 10)), ["Main.rs"]);
        assert_eq!(repo_of(&all, &all.search("mars", 10)[0]), "demo");
    }

    #[test]
    fn a_row_without_a_key_matches_its_title() {
        let rows = vec![Row::new(Target::Document(DocId(1)), "Release guide").detail("Guides")];
        let index = Index::new(Tab::Documents, rows);
        let hits = index.search("guide", 10);
        assert_eq!(hits[0].title_marks, vec![8, 9, 10, 11, 12]);
    }

    #[test]
    fn a_host_stays_with_its_row() {
        let rows = vec![Row::new(Target::Review(PullRequestId(3)), "Fix it").key("PR-3").host(Host::Github)];
        let index = Index::new(Tab::Reviews, rows);
        let hit = &index.search("fix", 10)[0];
        assert_eq!(index.row(hit.index).unwrap().host, Some(Host::Github));
    }

    #[test]
    fn a_file_carries_its_repo() {
        let entries = vec![entry("src/a.rs")];
        let rows = file_rows(&folder(), Some("demo"), &entries, &[]);
        assert_eq!(rows[0].repo.as_deref(), Some("demo"));
        assert_eq!(rows[0].detail, "src");
    }

    fn repo_files(repo: &str, paths: &[&str]) -> Index {
        let folder: Arc<Path> = Arc::from(Path::new("/").join(repo));
        let entries: Vec<Entry> = paths.iter().map(|path| entry(path)).collect();
        Index::new(Tab::Files, file_rows(&folder, Some(repo), &entries, &[]))
    }

    fn repo_of(index: &Index, hit: &Hit) -> String {
        index.row(hit.index).unwrap().repo.clone().unwrap()
    }

    #[test]
    fn repos_merge_in_order_and_rank_together() {
        let demo = repo_files("demo", &["README.md", "src/main.rs"]);
        let site = repo_files("site", &["README.md", "src/readme_more.rs"]);
        let all = Index::merge([&demo, &site]);
        let order: Vec<String> = all.search("", 10).iter().map(|hit| repo_of(&all, hit)).collect();
        assert_eq!(order, ["demo", "demo", "site", "site"]);
        let hits = all.search("README.md", 10);
        assert_eq!(repo_of(&all, &hits[0]), "demo");
        assert_eq!(repo_of(&all, &hits[1]), "site", "equal scores keep the repos' order");
        assert_eq!(hits[1].title_marks, vec![0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(all.row(3).unwrap().title, "readme_more.rs");
        assert!(all.row(4).is_none());
    }

    #[test]
    fn merged_results_stay_within_the_limit() {
        let paths: Vec<String> = (0..300).map(|n| format!("dir/file{n}.rs")).collect();
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        let all = Index::merge([&repo_files("a", &paths), &repo_files("b", &paths)]);
        assert_eq!(all.search("", LIMIT).len(), LIMIT);
        assert_eq!(all.search("file", LIMIT).len(), LIMIT);
    }

    #[test]
    fn a_line_found_is_a_row_with_its_place_and_marks() {
        let repos = [(folder(), "demo".to_owned()), (Arc::from(Path::new("/site")), "site".to_owned())];
        let found = |path: &str, line, text: &str, marks: &[usize]| Match {
            path: path.into(),
            line,
            text: text.into(),
            marks: marks.to_vec(),
        };
        let (index, hits) = found_rows(
            &repos,
            vec![(1, found("src/a.rs", 7, "\t\tlet a\t= 1;", &[6])), (0, found("b.md", 1, "a", &[0]))],
        );
        let rows: Vec<&Row> = hits.iter().map(|hit| index.row(hit.index).unwrap()).collect();
        assert_eq!((rows[0].title.as_str(), rows[0].detail.as_str()), ("let a = 1;", "src/a.rs:7"));
        assert_eq!(hits[0].title_marks, [4]);
        assert_eq!(rows[0].repo.as_deref(), Some("site"));
        let site: Arc<Path> = Arc::from(Path::new("/site"));
        assert_eq!(rows[0].target, Target::File { folder: site, path: "src/a.rs".into(), line: Some(7) });
        assert_eq!(rows[1].repo.as_deref(), Some("demo"), "in the order found");
    }

    #[test]
    fn a_long_line_is_cut_around_its_first_match() {
        let line = format!("  {}éa{}", "x".repeat(100), "y".repeat(500));
        let (text, marks) = excerpt(&line, &[102, 103, 400]);
        assert_eq!(text.chars().count(), LINE + 1);
        assert!(text.starts_with(&format!("…{}éay", "x".repeat(LEAD))), "{text}");
        assert_eq!(marks, [LEAD + 1, LEAD + 2], "marks cut off are left out");
        // Not worth cutting a little, and space that was searched for stays.
        assert_eq!(excerpt("    one two  ", &[8]), ("one two".to_owned(), vec![4]));
        assert_eq!(excerpt("    one", &[2, 3, 4]), ("  one".to_owned(), vec![0, 1, 2]));
    }

    #[test]
    fn repos_with_one_name_are_told_apart_by_their_parent() {
        let paths: Vec<PathBuf> = ["/a/demo", "/b/demo", "/c/site"].map(PathBuf::from).to_vec();
        assert_eq!(repo_labels(&paths), ["a/demo", "b/demo", "site"]);
    }

    #[test]
    fn tabs_wrap_around() {
        assert_eq!(Tab::Files.next(), Tab::Contents);
        assert_eq!(Tab::Contents.next(), Tab::Tickets);
        assert_eq!(Tab::Conversations.next(), Tab::Projects);
        assert_eq!(Tab::Settings.next(), Tab::Files);
        assert_eq!(Tab::Files.previous(), Tab::Settings);
        assert_eq!(Tab::Reviews.previous(), Tab::Documents);
    }
}
