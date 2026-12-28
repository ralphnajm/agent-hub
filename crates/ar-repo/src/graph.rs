//! A repository's commits as a graph: every one its branches, remotes, tags
//! and worktrees reach, newest first, each on a lane with the lines through
//! its row. The lanes are laid out commit by commit ([`Lanes`]), so a page
//! goes on from where the one before it ended.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::ops::ControlFlow;
use std::process::{Child, Stdio};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::git::Repo;
use crate::refs::Tips;

/// A line through a commit's row; the numbers are lanes, from the left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    /// From the row above to the one below, past the commit.
    Pass(usize),
    /// From the row above to the commit, one of whose children is up there.
    In(usize),
    /// From the commit to the row below, towards a parent.
    Out(usize),
}

impl Edge {
    pub fn lane(self) -> usize {
        match self {
            Self::Pass(lane) | Self::In(lane) | Self::Out(lane) => lane,
        }
    }
}

/// A commit's row of the graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphRow {
    pub id: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// When it was committed (Unix seconds), which is what the rows are ordered by.
    pub time: i64,
    pub subject: String,
    pub lane: usize,
    pub edges: Vec<Edge>,
    /// Whether it's `HEAD` or above it: the first lane is then the way from
    /// the uncommitted changes, over the graph, to `HEAD`, and no edge has it.
    #[serde(default)]
    pub to_head: bool,
}

impl GraphRow {
    pub fn short_id(&self) -> &str {
        self.id.get(..7).unwrap_or(&self.id)
    }

    /// How many lanes the row reaches.
    pub fn width(&self) -> usize {
        self.edges.iter().map(|edge| edge.lane()).fold(self.lane, usize::max) + 1
    }
}

/// The lanes open below the last row laid out: the commit each leads to, or
/// none for one that's free. A lane stays where it is until its commit comes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lanes {
    open: Vec<Option<String>>,
    /// Whether the first still leads to `HEAD` from the uncommitted changes.
    to_head: bool,
}

impl Lanes {
    /// Those over the first row: the first is kept for the way to `head`.
    pub fn over(head: Option<&str>) -> Self {
        Self { open: head.map_or_default(|head| vec![Some(head.to_owned())]), to_head: head.is_some() }
    }

    /// The first free lane, made if there's none.
    fn free(&mut self) -> usize {
        self.open.iter().position(Option::is_none).unwrap_or_else(|| {
            self.open.push(None);
            self.open.len() - 1
        })
    }

    /// Lays out the next commit: its lane, and the lines through its row.
    pub fn place(&mut self, id: &str, parents: &[String]) -> (usize, Vec<Edge>) {
        let leads_here = |lane: &Option<String>| lane.as_deref() == Some(id);
        let mut edges = Vec::new();
        for (index, lane) in self.open.iter().enumerate().skip(usize::from(self.to_head)) {
            match lane {
                Some(_) if leads_here(lane) => edges.push(Edge::In(index)),
                Some(_) => edges.push(Edge::Pass(index)),
                None => {}
            }
        }
        let own = self.open.iter().position(leads_here).unwrap_or_else(|| self.free());
        for lane in self.open.iter_mut().filter(|lane| leads_here(lane)) {
            *lane = None;
        }
        if own == 0 {
            self.to_head = false;
        }
        // Its first parent goes on in its lane; the others join the lane that leads to them
        // already, or open one.
        for (index, parent) in parents.iter().enumerate() {
            let lane = if index == 0 {
                own
            } else {
                let open = self.open.iter().enumerate().skip(usize::from(self.to_head));
                let open = open.filter(|(_, lane)| lane.as_ref() == Some(parent)).map(|(lane, _)| lane).next();
                open.unwrap_or_else(|| self.free())
            };
            self.open[lane] = Some(parent.clone());
            if !edges.contains(&Edge::Out(lane)) {
                edges.push(Edge::Out(lane));
            }
        }
        while self.open.last().is_some_and(Option::is_none) {
            self.open.pop();
        }
        (own, edges)
    }
}

const FORMAT: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%s";

/// Reads the commits `tips` reach, newest first, after the first `skip`,
/// laying them out from `lanes` on and handing each to `each` until it breaks.
pub fn read(
    repo: &Repo,
    tips: &Tips,
    skip: usize,
    lanes: &mut Lanes,
    mut each: impl FnMut(GraphRow, &Lanes) -> ControlFlow<()>,
) -> Result<()> {
    // With no commit given, git would take `HEAD`.
    if tips.commits.is_empty() {
        return Ok(());
    }
    let (mut child, sent) = log(repo, tips, &["log", "--date-order", &format!("--skip={skip}"), FORMAT])?;
    let mut output = BufReader::new(child.stdout.take().context("git has no output")?);
    let mut record = Vec::new();
    loop {
        record.clear();
        if output.read_until(0, &mut record)? == 0 {
            break;
        }
        if record.last() == Some(&0) {
            record.pop();
        }
        let Some(mut row) = parse(&record) else { continue };
        row.to_head = lanes.to_head;
        (row.lane, row.edges) = lanes.place(&row.id, &row.parents);
        if each(row, lanes).is_break() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
    }
    ended(child, sent)
}

/// Starts `args`, a `git log`, on the commits `tips` reach, there being some: its records end with a
/// NUL. Also says whether git took the tips, for [`ended`].
pub(crate) fn log(repo: &Repo, tips: &Tips, args: &[&str]) -> Result<(Child, std::io::Result<()>)> {
    let mut child = repo
        .command()
        .args(args)
        .args(["-z", "--no-show-signature", "--encoding=UTF-8", "--ignore-missing", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not run git")?;
    // Git reads every tip before it writes anything.
    let input = tips.commits.iter().fold(String::new(), |input, commit| input + commit + "\n");
    let sent = child.stdin.take().map_or(Ok(()), |mut stdin| stdin.write_all(input.as_bytes()));
    Ok((child, sent))
}

/// Waits for a [`log`] read to its end: why it failed, if it did.
pub(crate) fn ended(mut child: Child, sent: std::io::Result<()>) -> Result<()> {
    let mut said = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut said);
    }
    if !child.wait()?.success() {
        bail!("git log failed: {}", said.trim());
    }
    sent.context("Could not tell git what to list")
}

/// A commit as [`FORMAT`] prints it, not laid out yet.
fn parse(record: &[u8]) -> Option<GraphRow> {
    let text = String::from_utf8_lossy(record);
    let mut fields = text.splitn(6, '\u{1f}');
    let mut next = || fields.next();
    let (id, parents, author, email, time, subject) = (next()?, next()?, next()?, next()?, next()?, next()?);
    Some(GraphRow {
        id: id.to_owned(),
        parents: parents.split(' ').filter(|parent| !parent.is_empty()).map(str::to_owned).collect(),
        author: author.to_owned(),
        email: email.to_owned(),
        time: time.parse().unwrap_or_default(),
        subject: subject.to_owned(),
        lane: 0,
        edges: Vec::new(),
        to_head: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refs::read_tips;
    use crate::testing::{commit, git};

    /// The lane and lines of each commit, given as `id: parents`.
    fn laid_out(commits: &[(&str, &[&str])]) -> Vec<(usize, Vec<Edge>)> {
        let mut lanes = Lanes::default();
        let parents = |of: &[&str]| of.iter().map(|&parent| parent.to_owned()).collect::<Vec<_>>();
        let rows = commits.iter().map(|(id, of)| lanes.place(id, &parents(of))).collect();
        assert_eq!(lanes, Lanes::default(), "every lane ends with its commit");
        rows
    }

    #[test]
    fn a_merge_opens_a_lane_that_ends_where_the_branches_meet() {
        use Edge::{In, Out, Pass};
        let rows = laid_out(&[("m", &["a", "b"]), ("b", &["root"]), ("a", &["root"]), ("root", &[])]);
        assert_eq!(
            rows,
            [
                (0, vec![Out(0), Out(1)]),
                (1, vec![Pass(0), In(1), Out(1)]),
                (0, vec![In(0), Pass(1), Out(0)]),
                (0, vec![In(0), In(1)]),
            ]
        );
    }

    #[test]
    fn an_octopus_merge_opens_a_lane_for_each_other_parent() {
        use Edge::{In, Out, Pass};
        // `c` was on a lane already, from another branch.
        let rows = laid_out(&[("x", &["c"]), ("m", &["a", "b", "c"]), ("c", &["a"]), ("b", &["a"]), ("a", &[])]);
        assert_eq!(rows[1], (1, vec![Pass(0), Out(1), Out(2), Out(0)]));
        assert_eq!(rows[2], (0, vec![In(0), Pass(1), Pass(2), Out(0)]));
        assert_eq!(rows[4], (0, vec![In(0), In(1), In(2)]));
    }

    #[test]
    fn a_lane_let_go_is_used_again_by_the_next_root() {
        use Edge::{In, Out, Pass};
        let rows = laid_out(&[("a", &["b"]), ("x", &[]), ("y", &["z"]), ("b", &[]), ("z", &[])]);
        assert_eq!(rows[1], (1, vec![Pass(0)]));
        assert_eq!(rows[2], (1, vec![Pass(0), Out(1)]));
        assert_eq!(rows[4], (1, vec![In(1)]));
    }

    #[test]
    fn the_first_lane_leads_to_head_past_what_is_newer() {
        use Edge::{In, Out, Pass};
        // `new` is on another branch, on top of `head`, and `side` parts from it.
        let mut lanes = Lanes::over(Some("head"));
        let mut row = |id: &str, parents: &[&str]| {
            let to_head = lanes.to_head;
            let (lane, edges) = lanes.place(id, &parents.iter().map(|&parent| parent.to_owned()).collect::<Vec<_>>());
            (to_head, lane, edges)
        };
        assert_eq!(row("new", &["head"]), (true, 1, vec![Out(1)]));
        assert_eq!(row("side", &["root", "head"]), (true, 2, vec![Pass(1), Out(2), Out(1)]));
        assert_eq!(row("head", &["root"]), (true, 0, vec![In(1), Pass(2), Out(0)]));
        assert_eq!(row("root", &[]), (false, 0, vec![In(0), In(2)]));
        assert_eq!(lanes, Lanes::default());
        assert_eq!(Lanes::over(None), Lanes::default());
    }

    fn all(repo: &Repo) -> Vec<GraphRow> {
        let mut rows = Vec::new();
        let tips = read_tips(repo).unwrap();
        read(repo, &tips, 0, &mut Lanes::over(tips.head.as_deref()), |row, _| {
            rows.push(row);
            ControlFlow::Continue(())
        })
        .unwrap();
        rows
    }

    #[test]
    fn every_branchs_commits_are_listed_merges_and_empty_ones_too() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        let repo = Repo::discover(root).unwrap();
        assert_eq!(all(&repo), []);
        commit(root, "Start");
        git(root, &["checkout", "-q", "-b", "side"]);
        commit(root, "Aside");
        git(root, &["checkout", "-q", "main"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "Nothing changed"]);
        git(root, &["merge", "-q", "--no-ff", "-m", "Merge side", "side"]);
        git(root, &["checkout", "-q", "-b", "other", "HEAD~1"]);
        commit(root, "On another branch");
        git(root, &["config", "log.showSignature", "true"]);

        let rows = all(&repo);
        let mut subjects: Vec<_> = rows.iter().map(|row| row.subject.as_str()).collect();
        assert_eq!(subjects.last(), Some(&"Start"));
        subjects.sort_unstable();
        assert_eq!(subjects, ["Aside", "Merge side", "Nothing changed", "On another branch", "Start"]);
        assert_eq!(rows.iter().find(|row| row.subject == "Merge side").unwrap().parents.len(), 2);
        assert_eq!((rows[0].author.as_str(), rows[0].email.as_str()), ("Test", "test@example.com"));

        // Read in two parts, the second going on from the first's lanes: the same.
        for cut in 1..rows.len() {
            let mut parts = Vec::new();
            let tips = read_tips(&repo).unwrap();
            let mut lanes = Lanes::over(tips.head.as_deref());
            read(&repo, &tips, 0, &mut lanes, |row, _| {
                parts.push(row);
                if parts.len() == cut { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
            })
            .unwrap();
            read(&repo, &tips, cut, &mut lanes, |row, _| {
                parts.push(row);
                ControlFlow::Continue(())
            })
            .unwrap();
            assert_eq!(parts, rows, "cut after {cut}");
        }
    }
}
