//! Whose code a folder or pull request has, and where it runs as the repo's app.
//!
//! Someone else's code runs only once the user agreed to that very commit ([`AgreedCode`]), so a new commit asks again.
//! Whose it is comes from its source ([`whose`]): whose pull request on GitHub it is and the repository its commits are
//! in, and who wrote and committed what the repo's main branch doesn't have yet ([`ar_repo::makers`]). When that doesn't
//! say, it's asked about too. A commit's author is only what the commit says, so it never makes someone else's pull
//! request the user's.
//!
//! The views show the question ([`State::asks`]) and the processes connector holds to it, whatever they said: just before
//! anything runs, the command to run first included, it reads who made what's in the folder and refuses what wasn't
//! agreed to ([`check`]). Only the operator agrees ([`RunApp`]), never an agent, a bot or the app itself.
//!
//! A pull request runs in the folder of the agent that did its work while that has its branch. Otherwise it's checked
//! out in a folder made for it ([`WorkCopy`]), which goes once it's merged or closed ([`over`]).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use ar_data::{Action, Actor as DataActor, Entity, Error, Reader, Refused, Tx};
use ar_repo::files::FileChange;
use ar_repo::makers::{Maker, Makers};
use ar_repo::start;
use ar_store::apps::{self, AppAction, AppCommand, AppFolder, RepoApp};
use ar_store::git_data::GitState;
use ar_store::processes::{self, CopyOf, Process};
use ar_store::thread_data::StoredThread;

use crate::connection::connection;
use crate::data::{invalid, review};
use crate::git_authors::GitAuthor;
use crate::model::{Actor, OPERATOR, Party};
use crate::people::{Person, address, matching::noreply};
use crate::pull_request::{PullRequest, PullRequestHost, PullRequestId};
use crate::pull_request_git::{self, PullRequestGit};
use crate::remote::Host;

/// The connector that removes the folders made to run pull requests in.
const SWEEP: &str = ar_store::worktree_sweep::CONNECTOR;

/// What [`State`] is read from.
pub const KINDS: &[&str] = &[
    RepoApp::KIND,
    Process::KIND,
    AgreedCode::KIND,
    GitState::KIND,
    PullRequest::KIND,
    PullRequestGit::KIND,
    StoredThread::KIND,
    Person::KIND,
    GitAuthor::KIND,
];

/// Whose code it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whose {
    /// The user's own, or their agents'.
    Yours,
    Theirs(Theirs),
    /// Nothing says.
    Unclear,
}

/// Someone else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Theirs {
    /// Whose pull request it is.
    Party(Party),
    /// Whoever a commit names.
    Maker(Maker),
}

/// Someone else's code the user agreed to run: one commit, not what comes after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgreedCode {
    pub commit: String,
    /// When (Unix seconds).
    pub at: i64,
}

impl Entity for AgreedCode {
    const KIND: &'static str = "agreed_code";
    fn id(&self) -> String {
        self.commit.clone()
    }
}

/// The addresses and accounts that are the user's.
struct Own {
    person: Person,
    /// Their logins on GitHub, in lower case.
    logins: BTreeSet<String>,
}

impl Own {
    fn read(read: &Reader<'_>) -> Result<Self, Error> {
        let person = read.get::<Person>(OPERATOR)?.unwrap_or_else(Person::operator);
        let viewer = connection(read, Host::Github)?.and_then(|connection| connection.viewer?.login);
        let accounts = person.accounts.get(&Host::Github).into_iter().flatten();
        let logins = accounts.filter_map(|account| account.login.clone()).chain(viewer);
        Ok(Self { logins: logins.map(|login| login.to_ascii_lowercase()).collect(), person })
    }

    fn has_login(&self, login: &str) -> bool {
        self.logins.contains(&login.to_ascii_lowercase())
    }

    /// Whether commits with `email` are theirs: they commit with it here (`own`), or it's of their account.
    fn has_email(&self, read: &Reader<'_>, email: &str, own: Option<&str>) -> Result<bool, Error> {
        let Some(email) = address(email) else { return Ok(false) };
        if own.and_then(address).as_ref() == Some(&email) || self.person.has_email(&email) {
            return Ok(true);
        }
        if noreply(&email).is_some_and(|(login, _)| self.has_login(login)) {
            return Ok(true);
        }
        let known = read.get::<GitAuthor>(&email)?.and_then(|author| author.github);
        Ok(known.is_some_and(|github| self.has_login(&github.login)))
    }
}

/// Whose code the work `makers` made is, of pull request `of` if it's one's.
pub fn whose(read: &Reader<'_>, makers: &Makers, of: Option<&PullRequest>) -> Result<Whose, Error> {
    let own = Own::read(read)?;
    // Someone else's pull request on GitHub at this very commit says so, wherever that's checked out.
    let head = &makers.commit;
    let hosted = read.filter::<PullRequest>("json_extract(body, '$.request.snapshot.head') = ?2", &[head])?;
    let hosted = of.into_iter().chain(&hosted).filter(|review| review.host() == PullRequestHost::Github);
    if let Some(theirs) = hosted.clone().find(|review| review.created_by != Actor::Operator) {
        let party = theirs.created_by.party();
        return Ok(party.map_or(Whose::Unclear, |party| Whose::Theirs(Theirs::Party(party))));
    }
    for maker in &makers.people {
        if !own.has_email(read, &maker.email, makers.own.as_deref())? {
            return Ok(Whose::Theirs(Theirs::Maker(maker.clone())));
        }
    }
    // The user's, but from a repository that others push to, or nobody knows which.
    let from_elsewhere = hosted.into_iter().any(|review| {
        let scope = review.remote.as_ref().and_then(|remote| remote.scope.as_deref());
        let from = review.request.hosted.as_ref().and_then(|hosted| hosted.head_repo.as_deref());
        from.is_none_or(|from| {
            let here = scope.is_some_and(|scope| scope.eq_ignore_ascii_case(from));
            !here && !from.split('/').next().is_some_and(|owner| own.has_login(owner))
        })
    });
    Ok(if from_elsewhere || !makers.all { Whose::Unclear } else { Whose::Yours })
}

/// Refuses to run the work `makers` made, of pull request `of`, when it's someone else's, or may be, and the user didn't
/// agree to its commit.
///
/// # Errors
/// Why it can't run.
pub fn check(read: &Reader<'_>, makers: &Makers, of: Option<&str>) -> Result<Result<(), String>, Error> {
    let of = match of {
        Some(id) => read.get::<PullRequest>(id)?,
        None => None,
    };
    if whose(read, makers, of.as_ref())? == Whose::Yours || read.get::<AgreedCode>(&makers.commit)?.is_some() {
        return Ok(Ok(()));
    }
    Ok(Err("It has new commits that may not be yours. Start it again to see whose they are.".into()))
}

/// What an App tab is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Of {
    PullRequest(PullRequestId),
    /// The work in a folder, a chat's or a ticket's agent's.
    Folder {
        thread: String,
        repo: PathBuf,
        folder: PathBuf,
    },
}

/// Where it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The thread whose app it is; empty for a pull request in a folder made for it, which is nobody's.
    pub thread: String,
    pub repo: PathBuf,
    pub folder: PathBuf,
    /// What's checked out there first, when the folder is made for it.
    pub copy: Option<CopyOf>,
}

/// The code there, as last read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    pub commit: String,
    /// Its message's first line, where that's known.
    pub subject: Option<String>,
    pub whose: Whose,
    pub agreed: bool,
    /// The files it changes that say what runs.
    pub files: Vec<FileChange>,
}

/// What an App tab shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// None while there's nothing to run, for the reason in `off`.
    pub place: Option<Place>,
    pub off: Option<String>,
    pub app: RepoApp,
    /// The folder's app, as last run.
    pub process: Option<Process>,
    pub code: Option<Code>,
    /// The commands its files have, for a folder that may not be there; none for one that's read itself.
    pub found: Option<Vec<AppCommand>>,
}

impl State {
    /// The code to ask about before anything of it runs.
    pub fn asks(&self) -> Option<&Code> {
        self.code.as_ref().filter(|code| code.whose != Whose::Yours && !code.agreed)
    }
}

/// What the App tab of `of` shows.
pub fn state(read: &Reader<'_>, of: &Of) -> Result<State, Error> {
    let mut state = match of {
        Of::Folder { thread, repo, folder } => {
            let place = Place { thread: thread.clone(), repo: repo.clone(), folder: folder.clone(), copy: None };
            in_folder(read, place)?
        }
        Of::PullRequest(id) => match of_pull_request(read, *id)? {
            Ok(state) => state,
            Err(off) => State { off: Some(off), ..State::default() },
        },
    };
    if let Some(place) = &state.place {
        state.app = apps::of_repo(read, &place.repo)?;
        state.process = apps::in_folder(read, &place.folder)?;
    }
    Ok(state)
}

fn in_folder(read: &Reader<'_>, place: Place) -> Result<State, Error> {
    let git = ar_store::git_data::state(read, &place.folder)?;
    let code = match git.as_ref().and_then(|git| Some((git, git.makers.as_ref()?))) {
        Some((git, makers)) => {
            let head = git.changes.commits.iter().find(|commit| commit.id == makers.commit);
            let subject = head.map(|commit| commit.subject.clone());
            Some(code(read, makers, None, subject, git.changes.work_files().iter())?)
        }
        None => None,
    };
    Ok(State { place: Some(place), code, ..State::default() })
}

fn code<'a>(
    read: &Reader<'_>,
    makers: &Makers,
    of: Option<&PullRequest>,
    subject: Option<String>,
    files: impl Iterator<Item = &'a FileChange>,
) -> Result<Code, Error> {
    Ok(Code {
        commit: makers.commit.clone(),
        subject,
        whose: whose(read, makers, of)?,
        agreed: read.get::<AgreedCode>(&makers.commit)?.is_some(),
        files: files.filter(|file| start::decides(&file.path)).cloned().collect(),
    })
}

/// What the App tab of pull request `id` shows, or why there's nothing to run.
fn of_pull_request(read: &Reader<'_>, id: PullRequestId) -> Result<Result<State, String>, Error> {
    let Some(review) = review(read, id)? else { return Ok(Err("It isn't there any more".into())) };
    let Some(repo) = review.repo.clone() else { return Ok(Err("It has no repo".into())) };
    let folder = apps::copy_folder(&repo, &id.key());
    // What runs in the folder made for it is stopped from here, also once its agent has it checked out.
    let running = apps::in_folder(read, &folder)?.is_some_and(|process| process.status.is_live());
    if !running && let Some(place) = own_folder(read, &review, &repo)? {
        return in_folder(read, place).map(Ok);
    }
    if !review.is_open() {
        let how = if review.request.merged.is_some() { "merged" } else { "closed" };
        return Ok(Err(format!("Nothing to run: it's {how}")));
    }
    let git = pull_request_git::of(read, id)?;
    let Some((git, makers)) = git.as_ref().and_then(|git| Some((git, git.makers.as_ref()?))) else {
        let failed = git.is_some_and(|git| git.error.is_some());
        return Ok(Err(if failed { "Its commits couldn't be read" } else { "Its commits are being read" }.into()));
    };
    let copy = Some(CopyOf { review: id.key(), commit: makers.commit.clone() });
    let subject = git.commits.iter().find(|commit| commit.id == makers.commit).map(|commit| commit.subject.clone());
    let code = code(read, makers, Some(&review), subject, git.files.iter().map(|file| &file.change))?;
    let command =
        |found: &start::Found| AppCommand { name: found.name.clone(), command: found.command.clone(), folder: None };
    Ok(Ok(State {
        place: Some(Place { thread: String::new(), repo, folder, copy }),
        code: Some(code),
        found: Some(git.starts.iter().map(command).collect()),
        ..State::default()
    }))
}

/// The folder of the agent that did the work of `review`, while it has its branch checked out.
fn own_folder(read: &Reader<'_>, review: &PullRequest, repo: &Path) -> Result<Option<Place>, Error> {
    let Some((branch, _)) = review.request.branches() else { return Ok(None) };
    let Some(thread) = crate::work::thread_of(read, review)?.filter(|thread| thread.repo == repo) else {
        return Ok(None);
    };
    let Some(folder) = agent_folder(read, &thread)? else { return Ok(None) };
    let git = ar_store::git_data::state(read, &folder)?;
    let there = git.is_some_and(|git| git.info.branch.as_deref() == Some(branch)) && folder.is_dir();
    Ok(there.then(|| Place { thread: thread.id, repo: repo.to_path_buf(), folder, copy: None }))
}

fn agent_folder(read: &Reader<'_>, thread: &crate::ThreadRef) -> Result<Option<PathBuf>, Error> {
    let stored = read.get::<StoredThread>(&thread.id)?;
    Ok(stored.map(|stored| stored.meta.workspace.unwrap_or_else(|| thread.repo.clone())))
}

/// The folder the agent of pull request `id` works in, for git to read which branch it has.
pub fn folder_to_read(read: &Reader<'_>, id: PullRequestId) -> Result<Option<PathBuf>, Error> {
    let Some(review) = review(read, id)? else { return Ok(None) };
    match crate::work::thread_of(read, &review)? {
        Some(thread) if Some(&thread.repo) == review.repo.as_ref() => agent_folder(read, &thread),
        _ => Ok(None),
    }
}

/// The user runs `command` at `place`, and agrees to the code of commit `agreed` when they were asked about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunApp {
    pub place: Place,
    pub command: AppCommand,
    pub agreed: Option<String>,
}

impl Action for RunApp {
    fn name(&self) -> &'static str {
        "app.run_work"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if !matches!(tx.actor(), DataActor::Operator) {
            return Err(Refused::NotAllowed("Only the user says that someone else's code may run".into()));
        }
        if let Some(commit) = &self.agreed {
            tx.put(&AgreedCode { commit: commit.clone(), at: tx.now() });
        }
        let Place { thread, repo, folder, copy } = self.place.clone();
        AppAction::Run { thread, repo, folder, copy, command: self.command.clone() }.apply(tx)
    }
}

/// A folder made to run a pull request in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkCopy {
    pub review: PullRequestId,
    pub folder: PathBuf,
    /// The commit checked out there.
    pub commit: String,
}

impl Entity for WorkCopy {
    const KIND: &'static str = "work_copy";
    fn id(&self) -> String {
        self.review.key()
    }
}

/// The folders whose pull request is merged, closed or gone.
pub fn over(read: &Reader<'_>) -> Result<Vec<WorkCopy>, Error> {
    let mut over = Vec::new();
    for copy in read.all::<WorkCopy>()? {
        if !review(read, copy.review)?.is_some_and(|review| review.is_open()) {
            over.push(copy);
        }
    }
    Ok(over)
}

/// What becomes of those folders, as the connectors say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyAction {
    /// One is there, or about to be. With `moved`, other code than before is in it, which the command to run first
    /// hasn't seen.
    Made { copy: WorkCopy, moved: bool },
    /// Its pull request is over: what runs there stops.
    Stop { copy: WorkCopy },
    /// It's gone.
    Removed { copy: WorkCopy },
}

impl Action for CopyAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Made { .. } => "work_copy.made",
            Self::Stop { .. } => "work_copy.stop",
            Self::Removed { .. } => "work_copy.removed",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let by = if matches!(self, Self::Made { .. }) { processes::CONNECTOR } else { SWEEP };
        if !matches!(tx.actor(), DataActor::Connector { name } if name == by) {
            return Err(Refused::NotAllowed("Only the app makes and removes these folders".into()));
        }
        match self {
            Self::Made { copy, moved } => {
                tx.put(copy);
                let folder = tx.read().get::<AppFolder>(&copy.folder.display().to_string()).map_err(invalid)?;
                if let Some(mut folder) = folder.filter(|folder| *moved && folder.ready.is_some()) {
                    folder.ready = None;
                    tx.put(&folder);
                }
            }
            Self::Stop { copy } => {
                processes::stop_in(tx, &copy.folder)?;
            }
            Self::Removed { copy } => {
                tx.delete::<WorkCopy>(&copy.id());
                tx.delete::<AppFolder>(&copy.folder.display().to_string());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "code_tests.rs"]
mod tests;
