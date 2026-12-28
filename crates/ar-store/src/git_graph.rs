//! A repo's commit graph, as Repos shows it. How far it was read is in
//! `hub.db` (a [`GitGraph`] per repo); its rows are pages of [`PAGE`] commits
//! in the cache of git content, named by the commits the graph starts from
//! (its tips), so a page never changes. The view asks for as much as it shows
//! ([`GraphAction::Ask`], a [`GraphRequest`]); the `git_graph` connector, apart
//! from the one pull requests wait on, reads what's missing ([`read`]) and
//! answers ([`GraphAction::Read`]).

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use ar_data::{Action, Actor, Entity, Error, Reader, Refused, Tx};
use ar_repo::git::Repo;
use ar_repo::graph::{self, GraphRow, Lanes};
use ar_repo::refs;

/// The connector's name.
pub const CONNECTOR: &str = "git_graph";

/// How many commits a page has.
pub const PAGE: usize = 500;

/// The most commits listed.
pub const LIMIT: usize = 100_000;

/// How far a repo's graph was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitGraph {
    pub root: PathBuf,
    /// Names the commits it starts from (`ar_repo::refs::Tips::hash`).
    pub tips: String,
    pub pages: usize,
    pub commits: usize,
    /// Whether there are older commits than these.
    pub more: bool,
    /// When it was read (Unix seconds).
    pub at: i64,
}

impl Entity for GitGraph {
    const KIND: &'static str = "git_graph";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

/// A graph to read, until the connector has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphRequest {
    pub root: PathBuf,
    /// The tips the view knows; the connector reads from those there are.
    pub tips: String,
    /// How many commits, newest first, the view wants.
    pub want: usize,
    /// A commit to read on to, however deep it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// When it was asked (Unix seconds).
    pub at: i64,
    /// Why the connector couldn't read it, when it couldn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

impl Entity for GraphRequest {
    const KIND: &'static str = "git_graph_request";
    fn id(&self) -> String {
        self.root.display().to_string()
    }
}

/// A page of the graph.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub rows: Vec<GraphRow>,
    /// The lanes open after its last row, for the next page to go on from.
    pub lanes: Lanes,
}

fn key(tips: &str, page: usize) -> Option<String> {
    let named = !tips.is_empty() && tips.bytes().all(|byte| byte.is_ascii_hexdigit());
    named.then(|| format!("graph1-{tips}-{page}"))
}

/// Page `page` of the graph from `tips`, if the cache `dir` has it.
pub fn page(dir: &Path, tips: &str, page: usize) -> Option<Page> {
    let bytes = std::fs::read(dir.join(key(tips, page)?)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Which row of `graph` commit `commit` is on, looking first in the pages closest to `near`.
pub fn locate(dir: &Path, graph: &GitGraph, commit: &str, near: usize) -> Option<usize> {
    let mut pages: Vec<usize> = (0..graph.pages).collect();
    pages.sort_by_key(|page| page.abs_diff(near));
    pages.into_iter().find_map(|index| {
        let at = page(dir, &graph.tips, index)?.rows.iter().position(|row| row.id == commit)?;
        Some(index * PAGE + at)
    })
}

/// Removes the pages of the graph from `tips`.
pub fn forget(dir: &Path, tips: &str) {
    let paths = (0..).map_while(|page| Some(dir.join(key(tips, page)?)));
    for path in paths {
        if std::fs::remove_file(path).is_err() {
            break;
        }
    }
}

/// The graph of `root`, if read.
pub fn graph(read: &Reader<'_>, root: &Path) -> Result<Option<GitGraph>, Error> {
    read.get::<GitGraph>(&root.display().to_string())
}

/// The request for it, while it waits or failed.
pub fn request(read: &Reader<'_>, root: &Path) -> Result<Option<GraphRequest>, Error> {
    read.get::<GraphRequest>(&root.display().to_string())
}

/// The requests waiting to be read.
pub fn requests(read: &Reader<'_>) -> Result<Vec<GraphRequest>, Error> {
    Ok(read.all::<GraphRequest>()?.into_iter().filter(|request| request.failed.is_none()).collect())
}

/// Reads what `request` wants into the cache `dir`, after the pages of `kept`
/// that are still there and still its graph's: the connector's alone.
/// `stopping` ends it early.
pub fn read(
    dir: &Path,
    request: &GraphRequest,
    kept: Option<&GitGraph>,
    at: i64,
    stopping: &dyn Fn() -> bool,
) -> Result<GitGraph> {
    let repo = Repo::discover(&request.root)?;
    let tips = refs::read_tips(&repo)?;
    let hash = tips.hash.clone();
    let mut graph = GitGraph { root: request.root.clone(), tips: hash.clone(), pages: 0, commits: 0, more: false, at };
    let mut lanes = Lanes::over(tips.head.as_deref());
    let mut found = request.until.is_none();
    if let Some(kept) = kept.filter(|kept| kept.tips == hash) {
        let there = |page: &usize| key(&hash, *page).is_some_and(|key| dir.join(key).is_file());
        let pages = (0..kept.pages).take_while(there).count();
        let last = pages.checked_sub(1).and_then(|last| page(dir, &hash, last));
        if pages == kept.pages && !kept.more {
            return Ok(GitGraph { at, ..kept.clone() });
        }
        if let Some(last) = last {
            graph = GitGraph { pages, commits: pages * PAGE, more: true, ..graph };
            lanes = last.lanes;
            found = found || request.until.as_ref().is_some_and(|until| locate(dir, &graph, until, pages).is_some());
        }
    }
    let deep_enough = |graph: &GitGraph, found: bool| {
        graph.commits >= LIMIT || (found && graph.commits >= request.want && graph.pages > 0)
    };
    if deep_enough(&graph, found) {
        return Ok(graph);
    }
    let mut full = Page::default();
    let mut failed = None;
    let skip = graph.commits;
    graph.more = false;
    let keep = |graph: &mut GitGraph, page: &mut Page| -> Result<()> {
        let page = std::mem::take(page);
        if let Some(key) = key(&graph.tips, graph.pages) {
            crate::git_content::write(dir, &key, &serde_json::to_vec(&page)?)?;
        }
        graph.pages += 1;
        graph.commits += page.rows.len();
        Ok(())
    };
    graph::read(&repo, &tips, skip, &mut lanes, |row, lanes| {
        if stopping() {
            failed = Some(anyhow::anyhow!("The app is quitting"));
            return ControlFlow::Break(());
        }
        // A commit after a full page: there's more, wanted or not.
        if full.rows.len() == PAGE {
            if let Err(err) = keep(&mut graph, &mut full) {
                failed = Some(err);
                return ControlFlow::Break(());
            }
            if deep_enough(&graph, found) {
                graph.more = true;
                return ControlFlow::Break(());
            }
        }
        found = found || request.until.as_ref() == Some(&row.id);
        full.rows.push(row);
        if full.rows.len() == PAGE {
            full.lanes = lanes.clone();
        }
        ControlFlow::Continue(())
    })?;
    if let Some(err) = failed {
        bail!(err);
    }
    if !full.rows.is_empty() {
        keep(&mut graph, &mut full)?;
    }
    Ok(graph)
}

/// The changes to the graphs.
#[derive(Debug, Clone)]
pub enum GraphAction {
    /// Asks the connector for the graph of `root` from `tips`, `want` commits deep and on to `until`.
    Ask { root: PathBuf, tips: String, want: usize, until: Option<String> },
    /// What the connector read for `request`, or why it couldn't.
    Read { request: GraphRequest, result: Result<GitGraph, String> },
}

impl Action for GraphAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Ask { .. } => "git.ask_graph",
            Self::Read { .. } => "git.read_graph",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let stored = |err: Error| Refused::Invalid(err.to_string());
        match self {
            Self::Ask { root, tips, want, until } => {
                if !matches!(tx.actor(), Actor::Operator | Actor::App) {
                    return Err(Refused::NotAllowed("Only the app asks for a graph".into()));
                }
                let mut asked = GraphRequest {
                    root: root.clone(),
                    tips: tips.clone(),
                    want: *want,
                    until: until.clone(),
                    at: tx.now(),
                    failed: None,
                };
                // What waits already for the same graph is asked for too.
                let waiting = request(&tx.read(), root).map_err(stored)?;
                if let Some(waiting) = waiting.filter(|waiting| waiting.failed.is_none() && waiting.tips == *tips) {
                    asked.want = asked.want.max(waiting.want);
                    asked.until = asked.until.or(waiting.until);
                }
                tx.put(&asked);
            }
            Self::Read { request: answered, result } => {
                if !matches!(tx.actor(), Actor::Connector { name } if name == CONNECTOR) {
                    return Err(Refused::NotAllowed("Only the git connector says what it read".into()));
                }
                let kept = graph(&tx.read(), &answered.root).map_err(stored)?;
                let waiting = request(&tx.read(), &answered.root).map_err(stored)?;
                match result {
                    Ok(graph) => {
                        if !kept.is_some_and(|kept| GitGraph { at: graph.at, ..kept } == *graph) {
                            tx.put(graph);
                        }
                        // Asked for more while it read: it reads again.
                        if waiting.as_ref() == Some(answered) {
                            tx.delete::<GraphRequest>(&answered.id());
                        }
                    }
                    Err(failed) => {
                        if waiting.as_ref() == Some(answered) {
                            tx.put(&GraphRequest { failed: Some(failed.clone()), ..answered.clone() });
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    use ar_data::Hub;

    use super::*;

    /// A repository of `count` commits, every tenth a merge, made in one go.
    fn long(count: usize) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            command.arg("-C").arg(dir.path()).args(args);
            command
        };
        assert!(git(&["init", "-q", "-b", "main"]).status().unwrap().success());
        let mut stream = String::new();
        for n in 1..=count {
            let subject = format!("Commit {n}");
            let time = 1_700_000_000 + n;
            write!(
                stream,
                "commit refs/heads/main\nmark :{n}\ncommitter Test <t@example.com> {time} +0000\ndata {}\n{subject}\n",
                subject.len()
            )
            .unwrap();
            if n > 1 {
                writeln!(stream, "from :{}", n - 1).unwrap();
            }
            if n > 10 && n % 10 == 0 {
                writeln!(stream, "merge :{}", n - 5).unwrap();
            }
            stream.push('\n');
        }
        let mut import = git(&["fast-import", "--quiet"]).stdin(Stdio::piped()).spawn().unwrap();
        import.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
        assert!(import.wait().unwrap().success());
        dir
    }

    fn asked(root: &Path, want: usize, until: Option<&str>) -> GraphRequest {
        let until = until.map(str::to_owned);
        GraphRequest { root: root.into(), tips: "ab".into(), want, until, at: 1, failed: None }
    }

    #[test]
    fn a_long_history_is_read_only_as_deep_as_asked() {
        let repo = long(30_000);
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path();
        let files = || std::fs::read_dir(dir).unwrap().count();
        let read_it = |request: &GraphRequest, kept: Option<&GitGraph>| read(dir, request, kept, 1, &|| false).unwrap();

        let first = read_it(&asked(repo.path(), 1, None), None);
        assert_eq!((first.pages, first.commits, first.more, files()), (1, PAGE, true, 1));
        let top = page(dir, &first.tips, 0).unwrap();
        assert_eq!(top.rows[0].subject, "Commit 30000");
        // Two more pages after it, the first left as it is.
        let written = || std::fs::metadata(dir.join(key(&first.tips, 0).unwrap())).unwrap().modified().unwrap();
        let before = written();
        let deeper = read_it(&asked(repo.path(), PAGE * 2 + 1, None), Some(&first));
        assert_eq!((deeper.pages, files(), written()), (3, 3, before));
        // Read page by page, it's laid out as in one go.
        let elsewhere = tempfile::tempdir().unwrap();
        read(elsewhere.path(), &asked(repo.path(), PAGE * 3, None), None, 1, &|| false).unwrap();
        for index in 0..3 {
            assert_eq!(page(dir, &first.tips, index), page(elsewhere.path(), &first.tips, index));
        }
        // On to a commit far down, and no further.
        let output = Command::new("git").arg("-C").arg(repo.path()).args(["rev-parse", "main~4999"]).output().unwrap();
        let old = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        let until = read_it(&asked(repo.path(), 1, Some(&old)), Some(&deeper));
        let row = locate(dir, &until, &old, 0).unwrap();
        assert_eq!((until.pages, row / PAGE), (files(), until.pages - 1));
        // It's there already: nothing's read.
        assert_eq!(read_it(&asked(repo.path(), 1, Some(&old)), Some(&until)).commits, until.commits);
        // A page lost is read again, with those after it.
        std::fs::remove_file(dir.join(key(&first.tips, 1).unwrap())).unwrap();
        let mended = read_it(&asked(repo.path(), PAGE * 2, None), Some(&until));
        assert_eq!((mended.pages, page(dir, &first.tips, 1)), (2, page(elsewhere.path(), &first.tips, 1)));
        // All of it.
        let all = read_it(&asked(repo.path(), LIMIT, None), Some(&mended));
        assert_eq!((all.pages, all.commits, all.more), (60, 30_000, false));

        // Nothing moved: nothing is written.
        let hub = Hub::in_memory().unwrap();
        let connector = Actor::Connector { name: CONNECTOR.into() };
        let answer = |graph: GitGraph| GraphAction::Read { request: asked(repo.path(), 1, None), result: Ok(graph) };
        assert_eq!(hub.apply(&connector, &answer(all.clone())).unwrap().changes.changes.len(), 1);
        assert_eq!(hub.apply(&connector, &answer(GitGraph { at: 9, ..all })).unwrap().changes.changes.len(), 0);
        forget(dir, &first.tips);
        assert_eq!(files(), 0);
    }

    #[test]
    fn an_empty_repo_has_an_empty_graph() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Command::new("git").arg("-C").arg(dir.path()).args(["init", "-q"]).status().unwrap().success());
        let graph = read(dir.path(), &asked(dir.path(), PAGE, None), None, 1, &|| false).unwrap();
        assert_eq!((graph.pages, graph.commits, graph.more), (0, 0, false));
    }

    #[test]
    fn a_request_waits_until_what_it_asks_is_answered() {
        let hub = Hub::in_memory().unwrap();
        let root = PathBuf::from("/work/demo");
        let connector = Actor::Connector { name: CONNECTOR.into() };
        let ask = |tips: &str, want, until: Option<&str>| GraphAction::Ask {
            root: root.clone(),
            tips: tips.into(),
            want,
            until: until.map(str::to_owned),
        };
        let waiting = || hub.read(requests).unwrap();
        let graph = GitGraph { root: root.clone(), tips: "ab".into(), pages: 1, commits: 500, more: true, at: 1 };
        assert!(hub.apply(&connector, &ask("ab", 500, None)).is_err());
        hub.apply(&Actor::App, &ask("ab", 500, None)).unwrap();
        let first = waiting().remove(0);
        // Asked deeper as it reads: the answer to the first leaves the second waiting.
        hub.apply(&Actor::App, &ask("ab", 100, Some("c"))).unwrap();
        let second = waiting().remove(0);
        assert_eq!((second.want, second.until.as_deref()), (500, Some("c")));
        let answer = GraphAction::Read { request: first, result: Ok(graph.clone()) };
        assert!(hub.apply(&Actor::App, &answer).is_err());
        hub.apply(&connector, &answer).unwrap();
        assert_eq!(waiting(), std::slice::from_ref(&second));
        hub.apply(&connector, &GraphAction::Read { request: second, result: Ok(graph) }).unwrap();
        assert_eq!(waiting(), []);
        // Another graph starts afresh, and a failure stays with its request.
        hub.apply(&Actor::App, &ask("cd", 1, None)).unwrap();
        let third = waiting().remove(0);
        assert_eq!((third.want, third.until.clone()), (1, None));
        hub.apply(&connector, &GraphAction::Read { request: third, result: Err("gone".into()) }).unwrap();
        assert_eq!(waiting(), []);
        assert_eq!(hub.read(|read| request(read, &root)).unwrap().unwrap().failed.as_deref(), Some("gone"));
    }
}
