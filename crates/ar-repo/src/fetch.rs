//! Fetching a remote's branches, as `git fetch` does and no further: only refs
//! under `refs/remotes/` move, and none is deleted. Tags, `HEAD`, the index,
//! the work tree and `FETCH_HEAD` stay as they are, and no hook runs. It uses
//! the user's own credentials and never asks for any. Git's own words, which
//! can hold an address with a password, don't leave this file: what went wrong
//! comes back in ours ([`reason`]).

use std::collections::{BTreeMap, HashMap};
use std::process::{Command, Output};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::git::Repo;

/// Whether a remote's branches can be fetched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tracking {
    /// They're followed under `refs/remotes/`.
    Branches,
    /// They'd be written over the local ones.
    Mirror,
    /// It's set to follow none.
    #[default]
    None,
}

/// Runs a command to its end within the caller's time limit, in a process group of its own.
pub type Run<'a> = dyn Fn(&mut Command) -> Result<Output> + 'a;

/// The refspecs each remote is set up with, by its name.
fn refspecs(repo: &Repo) -> BTreeMap<String, Vec<String>> {
    let output = repo.command().args(["config", "--null", "--get-regexp", r"^remote\..*\.fetch$"]).output();
    let mut remotes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Ok(output) = output else { return remotes };
    for entry in String::from_utf8_lossy(&output.stdout).split('\0') {
        let Some((key, spec)) = entry.split_once('\n') else { continue };
        let Some(name) = key.strip_prefix("remote.").and_then(|key| key.strip_suffix(".fetch")) else { continue };
        remotes.entry(name.to_owned()).or_default().push(spec.to_owned());
    }
    remotes
}

fn writes_to(spec: &str) -> Option<&str> {
    spec.split_once(':').map(|(_, to)| to).filter(|to| !to.is_empty())
}

/// Those of `specs` that write under `refs/remotes/` alone, with what they leave out.
fn tracking_only(specs: &[String]) -> Vec<&str> {
    let tracks = |spec: &str| writes_to(spec).is_some_and(|to| to.starts_with("refs/remotes/"));
    if !specs.iter().any(|spec| tracks(spec)) {
        return Vec::new();
    }
    specs.iter().map(String::as_str).filter(|spec| spec.starts_with('^') || tracks(spec)).collect()
}

/// How the branches of each remote with refspecs are followed.
pub(crate) fn tracking(repo: &Repo) -> BTreeMap<String, Tracking> {
    let of = |specs: Vec<String>| {
        if !tracking_only(&specs).is_empty() {
            Tracking::Branches
        } else if specs.iter().any(|spec| writes_to(spec).is_some()) {
            Tracking::Mirror
        } else {
            Tracking::None
        }
    };
    refspecs(repo).into_iter().map(|(name, specs)| (name, of(specs))).collect()
}

/// Whether a ref under `refs/remotes/` stands for one elsewhere, such as a local
/// branch, which a git that follows it would move.
fn leads_elsewhere(repo: &Repo) -> bool {
    let output = repo.command().args(["for-each-ref", "--format=%(symref)", "refs/remotes"]).output();
    output.is_ok_and(|output| {
        let targets = String::from_utf8_lossy(&output.stdout);
        targets.lines().any(|target| !target.is_empty() && !target.starts_with("refs/remotes/"))
    })
}

/// `ssh`, the command git would connect with, told not to ask for anything.
fn quiet_ssh(ssh: &str, variant: &str) -> String {
    let program = ssh.split_whitespace().next().unwrap_or_default().to_lowercase();
    let plink = variant.contains("plink") || (matches!(variant, "" | "auto") && program.contains("plink"));
    match variant {
        // It takes no options.
        "simple" => ssh.to_owned(),
        _ if plink => format!("{ssh} -batch"),
        _ => format!("{ssh} -o BatchMode=yes"),
    }
}

pub(crate) fn ssh_command(repo: &Repo) -> String {
    let set = |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
    let config = |key: &str| {
        let output = repo.command().args(["config", "--get", key]).output().ok()?;
        let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (output.status.success() && !value.is_empty()).then_some(value)
    };
    let quoted = |program: String| format!("'{}'", program.replace('\'', r"'\''"));
    let ssh = set("GIT_SSH_COMMAND").or_else(|| config("core.sshCommand")).or_else(|| set("GIT_SSH").map(quoted));
    let variant = set("GIT_SSH_VARIANT").or_else(|| config("ssh.variant")).unwrap_or_default();
    quiet_ssh(ssh.as_deref().unwrap_or("ssh"), &variant)
}

/// A git command that reaches a remote: with the user's own configuration, so their credentials,
/// but nothing that asks for any, and no hook.
pub(crate) fn online(repo: &Repo, ssh: &str) -> Command {
    let mut command = repo.command();
    command
        .args(["-c", "core.hooksPath=/dev/null"])
        // A hook can be set in the configuration too.
        .args(["-c", "hook.reference-transaction.enabled=false"])
        // It would keep refs of its own (`refs/bundles/`).
        .args(["-c", "fetch.bundleURI="])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_SSH_COMMAND", ssh)
        // In a partial clone, a fetch may need a missing object.
        .env_remove("GIT_NO_LAZY_FETCH")
        // Its answers are read.
        .env("LC_ALL", "C");
    command
}

/// Fetches the branches of `remote`. The answer has its branches here that are no longer
/// there, with their commits, if it could be asked; or why it failed, to show.
pub fn fetch(repo: &Repo, remote: &str, run: &Run<'_>) -> Result<Option<BTreeMap<String, String>>, String> {
    let specs = refspecs(repo).remove(remote).unwrap_or_default();
    let specs = tracking_only(&specs);
    if specs.is_empty() {
        return Err(format!("{remote} doesn't track branches"));
    }
    if leads_elsewhere(repo) {
        return Err(format!("A branch of {remote} here stands for a local one"));
    }
    let ssh = ssh_command(repo);
    let mut command = online(repo, &ssh);
    command
        .args(["fetch", "--quiet", "--no-tags", "--no-prune", "--no-prune-tags", "--no-write-fetch-head"])
        .args(["--no-recurse-submodules", "--no-auto-maintenance", "--refmap=", "--end-of-options", remote])
        .args(specs);
    let output = run(&mut command).map_err(|_| format!("Fetching {remote} took too long"))?;
    if !output.status.success() {
        return Err(reason(remote, "fetch", &String::from_utf8_lossy(&output.stderr)).text);
    }
    Ok(gone(repo, remote, &ssh, run))
}

/// The branches kept of `remote` that it no longer has, with the commits they're on.
fn gone(repo: &Repo, remote: &str, ssh: &str, run: &Run<'_>) -> Option<BTreeMap<String, String>> {
    let mut command = online(repo, ssh);
    command.args(["remote", "prune", "--dry-run", "--end-of-options", remote]);
    let output = run(&mut command).ok().filter(|output| output.status.success())?;
    let kept = repo
        .command()
        .args(["for-each-ref", "--format=%(refname:lstrip=2) %(objectname)", &format!("refs/remotes/{remote}/")])
        .output()
        .ok()?;
    let kept = String::from_utf8_lossy(&kept.stdout);
    let commits: HashMap<&str, &str> = kept.lines().filter_map(|line| line.split_once(' ')).collect();
    let listed = String::from_utf8_lossy(&output.stdout);
    let gone = listed.lines().filter_map(|line| {
        let name = line.split_once("[would prune] ")?.1.trim();
        let branch = name.strip_prefix(remote)?.strip_prefix('/')?;
        Some((branch.to_owned(), (*commits.get(name)?).to_owned()))
    });
    Some(gone.collect())
}

/// Why git couldn't do something with a remote, in words to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reason {
    pub(crate) text: String,
    /// It may work later as it is: the remote couldn't be reached.
    pub(crate) unreachable: bool,
}

/// Why git couldn't `verb` (`fetch`, say) `remote`, from what it wrote: the usual reasons in our
/// words, or its own last line where that can't hold an address.
pub(crate) fn reason(remote: &str, verb: &str, stderr: &str) -> Reason {
    let said = stderr.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|word| said.contains(word));
    let because = |text: String| Reason { text, unreachable: false };
    if any(&["git remote prune"]) {
        return because(format!("Branches no longer on {remote} are in the way: run git remote prune {remote}"));
    }
    if any(&["host key verification failed"]) {
        return because(format!("SSH doesn't trust the host key of {remote}"));
    }
    if any(&[
        "authentication failed",
        "could not read username",
        "could not read password",
        "permission denied (",
        "returned error: 401",
        "returned error: 403",
    ]) {
        return because(format!("Not signed in to {remote}"));
    }
    if any(&["repository not found", "' not found"]) {
        return because(format!("{remote} wasn't found, or you have no access to it"));
    }
    if any(&[
        "could not read from remote repository",
        "unable to access",
        "unable to connect",
        "does not appear to be a git repository",
        "early eof",
        "unexpected disconnect",
        "the remote end hung up",
    ]) {
        return Reason { text: format!("Couldn't reach {remote}"), unreachable: true };
    }
    let last = stderr.lines().rev().find_map(|line| line.strip_prefix("fatal: ").or(line.strip_prefix("error: ")));
    because(match last.and_then(showable) {
        Some(line) => format!("Couldn't {verb} {remote}: {line}"),
        None => format!("Couldn't {verb} {remote}"),
    })
}

/// `line` of git's, cut to a length to show; none when it could hold an address.
pub(crate) fn showable(line: &str) -> Option<String> {
    let line = line.trim();
    (!line.is_empty() && !line.contains("://") && !line.contains('@')).then(|| line.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::path::Path;

    use super::*;
    use crate::testing::{commit, git};

    fn run(command: &mut Command) -> Result<Output> {
        Ok(command.output()?)
    }

    /// `there/`, a repository with a branch, a tag and one about to go; and `here/`, a clone.
    fn cloned() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().unwrap();
        let there = dir.path().join("there");
        std::fs::create_dir(&there).unwrap();
        git(&there, &["init", "-q", "-b", "main"]);
        commit(&there, "Start");
        git(&there, &["branch", "old"]);
        git(dir.path(), &["clone", "-q", "there", "here"]);
        let here = Repo::discover(&dir.path().join("here")).unwrap();
        (dir, here)
    }

    fn refs(at: &Path) -> Vec<String> {
        let all = git(at, &["for-each-ref", "--format=%(refname) %(objectname) %(symref)"]);
        all.lines().map(str::to_owned).collect()
    }

    #[test]
    fn only_remote_tracking_refs_move_and_none_goes() {
        let (dir, here) = cloned();
        let there = dir.path().join("there");
        let root = here.root.clone();
        let hook = here.git_dir.join("hooks/reference-transaction");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\necho ran >> \"$(git rev-parse --git-dir)/ran\"\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        for (key, value) in [
            ("hook.told.event", "reference-transaction"),
            ("hook.told.command", "echo ran >> .git/ran"),
            ("fetch.prune", "true"),
            ("fetch.pruneTags", "true"),
            ("remote.origin.prune", "true"),
            ("remote.origin.tagOpt", "--tags"),
        ] {
            git(&root, &["config", key, value]);
        }
        git(&root, &["config", "--add", "remote.origin.fetch", "+refs/heads/*:refs/heads/*"]);
        git(&root, &["tag", "mine"]);
        std::fs::write(root.join("a.txt"), "staged").unwrap();
        git(&root, &["add", "a.txt"]);
        std::fs::write(here.git_dir.join("FETCH_HEAD"), "as it was").unwrap();
        let _ = std::fs::remove_file(here.git_dir.join("ran"));
        let read = |name: &str| std::fs::read(here.git_dir.join(name)).unwrap();
        let kept = || (read("HEAD"), read("index"), read("FETCH_HEAD"), read("logs/HEAD"));
        let (before, files) = (refs(&root), kept());

        let start = git(&there, &["rev-parse", "main"]);
        let next = commit(&there, "Next");
        git(&there, &["branch", "-D", "old"]);
        git(&there, &["tag", "theirs"]);
        let gone = fetch(&here, "origin", &run).unwrap().unwrap();
        assert_eq!(gone, BTreeMap::from([("old".to_owned(), start.clone())]));

        let after = refs(&root);
        let moved: Vec<_> = after.iter().filter(|line| !before.contains(line)).collect();
        assert_eq!(moved.len(), 2, "{moved:?}");
        assert!(moved.contains(&&format!("refs/remotes/origin/main {next} ")));
        // `origin/HEAD` names `origin/main`, so it reads as moved with it.
        assert!(moved.iter().all(|line| line.starts_with("refs/remotes/origin/")));
        let names = |refs: &[String]| -> Vec<String> {
            refs.iter().map(|line| line.split(' ').next().unwrap().to_owned()).collect()
        };
        assert_eq!(names(&after), names(&before));
        assert_eq!(kept(), files);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "staged");
        assert!(!here.git_dir.join("ran").exists(), "a hook ran");
    }

    #[test]
    fn a_mirror_and_a_ref_that_stands_for_a_local_branch_are_refused() {
        let (_dir, here) = cloned();
        let root = here.root.clone();
        git(&root, &["remote", "add", "--mirror=fetch", "copy", "../there"]);
        git(&root, &["config", "remote.bare.url", "../there"]);
        git(&root, &["config", "remote.bare.fetch", "refs/heads/main"]);
        let of = tracking(&here);
        assert_eq!((of["origin"], of["copy"], of["bare"]), (Tracking::Branches, Tracking::Mirror, Tracking::None));
        let before = refs(&root);
        let none = |_: &mut Command| -> Result<Output> { panic!("nothing is run") };
        assert!(fetch(&here, "copy", &none).is_err());
        assert!(fetch(&here, "bare", &none).is_err());
        assert_eq!(refs(&root), before);
        git(&root, &["symbolic-ref", "refs/remotes/origin/mine", "refs/heads/main"]);
        assert!(fetch(&here, "origin", &none).unwrap_err().contains("stands for a local one"));
    }

    /// A server that answers each request it hears with `answer`.
    fn serve(answer: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 4096]);
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        port
    }

    #[test]
    fn a_failure_says_why_without_the_address() {
        let (_dir, here) = cloned();
        let root = here.root.clone();
        // None of the user's own, which might know the address.
        git(&root, &["config", "credential.helper", ""]);
        git(&root, &["config", "http.proxy", ""]);
        let failure = |url: &str| {
            git(&root, &["config", "remote.origin.url", url]);
            fetch(&here, "origin", &run).unwrap_err()
        };
        let refusing = serve(
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(failure(&format!("http://ada:secret@127.0.0.1:{refusing}/a.git")), "Not signed in to origin");
        // Without a password it would ask for one.
        assert_eq!(failure(&format!("http://127.0.0.1:{refusing}/a.git")), "Not signed in to origin");
        assert_eq!(failure("http://ada:secret@127.0.0.1:1/a.git"), "Couldn't reach origin");
        assert_eq!(failure("../nowhere"), "Couldn't reach origin");
        let odd = failure("nothing://ada:secret@example.com/a");
        assert!(odd.contains("origin") && !odd.contains("secret"), "{odd}");
    }

    #[test]
    fn gits_words_are_shown_only_without_an_address() {
        for (said, shown) in [
            (
                "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                "Not signed in to origin",
            ),
            (
                "Host key verification failed.\nfatal: Could not read from remote repository.",
                "SSH doesn't trust the host key of origin",
            ),
            (
                "remote: Repository not found.\nfatal: repository 'https://x/y/' not found",
                "origin wasn't found, or you have no access to it",
            ),
            ("fatal: bad object 12ab", "Couldn't fetch origin: bad object 12ab"),
            ("fatal: odd 'https://ada:se cret@x/' thing", "Couldn't fetch origin"),
            ("fatal: odd ada@x:y thing", "Couldn't fetch origin"),
            (
                "error: some local refs could not be updated; try running\n 'git remote prune origin' to remove any old, conflicting branches",
                "Branches no longer on origin are in the way: run git remote prune origin",
            ),
        ] {
            assert_eq!(reason("origin", "fetch", said).text, shown);
        }
    }

    #[test]
    fn ssh_asks_for_nothing_in_the_users_own_command() {
        for (ssh, variant, quiet) in [
            ("ssh", "", "ssh -o BatchMode=yes"),
            ("ssh -i ~/.ssh/work", "", "ssh -i ~/.ssh/work -o BatchMode=yes"),
            ("'C:/PuTTY/plink.exe'", "", "'C:/PuTTY/plink.exe' -batch"),
            ("wrapper", "tortoiseplink", "wrapper -batch"),
            ("wrapper", "simple", "wrapper"),
        ] {
            assert_eq!(quiet_ssh(ssh, variant), quiet);
        }
        let (_dir, here) = cloned();
        git(&here.root, &["config", "core.sshCommand", "ssh -F none"]);
        assert!(ssh_command(&here).ends_with(" -o BatchMode=yes"));
    }
}
