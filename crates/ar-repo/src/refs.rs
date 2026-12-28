//! Where a repository's history can be entered: its local branches and how
//! each stands to its upstream, its remotes and their branches, its tags,
//! worktrees and stashes, and `HEAD`. Read with a few quick commands, all of
//! them reads. Refs outside branches, remotes and tags (the app's own, other
//! tools') are left out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::fetch::{self, Tracking};
use crate::git::Repo;
use crate::hash::Fnv64;
use crate::worktree;

/// The most branches, branches of a remote, or tags listed; the rest are counted.
pub const MOST: usize = 5000;

/// What `HEAD` is at: a branch, a commit, or both (on a branch with a commit).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    /// The branch checked out; none when detached.
    pub branch: Option<String>,
    /// None before the first commit.
    pub commit: Option<String>,
}

/// How a branch stands to the one it follows, as last fetched.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Upstream {
    #[default]
    None,
    /// It follows a branch that's no longer there.
    Gone { name: String },
    Tracking {
        /// Such as `origin/main`.
        name: String,
        ahead: usize,
        behind: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    pub name: String,
    pub commit: String,
    /// When its commit was made (Unix seconds).
    pub time: i64,
    pub upstream: Upstream,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBranch {
    /// Without the remote's name.
    pub name: String,
    pub commit: String,
    pub time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub name: String,
    /// Without a user name or password; none for a remote no longer set up, whose branches are still here.
    pub url: Option<String>,
    pub branches: Vec<RemoteBranch>,
    /// How many branches aren't listed.
    pub more: usize,
    /// Whether they can be fetched.
    #[serde(default)]
    pub tracking: Tracking,
    /// When git last fetched them all here, as `FETCH_HEAD` says (Unix seconds); the app's own
    /// fetches don't write it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<i64>,
}

impl Remote {
    pub fn new(name: &str, url: Option<String>) -> Self {
        let name = name.to_owned();
        Self { name, url, branches: Vec::new(), more: 0, tracking: Tracking::None, fetched_at: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub name: String,
    /// The commit it's on, an annotated tag's too.
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub folder: PathBuf,
    /// None when detached.
    pub branch: Option<String>,
    /// None before its first commit.
    pub commit: Option<String>,
    /// The main checkout, rather than a linked worktree.
    pub main: bool,
    /// In one of the folders the agents make theirs in.
    pub agent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stash {
    /// Such as `stash@{0}`.
    pub name: String,
    pub commit: String,
    /// The commit it was made on.
    pub parent: String,
    pub subject: String,
    pub time: i64,
}

/// A repository's refs, each list at most [`MOST`] long.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refs {
    pub head: Head,
    /// Names the graph these refs give: see [`Tips::hash`].
    pub tips: String,
    /// By name.
    pub branches: Vec<Branch>,
    pub more_branches: usize,
    pub remotes: Vec<Remote>,
    /// Newest first.
    pub tags: Vec<Tag>,
    pub more_tags: usize,
    /// The main checkout first.
    pub worktrees: Vec<Worktree>,
    /// Newest first.
    pub stashes: Vec<Stash>,
}

/// The commits a repository's graph starts from: those of every branch, remote
/// branch, tag, worktree and `HEAD`, and those the stashes were made on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tips {
    pub commits: BTreeSet<String>,
    /// The commit checked out, which the graph's first lane leads to.
    pub head: Option<String>,
    /// The same for the same commits and `HEAD` (and the same history cut off
    /// by a shallow clone), so it names their graph.
    pub hash: String,
}

/// A branch, remote branch or tag as `for-each-ref` says.
struct Raw {
    /// Its full name, `refs/heads/main`.
    name: String,
    commit: String,
    time: i64,
    upstream: String,
    track: String,
}

const FORMAT: &str = "--format=%(refname)%00%(objecttype)%00%(objectname)%00%(*objecttype)%00%(*objectname)%00\
                      %(creatordate:unix)%00%(symref)%00%(upstream)%00%(upstream:track,nobracket)";
/// Without how far each branch is from its upstream, which walks the history.
const PLAIN_FORMAT: &str = "--format=%(refname)%00%(objecttype)%00%(objectname)%00%(*objecttype)%00%(*objectname)%00\
                            %(creatordate:unix)%00%(symref)%00%00";

fn raw_refs(repo: &Repo, format: &str) -> Result<Vec<Raw>> {
    let output = repo
        .command()
        .args(["for-each-ref", format, "refs/heads", "refs/remotes", "refs/tags"])
        .output()
        .context("Could not run git")?;
    if !output.status.success() {
        bail!("git for-each-ref failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).lines().filter_map(raw_ref).collect())
}

fn raw_ref(line: &str) -> Option<Raw> {
    let mut fields = line.split('\0');
    let mut next = || fields.next();
    let (name, kind, id, peeled_kind, peeled) = (next()?, next()?, next()?, next()?, next()?);
    let (time, symref, upstream, track) = (next()?, next()?, next()?, next()?);
    // `origin/HEAD` names another branch.
    if !symref.is_empty() {
        return None;
    }
    let commit = match (kind, peeled_kind) {
        ("commit", _) => id,
        (_, "commit") => peeled,
        // A tag on a tree or a file is in no history.
        _ => return None,
    };
    Some(Raw {
        name: name.to_owned(),
        commit: commit.to_owned(),
        time: time.parse().unwrap_or_default(),
        upstream: upstream.to_owned(),
        track: track.to_owned(),
    })
}

/// A full ref's name as people write it: `main`, `origin/main`.
fn short(name: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "refs/tags/"]
        .into_iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
}

fn upstream(name: &str, track: &str) -> Upstream {
    if name.is_empty() {
        return Upstream::None;
    }
    let name = short(name).to_owned();
    if track == "gone" {
        return Upstream::Gone { name };
    }
    let count = |word: &str| {
        track.split(", ").find_map(|part| part.strip_prefix(word)?.trim().parse().ok()).unwrap_or_default()
    };
    Upstream::Tracking { name, ahead: count("ahead "), behind: count("behind ") }
}

/// `url` without the user name and password it may hold. `git@host:path` stays:
/// its user is part of the address, and it can't hold a password.
pub fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_owned() };
    let (authority, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    format!("{scheme}://{host}{path}")
}

/// The remotes set up, by name, with their addresses.
fn remote_urls(repo: &Repo) -> BTreeMap<String, Option<String>> {
    let Ok(output) = repo.command().args(["remote", "-v"]).output() else { return BTreeMap::new() };
    let mut remotes = BTreeMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let (name, rest) = line.split_once('\t').unwrap_or((line, ""));
        let url = remotes.entry(name.to_owned()).or_insert(None);
        if let Some((fetch, _)) = rest.split_once(" (fetch)").filter(|(fetch, _)| url.is_none() && !fetch.is_empty()) {
            *url = Some(without_credentials(fetch));
        }
    }
    remotes
}

/// `url` as `FETCH_HEAD` has it: with no user, and without the `.git` at its end.
fn plain_address(url: &str) -> String {
    let url = without_credentials(url);
    let host = match url.split_once('@') {
        Some((user, rest)) if !url.contains("://") && !user.contains('/') && rest.contains(':') => rest,
        _ => &url,
    };
    let host = host.trim_end_matches('/');
    host.strip_suffix(".git").unwrap_or(host).trim_end_matches('/').to_owned()
}

/// When git last fetched into `repo` (Unix seconds), and where each branch it got came from.
fn fetch_head(repo: &Repo) -> Option<(i64, Vec<String>)> {
    let path = repo.git_dir.join("FETCH_HEAD");
    let written = std::fs::metadata(&path).ok()?.modified().ok()?;
    let at = written.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let text = String::from_utf8_lossy(&std::fs::read(&path).ok()?).into_owned();
    let from = text.lines().filter_map(|line| {
        let (_, url) = line.rsplit('\t').next()?.strip_prefix("branch '")?.split_once("' of ")?;
        Some(plain_address(url))
    });
    Some((i64::try_from(at).ok()?, from.collect()))
}

/// Keeps the [`MOST`] newest of `items`, in their order: how many went.
fn cap<T>(items: &mut Vec<T>, time: impl Fn(&T) -> i64) -> usize {
    let more = items.len().saturating_sub(MOST);
    if more > 0 {
        let mut times: Vec<i64> = items.iter().map(&time).collect();
        times.sort_unstable();
        let oldest = times[more];
        items.retain(|item| time(item) >= oldest);
        // Several as old as the oldest kept.
        items.truncate(MOST);
    }
    more
}

fn stashes(repo: &Repo) -> Vec<Stash> {
    let output = repo
        .command()
        .args(["log", "-g", "-z", "--no-show-signature", "--encoding=UTF-8", "--format=%H%x1f%P%x1f%ct%x1f%gs"])
        .args(["refs/stash", "--"])
        .output();
    // Without a stash there's no such ref.
    let Some(output) = output.ok().filter(|output| output.status.success()) else { return Vec::new() };
    let text = String::from_utf8_lossy(&output.stdout);
    let entries = text.split('\0').filter(|entry| !entry.is_empty()).enumerate();
    entries
        .filter_map(|(index, entry)| {
            let mut fields = entry.splitn(4, '\u{1f}');
            let (commit, parents, time, subject) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
            Some(Stash {
                name: format!("stash@{{{index}}}"),
                commit: commit.to_owned(),
                parent: parents.split(' ').next().filter(|parent| !parent.is_empty())?.to_owned(),
                subject: subject.to_owned(),
                time: time.parse().unwrap_or_default(),
            })
        })
        .collect()
}

fn worktrees(repo: &Repo) -> Vec<Worktree> {
    let listed = worktree::all_worktrees(&repo.root);
    let main = listed.first().map_or_default(|main| main.folder.clone());
    let worktree = |(index, listed): (usize, worktree::Listed)| Worktree {
        main: index == 0,
        agent: index > 0 && worktree::is_agents(&main, &listed.folder),
        folder: listed.folder,
        branch: listed.branch,
        commit: listed.head,
    };
    listed.into_iter().enumerate().map(worktree).collect()
}

fn tips(repo: &Repo, refs: &[Raw], head: Option<&str>, worktrees: &[Worktree], stashes: &[Stash]) -> Tips {
    let commits: BTreeSet<String> = refs
        .iter()
        .map(|raw| raw.commit.as_str())
        .chain(head)
        .chain(worktrees.iter().filter_map(|worktree| worktree.commit.as_deref()))
        .chain(stashes.iter().map(|stash| stash.parent.as_str()))
        .map(str::to_owned)
        .collect();
    let mut hasher = Fnv64::new();
    for commit in &commits {
        hasher.write(commit.as_bytes());
    }
    hasher.write(b"head");
    hasher.write(head.unwrap_or_default().as_bytes());
    // Deepening a shallow clone gives the same commits more history.
    let shallow = repo.command().args(["rev-parse", "--path-format=absolute", "--git-path", "shallow"]).output();
    if let Ok(output) = shallow
        && let Ok(cut) = std::fs::read(String::from_utf8_lossy(&output.stdout).trim_end_matches('\n'))
    {
        hasher.write(b"shallow");
        hasher.write(&cut);
    }
    Tips { commits, head: head.map(str::to_owned), hash: hasher.hex() }
}

/// The commits the graph of `repo` starts from now.
pub fn read_tips(repo: &Repo) -> Result<Tips> {
    let refs = raw_refs(repo, PLAIN_FORMAT)?;
    Ok(tips(repo, &refs, repo.head().as_deref(), &worktrees(repo), &stashes(repo)))
}

/// The refs of `repo` now.
pub fn read(repo: &Repo) -> Result<Refs> {
    let raw = raw_refs(repo, FORMAT)?;
    let head = Head { branch: repo.branch(), commit: repo.head() };
    let (worktrees, stashes) = (worktrees(repo), stashes(repo));
    let tips = tips(repo, &raw, head.commit.as_deref(), &worktrees, &stashes).hash;

    let mut remotes: BTreeMap<String, Remote> =
        remote_urls(repo).into_iter().map(|(name, url)| (name.clone(), Remote::new(&name, url))).collect();
    let (mut branches, mut tags) = (Vec::new(), Vec::new());
    for Raw { name, commit, time, upstream: follows, track } in raw {
        if let Some(name) = name.strip_prefix("refs/heads/") {
            branches.push(Branch { name: name.to_owned(), commit, time, upstream: upstream(&follows, &track) });
        } else if let Some(name) = name.strip_prefix("refs/tags/") {
            tags.push((time, Tag { name: name.to_owned(), commit }));
        } else if let Some(name) = name.strip_prefix("refs/remotes/") {
            // A remote's own name can have slashes.
            let known = remotes.keys().filter(|remote| name.strip_prefix(*remote).is_some_and(|r| r.starts_with('/')));
            let remote = known.max_by_key(|remote| remote.len()).cloned();
            let Some(remote) = remote.or_else(|| Some(name.split_once('/')?.0.to_owned())) else { continue };
            let branch = name[remote.len() + 1..].to_owned();
            let remote = remotes.entry(remote.clone()).or_insert_with(|| Remote::new(&remote, None));
            remote.branches.push(RemoteBranch { name: branch, commit, time });
        }
    }
    for (name, tracking) in fetch::tracking(repo) {
        if let Some(remote) = remotes.get_mut(&name) {
            remote.tracking = tracking;
        }
    }
    if let Some((at, from)) = fetch_head(repo) {
        for remote in remotes.values_mut() {
            let Some(url) = remote.url.as_deref().map(plain_address) else { continue };
            // One branch of several, as `git fetch origin main` gets, isn't all of them.
            let listed = from.iter().filter(|from| **from == url).count();
            if listed > 1 || (listed == 1 && remote.branches.len() <= 1) {
                remote.fetched_at = Some(at);
            }
        }
    }
    let more_branches = cap(&mut branches, |branch| branch.time);
    for remote in remotes.values_mut() {
        remote.more = cap(&mut remote.branches, |branch| branch.time);
    }
    tags.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    let more_tags = tags.len().saturating_sub(MOST);
    tags.truncate(MOST);
    Ok(Refs {
        head,
        tips,
        branches,
        more_branches,
        remotes: remotes.into_values().collect(),
        tags: tags.into_iter().map(|(_, tag)| tag).collect(),
        more_tags,
        worktrees,
        stashes,
    })
}

/// The refs of the repository containing `path`.
pub fn read_at(path: &Path) -> Result<Refs> {
    read(&Repo::discover(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{commit, git};

    fn repo() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        let repo = Repo::discover(dir.path()).unwrap();
        (dir, repo)
    }

    fn follows(refs: &Refs, branch: &str) -> Upstream {
        refs.branches.iter().find(|found| found.name == branch).unwrap().upstream.clone()
    }

    #[test]
    fn a_branch_is_ahead_behind_both_gone_or_follows_none() {
        let (dir, repo) = repo();
        let root = dir.path();
        let start = commit(root, "Start");
        commit(root, "Next");
        for (remote, at) in [("main", "HEAD"), ("old", "HEAD"), ("feature/x", &start)] {
            git(root, &["update-ref", &format!("refs/remotes/origin/{remote}"), at]);
        }
        git(root, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
        git(root, &["remote", "add", "origin", "https://ada:secret@example.com/demo.git"]);
        for (branch, at, upstream) in [
            ("ahead", "main", "feature/x"),
            ("behind", &start, "main"),
            ("both", &start, "main"),
            ("old", "main", "old"),
        ] {
            git(root, &["branch", "-q", "--no-track", branch, at]);
            git(root, &["branch", "-q", &format!("--set-upstream-to=origin/{upstream}"), branch]);
        }
        git(root, &["checkout", "-q", "both"]);
        commit(root, "Of its own");
        git(root, &["update-ref", "-d", "refs/remotes/origin/old"]);

        let refs = read(&repo).unwrap();
        let tracking = |name: &str, ahead, behind| Upstream::Tracking { name: name.into(), ahead, behind };
        assert_eq!(follows(&refs, "main"), Upstream::None);
        assert_eq!(follows(&refs, "ahead"), tracking("origin/feature/x", 1, 0));
        assert_eq!(follows(&refs, "behind"), tracking("origin/main", 0, 1));
        assert_eq!(follows(&refs, "both"), tracking("origin/main", 1, 1));
        assert_eq!(follows(&refs, "old"), Upstream::Gone { name: "origin/old".into() });
        assert_eq!(refs.head.branch.as_deref(), Some("both"));

        // The remote's branches, without what `origin/HEAD` repeats or the address's secret.
        let [origin] = refs.remotes.as_slice() else { panic!("{:?}", refs.remotes) };
        assert_eq!(origin.url.as_deref(), Some("https://example.com/demo.git"));
        let names: Vec<_> = origin.branches.iter().map(|branch| branch.name.as_str()).collect();
        assert_eq!(names, ["feature/x", "main"]);
        assert!(!serde_json::to_string(&refs).unwrap().contains("secret"));
    }

    #[test]
    fn an_empty_repo_has_a_branch_and_no_commit() {
        let (_dir, repo) = repo();
        let refs = read(&repo).unwrap();
        assert_eq!(refs.head, Head { branch: Some("main".into()), commit: None });
        assert!(refs.branches.is_empty() && refs.tags.is_empty() && refs.stashes.is_empty());
        assert_eq!(refs.worktrees.len(), 1);
        assert_eq!(refs.worktrees[0].commit, None);
        assert!(read_tips(&repo).unwrap().commits.is_empty());
    }

    #[test]
    fn detached_heads_tags_worktrees_and_stashes_are_tips() {
        let (dir, repo) = repo();
        let root = dir.path();
        let start = commit(root, "Start");
        let tagged = commit(root, "Tagged");
        git(root, &["tag", "-a", "v1", "-m", "One"]);
        git(root, &["tag", "tree", "HEAD^{tree}"]);
        git(root, &["update-ref", "refs/agent-hub/keep", &start]);
        std::fs::write(root.join("a.txt"), "changed").unwrap();
        git(root, &["stash", "push", "-q", "-m", "For later"]);
        let agents = root.join(".agent-hub/worktrees/fix");
        git(root, &["worktree", "add", "-q", "--detach", agents.to_str().unwrap(), &start]);
        git(&agents, &["commit", "-q", "--allow-empty", "-m", "In a worktree"]);
        git(root, &["checkout", "-q", "--detach"]);
        let detached = commit(root, "On no branch");

        let refs = read(&repo).unwrap();
        assert_eq!(refs.head, Head { branch: None, commit: Some(detached.clone()) });
        // The annotated tag's commit, and nothing for the one on a tree.
        assert_eq!(refs.tags, [Tag { name: "v1".into(), commit: tagged.clone() }]);
        let [stash] = refs.stashes.as_slice() else { panic!("{:?}", refs.stashes) };
        assert_eq!((stash.name.as_str(), stash.parent.as_str()), ("stash@{0}", tagged.as_str()));
        assert_eq!(stash.subject, "On main: For later");
        let [main, linked] = refs.worktrees.as_slice() else { panic!("{:?}", refs.worktrees) };
        assert!(main.main && !main.agent && linked.agent && !linked.main);
        let tips = read_tips(&repo).unwrap();
        assert_eq!(tips.hash, refs.tips);
        // `main` and `v1`, `HEAD`, and the worktree's; not what an app's own ref keeps.
        assert_eq!(tips.commits, BTreeSet::from([tagged, detached, linked.commit.clone().unwrap()]));
        // Nothing moved: the same name. A new commit: another.
        assert_eq!(read(&repo).unwrap(), refs);
        commit(root, "Later");
        assert_ne!(read(&repo).unwrap().tips, refs.tips);
    }

    #[test]
    fn only_an_addresses_credentials_go() {
        for (url, shown) in [
            ("https://ada:pw@example.com:8443/a/b.git", "https://example.com:8443/a/b.git"),
            ("https://token@example.com", "https://example.com"),
            ("ssh://git@example.com/a@b", "ssh://example.com/a@b"),
            ("git@example.com:a/b.git", "git@example.com:a/b.git"),
            ("/srv/git/demo", "/srv/git/demo"),
        ] {
            assert_eq!(without_credentials(url), shown);
        }
    }

    #[test]
    fn a_fetch_in_a_terminal_counts_when_it_got_every_branch() {
        let (there, _) = repo();
        commit(there.path(), "Start");
        git(there.path(), &["branch", "other"]);
        let (dir, repo) = repo();
        let root = dir.path();
        let url = format!("{}/", there.path().display());
        git(root, &["remote", "add", "origin", &url]);
        git(root, &["remote", "add", "elsewhere", "git@example.com:a/b.git"]);
        let fetched = |remote: &str| {
            let refs = read(&repo).unwrap();
            refs.remotes.iter().find(|found| found.name == remote).unwrap().fetched_at
        };
        assert_eq!(fetched("origin"), None);
        git(root, &["fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*"]);
        assert!(fetched("origin").is_some());
        assert_eq!(fetched("elsewhere"), None);
        // One of the two, then the only one.
        git(root, &["fetch", "-q", "origin", "main"]);
        assert_eq!(fetched("origin"), None);
        git(root, &["update-ref", "-d", "refs/remotes/origin/other"]);
        assert!(fetched("origin").is_some());
        assert!(read(&repo).unwrap().remotes.iter().all(|remote| remote.tracking == Tracking::Branches));

        for (url, plain) in [
            ("https://ada:pw@example.com/a/b.git", "https://example.com/a/b"),
            ("git@example.com:a/b.git", "example.com:a/b"),
            ("/srv/git/a@b/", "/srv/git/a@b"),
        ] {
            assert_eq!(plain_address(url), plain);
        }
    }

    #[test]
    fn a_long_list_keeps_the_newest() {
        let mut times: Vec<i64> = (0..i64::try_from(MOST).unwrap() + 3).rev().collect();
        assert_eq!(cap(&mut times, |time| *time), 3);
        assert_eq!((times.len(), times.last()), (MOST, Some(&3)));
        assert_eq!(cap(&mut times, |time| *time), 0);
    }
}
