//! Pushing one commit as one branch to `origin`, for a pull request about to be made there: the only push
//! Agent Hub ever makes. It goes only to the repository it's meant for, never over what's already on the
//! branch there, and brings no tag, submodule or other branch along; no hook runs. It uses the user's own
//! credentials and never asks for any. What went wrong comes back in our words, as a fetch's does.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::diff;
use crate::fetch::{Run, online, reason, showable, ssh_command};
use crate::git::{DIFF_ARGS, Repo};

const ORIGIN: &str = "origin";

/// What to push, and what it was compared with where it's shown.
#[derive(Debug, Clone, Copy)]
pub struct Ask<'a> {
    pub branch: &'a str,
    /// The commit to push, whatever the branch is at by now.
    pub commit: &'a str,
    /// The branch it's to be merged into.
    pub base: &'a str,
    /// Where the work left that branch, as it was shown.
    pub merge_base: &'a str,
    /// The ref that keeps the base's tip, when it has to be fetched.
    pub keep_base: &'a str,
}

/// Why nothing was pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    /// It couldn't be asked: worth trying again as it is.
    Unreachable(String),
    Refused(String),
}

/// Lines of one side of a file: `len` of them from `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub start: u32,
    pub len: u32,
}

impl Span {
    pub fn has(self, line: u32) -> bool {
        line >= self.start && line - self.start < self.len
    }
}

/// The lines of a file a diff shows together: a host takes comments on those alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub old: Span,
    pub new: Span,
}

/// The hunks of each file that changed, by its path; none for one without lines, such as an image.
pub type Hunks = BTreeMap<String, Vec<Hunk>>;

/// Pushes `ask.commit` as `ask.branch` to `origin`, if every address of it is `ours`, and gives the
/// hunks a pull request of it shows there.
pub fn push(repo: &Repo, ask: &Ask<'_>, ours: &dyn Fn(&str) -> bool, run: &Run<'_>) -> Result<Hunks, Failed> {
    let refused = |why: String| Err(Failed::Refused(why));
    let urls = config(repo, "remote.origin.url");
    if urls.len() != 1 || !urls.iter().chain(&config(repo, "remote.origin.pushurl")).all(|url| ours(url)) {
        return refused("origin isn't only this repository on GitHub".into());
    }
    let ssh = ssh_command(repo);
    let base_ref = format!("refs/heads/{}", ask.base);

    let mut command = online(repo, &ssh);
    command.args(["ls-remote", "--refs", "--end-of-options", ORIGIN, &base_ref]);
    let output = run(&mut command).map_err(|_| too_long("Asking"))?;
    if !output.status.success() {
        return Err(failed("reach", &output.stderr));
    }
    let listed = String::from_utf8_lossy(&output.stdout).into_owned();
    // A pattern matches the end of other names too.
    let tip = listed.lines().filter_map(|line| line.split_once('\t')).find(|(_, name)| *name == base_ref);
    let Some((tip, _)) = tip else {
        return refused(format!("{} isn't on origin: push it first", ask.base));
    };
    if repo.resolve(&format!("{tip}^{{commit}}")).is_err() {
        let mut command = online(repo, &ssh);
        command
            .args(["fetch", "--quiet", "--no-tags", "--no-prune", "--no-prune-tags", "--no-write-fetch-head"])
            .args(["--no-recurse-submodules", "--no-auto-maintenance", "--refmap=", "--end-of-options", ORIGIN])
            .arg(format!("+{tip}:{}", ask.keep_base));
        let output = run(&mut command).map_err(|_| too_long("Fetching from"))?;
        if !output.status.success() {
            return Err(failed("fetch", &output.stderr));
        }
    }
    // Commits only the local base has would be published with the work, as part of it.
    if !repo.is_ancestor(ask.merge_base, tip) {
        return refused(format!("{0} has commits that aren't on origin: push {0} first", ask.base));
    }
    let from = repo.merge_base(tip, ask.commit).map_err(|_| cannot_compare())?;
    if from == ask.commit {
        return refused(format!("{} on origin already has these commits", ask.base));
    }
    let hunks = hunks(repo, &from, ask.commit).ok_or_else(cannot_compare)?;

    let mut command = online(repo, &ssh);
    command
        .args(["-c", "remote.origin.mirror=false"])
        .args(["push", "--porcelain", "--no-verify", "--no-force", "--no-follow-tags", "--no-signed"])
        .args(["--recurse-submodules=no", "--end-of-options", ORIGIN])
        .arg(format!("{}:refs/heads/{}", ask.commit, ask.branch));
    let output = run(&mut command).map_err(|_| too_long("Pushing to"))?;
    if output.status.success() {
        return Ok(hunks);
    }
    let (said, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if stderr.contains("GH008") || stderr.contains("Git LFS objects") {
        return refused(format!("{} has Git LFS files: push it yourself, then publish again", ask.branch));
    }
    match said.lines().find(|line| line.starts_with('!')) {
        Some(line) if line.contains("[remote rejected]") => {
            let why = line.rsplit_once(" (").and_then(|(_, why)| showable(why.trim_end().trim_end_matches(')')));
            refused(format!("origin refused {}{}", ask.branch, why.map_or_default(|why| format!(": {why}"))))
        }
        Some(line) if line.contains("[rejected]") => refused(format!("origin has other commits on {}", ask.branch)),
        _ => Err(failed("push to", &output.stderr)),
    }
}

fn config(repo: &Repo, key: &str) -> Vec<String> {
    let output = repo.command().args(["config", "--null", "--get-all", key]).output();
    let Ok(output) = output else { return Vec::new() };
    String::from_utf8_lossy(&output.stdout).split_terminator('\0').map(str::to_owned).collect()
}

fn too_long(doing: &str) -> Failed {
    Failed::Unreachable(format!("{doing} origin took too long"))
}

fn cannot_compare() -> Failed {
    Failed::Refused("Couldn't compare the work with origin".into())
}

fn failed(verb: &str, stderr: &[u8]) -> Failed {
    let reason = reason(ORIGIN, verb, &String::from_utf8_lossy(stderr));
    if reason.unreachable { Failed::Unreachable(reason.text) } else { Failed::Refused(reason.text) }
}

/// The hunks of the changes from `base` to `head`, with the 3 lines around them GitHub shows, whatever
/// the user's own diffs are set to.
fn hunks(repo: &Repo, base: &str, head: &str) -> Option<Hunks> {
    let output = repo
        .command()
        .args(DIFF_ARGS)
        .args(["--unified=3", "--inter-hunk-context=0", "--diff-algorithm=default", "--indent-heuristic"])
        .args([base, head])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let files = diff::parse(&String::from_utf8_lossy(&output.stdout));
    let hunks = |file: &diff::FileDiff| {
        let ranges = file.hunks.iter().map(diff::Hunk::ranges);
        let span = |(start, len)| Span { start, len };
        ranges.map(|(old, new)| Hunk { old: span(old), new: span(new) }).collect()
    };
    Some(files.iter().map(|file| (file.path().to_owned(), hunks(file))).collect())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    use super::*;
    use crate::testing::{commit, git};

    const URL: &str = "https://github.com/o/demo.git";

    fn run(command: &mut Command) -> anyhow::Result<Output> {
        Ok(command.env("GIT_ALLOW_PROTOCOL", "file").output()?)
    }

    fn ours(url: &str) -> bool {
        url == URL || url == "git@github.com:o/demo.git"
    }

    /// A bare repository with `main`, and one here with `work`, a commit ahead of it. The one here
    /// reaches the other by the address it has on GitHub.
    struct World {
        _dir: tempfile::TempDir,
        there: PathBuf,
        here: Repo,
        base: String,
        head: String,
    }

    impl World {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let (there, here) = (dir.path().join("there.git"), dir.path().join("here"));
            std::fs::create_dir(&here).unwrap();
            git(&here, &["init", "-q", "-b", "main"]);
            let lines = |last: &str| "line\n".repeat(39) + last;
            std::fs::write(here.join("long.txt"), lines("end\n")).unwrap();
            git(&here, &["add", "."]);
            let base = commit(&here, "Start");
            git(dir.path(), &["clone", "-q", "--bare", "here", "there.git"]);
            git(&here, &["remote", "add", "origin", URL]);
            git(&here, &["config", &format!("url.{}.insteadOf", there.display()), URL]);
            git(&here, &["checkout", "-qb", "work"]);
            std::fs::write(here.join("long.txt"), lines("the end\n")).unwrap();
            git(&here, &["add", "."]);
            let head = commit(&here, "Work");
            let here = Repo::discover(&here).unwrap();
            Self { _dir: dir, there, here, base, head }
        }

        fn push(&self) -> Result<Hunks, Failed> {
            self.push_from(&self.base, &self.head)
        }

        fn push_from(&self, merge_base: &str, commit: &str) -> Result<Hunks, Failed> {
            let keep_base = "refs/agent-hub/reviews/r1/base";
            push(&self.here, &Ask { branch: "work", commit, base: "main", merge_base, keep_base }, &ours, &run)
        }

        fn there(&self) -> Vec<String> {
            refs(&self.there)
        }
    }

    fn refs(at: &Path) -> Vec<String> {
        git(at, &["for-each-ref", "--format=%(refname) %(objectname)"]).lines().map(str::to_owned).collect()
    }

    #[track_caller]
    fn refusal(pushed: Result<Hunks, Failed>) -> String {
        match pushed {
            Err(Failed::Refused(why)) => why,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_the_branch_goes_as_the_commit_asked_for_and_again_changes_nothing() {
        let world = World::new();
        let root = &world.here.root;
        // All that git could be set up to bring along.
        git(root, &["tag", "-am", "Mine", "mine"]);
        git(root, &["branch", "other"]);
        for (key, value) in
            [("push.followTags", "true"), ("push.default", "matching"), ("remote.origin.mirror", "true")]
        {
            git(root, &["config", key, value]);
        }
        git(root, &["config", "--add", "remote.origin.push", "refs/heads/*:refs/heads/*"]);
        let hook = world.here.git_dir.join("hooks/pre-push");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // The branch has moved on since.
        commit(root, "Later");
        let before = refs(root);
        world.push().unwrap();
        let there = [format!("refs/heads/main {}", world.base), format!("refs/heads/work {}", world.head)];
        assert_eq!(world.there(), there);
        world.push().unwrap();
        assert_eq!(world.there(), there);
        let mine = |refs: Vec<String>| -> Vec<String> {
            refs.into_iter().filter(|name| !name.starts_with("refs/remotes/")).collect()
        };
        assert_eq!(mine(refs(root)), mine(before));
    }

    #[test]
    fn a_branch_with_other_commits_there_is_never_forced() {
        let world = World::new();
        let root = &world.here.root;
        git(root, &["checkout", "-q", "--detach", "main"]);
        let other = commit(root, "Someone else's");
        git(root, &["push", "-q", "origin", &format!("{other}:refs/heads/work")]);
        git(root, &["config", "remote.origin.push", "+refs/heads/work:refs/heads/work"]);
        assert_eq!(refusal(world.push()), "origin has other commits on work");
        assert!(world.there().contains(&format!("refs/heads/work {other}")));
    }

    #[test]
    fn a_base_that_isnt_there_or_has_commits_only_here_is_refused_before_anything_goes() {
        let world = World::new();
        let root = &world.here.root;
        git(root, &["checkout", "-q", "main"]);
        let unpushed = commit(root, "Not pushed");
        git(root, &["checkout", "-qb", "on-top"]);
        let head = commit(root, "On top");
        let before = world.there();
        let why = refusal(world.push_from(&unpushed, &head));
        assert_eq!(why, "main has commits that aren't on origin: push main first");
        assert_eq!(refusal(world.push_from(&world.base, &world.base)), "main on origin already has these commits");
        assert_eq!(world.there(), before);
        // `x/refs/heads/main` ends as it does.
        git(&world.there, &["update-ref", "refs/heads/x/refs/heads/main", &world.base]);
        git(&world.there, &["update-ref", "-d", "refs/heads/main"]);
        assert_eq!(refusal(world.push()), "main isn't on origin: push it first");
    }

    #[test]
    fn a_base_that_moved_on_there_is_fetched_apart_and_the_work_goes() {
        let world = World::new();
        let other = world.there.with_file_name("other");
        git(world.there.parent().unwrap(), &["clone", "-q", "there.git", "other"]);
        let moved = commit(&other, "Theirs");
        git(&other, &["push", "-q", "origin", "main"]);
        world.push().unwrap();
        assert_eq!(world.here.resolve("refs/agent-hub/reviews/r1/base").unwrap(), moved);
        assert_eq!(world.here.resolve("refs/heads/main").unwrap(), world.base);
        assert!(world.there().contains(&format!("refs/heads/work {}", world.head)));
    }

    #[test]
    fn it_goes_only_to_the_repository_its_meant_for() {
        let world = World::new();
        let root = &world.here.root;
        let before = world.there();
        let elsewhere = "origin isn't only this repository on GitHub";
        git(root, &["config", "remote.origin.pushurl", "https://example.com/o/demo.git"]);
        assert_eq!(refusal(world.push()), elsewhere);
        git(root, &["config", "--unset", "remote.origin.pushurl"]);
        git(root, &["config", "--add", "remote.origin.url", "../backup.git"]);
        assert_eq!(refusal(world.push()), elsewhere);
        assert_eq!(world.there(), before);
        git(root, &["config", "--replace-all", "remote.origin.url", URL]);
        git(root, &["config", "remote.origin.pushurl", URL]);
        world.push().unwrap();
        git(root, &["remote", "remove", "origin"]);
        assert_eq!(refusal(world.push()), elsewhere);
    }

    #[test]
    fn an_unreachable_remote_is_told_apart_and_a_refusal_there_says_why() {
        let world = World::new();
        let hook = world.there.join("hooks/update");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            assert_eq!(refusal(world.push()), "origin refused work: hook declined");
        }
        std::fs::remove_dir_all(&world.there).unwrap();
        assert_eq!(world.push(), Err(Failed::Unreachable("Couldn't reach origin".into())));
        let slow = |_: &mut Command| -> anyhow::Result<Output> { anyhow::bail!("Timed out") };
        let ask = Ask { branch: "work", commit: &world.head, base: "main", merge_base: &world.base, keep_base: "" };
        assert!(matches!(push(&world.here, &ask, &ours, &slow), Err(Failed::Unreachable(_))));
    }

    #[test]
    fn the_hunks_are_those_a_host_shows_whatever_diffs_are_set_to_here() {
        let world = World::new();
        git(&world.here.root, &["config", "diff.context", "20"]);
        git(&world.here.root, &["config", "diff.interHunkContext", "20"]);
        let hunks = world.push().unwrap();
        // Line 40 changed: 37 to 39 are around it.
        let [hunk] = hunks["long.txt"][..] else { panic!("{hunks:?}") };
        assert_eq!(hunk.new, Span { start: 37, len: 4 });
        assert!(hunk.new.has(37) && hunk.new.has(40) && !hunk.new.has(36) && !hunk.new.has(41));
        assert_eq!(hunks.keys().collect::<Vec<_>>(), ["a.txt", "long.txt"]);
        assert!(!Span { start: 0, len: 0 }.has(0), "an empty side has no line");
    }
}
