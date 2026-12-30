//! Repo Git identities and GitHub avatars, resolved without blocking the caller.

mod cache;
mod commands;
pub mod data;
mod github;
pub mod picture;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use ar_tasks::people::address;
use ar_tasks::{GitAuthor, GithubAuthor};
use async_channel::{Receiver, Sender};
use cache::{Cache, Entry};
use github::Account;

/// The GitHub repository a folder's `origin` is, as `owner/name`, if it's on github.com.
pub fn github_repository(folder: &Path) -> Option<String> {
    Some(github::origin(folder)?.full_name())
}

/// The repository on GitHub (`owner/name`) a remote's address `url` is of, if it's one there.
pub fn repository_at(url: &str) -> Option<String> {
    Some(github::parse_remote(url)?.full_name())
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Profile {
    pub name: String,
    pub email: Option<String>,
    pub github_login: Option<String>,
    pub github_status: GithubStatus,
    pub avatar: Avatar,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum GithubStatus {
    #[default]
    Checking,
    CliNotFound,
    NotSignedIn,
    SignedIn,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Avatar {
    Image(PathBuf),
    /// Palette index in 0..12, stable across processes.
    Initials {
        text: String,
        color_index: u8,
    },
}

/// The author of a commit, as Git has them.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CommitAuthor {
    pub sha: String,
    pub name: String,
    pub email: String,
}

/// One commit for each address in `commits`, the last of those with it: the oldest, in a list with
/// the newest first, so the likeliest to be on GitHub. None for a commit without an address.
pub fn one_each(commits: impl IntoIterator<Item = CommitAuthor>) -> Vec<CommitAuthor> {
    let by_address = commits.into_iter().filter_map(|commit| Some((address(&commit.email)?, commit)));
    by_address.collect::<BTreeMap<_, _>>().into_values().collect()
}

/// An immediate snapshot and replacement snapshots in order. The channel closes
/// when the worker finishes. An avatar refreshed at the same path also emits
/// a snapshot so callers can reload the image.
pub struct Lookup<T> {
    pub initial: T,
    pub updates: Receiver<T>,
}

/// External GitHub I/O. Both methods are called on background threads.
pub trait CommandRunner: Send + Sync + 'static {
    /// # Errors
    /// Returns the reason the GitHub CLI could not provide a response.
    fn gh(&self, repo_dir: &Path, args: &[&str]) -> Result<Vec<u8>, CommandError>;
    fn download_avatar(&self, url: &str) -> Option<Vec<u8>>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandError {
    NotFound,
    NotSignedIn,
    Failed,
}

#[derive(Clone)]
pub struct Profiles {
    inner: Arc<Inner>,
}

struct Inner {
    cache: Cache,
    runner: Box<dyn CommandRunner>,
    memory: Mutex<Memory>,
}

#[derive(Default)]
struct Memory {
    operators: HashMap<PathBuf, Profile>,
    /// The pictures of accounts that couldn't be fetched, and when.
    failed: HashMap<String, Instant>,
}

/// How long a picture that couldn't be fetched isn't asked for again.
const PICTURE_RETRY: Duration = Duration::from_hours(1);

impl Profiles {
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self::with_runner(cache_dir, commands::SystemRunner)
    }

    pub fn with_runner(cache_dir: impl Into<PathBuf>, runner: impl CommandRunner) -> Self {
        Self {
            inner: Arc::new(Inner {
                cache: Cache(cache_dir.into()),
                runner: Box::new(runner),
                memory: Mutex::new(Memory::default()),
            }),
        }
    }

    /// Read the effective Git config for this repo and enrich it with the
    /// GitHub CLI's signed-in account. GitHub's name is a fallback for an unset
    /// Git name. A cold lookup starts with initials and publishes Git and disk
    /// results before refreshing over the network.
    pub fn operator(&self, repo_dir: &Path) -> Lookup<Profile> {
        self.lookup_operator(repo_dir, false)
    }

    /// Retry the GitHub account and picture lookup immediately.
    pub fn refresh_operator(&self, repo_dir: &Path) -> Lookup<Profile> {
        self.lookup_operator(repo_dir, true)
    }

    fn lookup_operator(&self, repo_dir: &Path, refresh: bool) -> Lookup<Profile> {
        let initial =
            self.inner.memory().operators.get(repo_dir).cloned().unwrap_or_else(|| profile(None, None, None, None));
        let repo = repo_dir.to_owned();
        self.lookup(initial, move |inner, update| inner.operator(&repo, refresh, update))
    }

    /// Who made each of `commits` of `repo`, one for each address that's due to be looked up, going
    /// by what's `known` of them (by address) at `now` (Unix seconds). GitHub is asked only about an
    /// address it hasn't named an account for, by one commit made with it; an account's picture is
    /// fetched again once a day. An author GitHub couldn't be asked about is left out, as is everyone
    /// in a repo that isn't on GitHub. Blocks.
    pub fn authors(
        &self,
        repo: &Path,
        commits: &[CommitAuthor],
        known: &HashMap<String, GitAuthor>,
        now: i64,
    ) -> Vec<GitAuthor> {
        let mut commit_of: HashMap<String, String> = HashMap::new();
        let mut authors: BTreeMap<String, GitAuthor> = BTreeMap::new();
        for commit in one_each(commits.iter().cloned()) {
            let Some(new) = GitAuthor::new(&commit.email) else { continue };
            let mut author = known.get(&new.email).cloned().unwrap_or(new);
            if author.is_due(now) {
                author.called(&commit.name);
                author.asked_at = now;
                commit_of.extend(github::commit_key(&commit.sha).map(|sha| (author.email.clone(), sha)));
                authors.insert(author.email.clone(), author);
            }
        }
        if authors.is_empty() {
            return Vec::new();
        }
        let Some(remote) = github::repository(repo) else { return Vec::new() };

        let mut unknown = Vec::new();
        for author in authors.values_mut().filter(|author| author.github.is_none()) {
            author.github = github::from_noreply(&author.email);
            if author.github.is_none() {
                unknown.push(author.email.clone());
            }
        }
        for batch in unknown.chunks(github::BATCH_SIZE) {
            let shas: Vec<String> = batch.iter().filter_map(|email| commit_of.get(email).cloned()).collect();
            let answers: HashMap<_, _> = if shas.is_empty() {
                HashMap::new()
            } else {
                github::commit_accounts(self.inner.runner.as_ref(), repo, &remote, &shas).into_iter().collect()
            };
            for email in batch {
                match commit_of.get(email).and_then(|sha| answers.get(sha)) {
                    Some(account) => {
                        if let Some(author) = authors.get_mut(email) {
                            author.github = account.as_ref().and_then(Account::author);
                        }
                    }
                    // Not answered: still unknown.
                    None => {
                        authors.remove(email);
                    }
                }
            }
        }

        // One download for an account with several addresses, and few at a time.
        let accounts: BTreeMap<_, _> = authors
            .values()
            .filter_map(|author| author.github.as_ref())
            .map(|github| (&github.login, github))
            .collect();
        let accounts: Vec<&GithubAuthor> = accounts.into_values().collect();
        thread::scope(|scope| {
            for chunk in accounts.chunks(accounts.len().div_ceil(4).max(1)) {
                scope.spawn(move || {
                    for account in chunk {
                        self.inner.refresh_avatar(&account.login, github::picture_url(account), false);
                    }
                });
            }
        });
        for author in authors.values_mut() {
            let kept = author.github.as_ref().and_then(|github| self.inner.cache.avatar(&github.login));
            author.picture = kept.map(|(path, _)| path);
        }
        authors.into_values().collect()
    }

    /// Removes the answers kept by commit, from before authors were known by their address.
    pub(crate) fn forget_commits(&self) {
        self.inner.cache.remove_commits();
    }

    /// The file of `account`'s GitHub picture at `url`, fetched the first time and kept from then
    /// on: the file goes by the account and the address, so a new picture is a new file. None when
    /// it isn't GitHub's or can't be fetched, which isn't tried again for a while. Blocks.
    pub fn picture(&self, account: &str, url: &str) -> Option<PathBuf> {
        let key = sha1_smol::Sha1::from(format!("{account}\n{url}").as_bytes()).digest().to_string();
        let name = format!("account-{}", &key[..20]);
        if let Some((kept, _)) = self.inner.cache.avatar(&name) {
            return Some(kept);
        }
        if self.inner.memory().failed.get(&name).is_some_and(|at| at.elapsed() < PICTURE_RETRY) {
            return None;
        }
        let png = github::avatar_url(url).and_then(|url| github::avatar_png(self.inner.runner.as_ref(), &url));
        let kept = png.and_then(|png| self.inner.cache.save_avatar(&name, &png));
        if kept.is_none() {
            self.inner.memory().failed.insert(name, Instant::now());
        }
        kept
    }

    fn lookup<T: Clone + Eq + Send + 'static>(
        &self,
        initial: T,
        job: impl FnOnce(&Inner, &mut Update<T>) + Send + 'static,
    ) -> Lookup<T> {
        let (sender, updates) = async_channel::unbounded();
        let inner = self.inner.clone();
        let mut update = Update { sender, last: initial.clone() };
        let _ = thread::Builder::new().name("ar-profiles".to_owned()).spawn(move || job(&inner, &mut update));
        Lookup { initial, updates }
    }
}

struct Update<T> {
    sender: Sender<T>,
    last: T,
}

impl<T: Clone + Eq> Update<T> {
    fn send(&mut self, snapshot: T, avatar_refreshed: bool) {
        if avatar_refreshed || self.last != snapshot {
            self.last = snapshot.clone();
            let _ = self.sender.try_send(snapshot);
        }
    }
}

impl Inner {
    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn operator(&self, repo: &Path, refresh: bool, update: &mut Update<Profile>) {
        let git = |key| github::git(repo, &["config", "--get", key]).filter(|value| !value.is_empty());
        let name = git("user.name");
        let email = git("user.email");
        let path = Path::new("operator.json");
        let cached: Option<Entry<Account>> = self.cache.read(path);
        let publish = |account: Option<&Account>, status, update: &mut Update<Profile>, avatar_refreshed| {
            let login = account.and_then(|account| github::normalize_login(&account.login));
            let avatar = login.as_deref().and_then(|login| self.cache.avatar(login)).map(|(path, _)| path);
            let name = name.as_deref().or_else(|| account.and_then(|account| account.name.as_deref()));
            let mut snapshot = profile(name, email.as_deref(), login, avatar);
            snapshot.github_status = status;
            self.memory().operators.insert(repo.to_owned(), snapshot.clone());
            update.send(snapshot, avatar_refreshed);
        };
        let cached_account = cached.as_ref().map(|entry| &entry.value);
        let cached_status = if cached_account.is_some() { GithubStatus::SignedIn } else { GithubStatus::Checking };
        publish(cached_account, cached_status, update, false);
        let refreshed = if !refresh && cached.as_ref().is_some_and(Entry::fresh) {
            None
        } else {
            match github::current_user(self.runner.as_ref(), repo) {
                Ok(account) => Some(account),
                Err(CommandError::Failed) if cached_account.is_some() => None,
                Err(error) => {
                    let status = match error {
                        CommandError::NotFound => GithubStatus::CliNotFound,
                        CommandError::NotSignedIn => GithubStatus::NotSignedIn,
                        CommandError::Failed => GithubStatus::Unavailable,
                    };
                    publish(None, status, update, false);
                    return;
                }
            }
        };
        if let Some(account) = &refreshed {
            self.cache.save(path, account);
            publish(Some(account), GithubStatus::SignedIn, update, false);
        }
        if let Some(account) = refreshed.as_ref().or(cached_account) {
            let login = github::normalize_login(&account.login);
            let avatar_refreshed =
                login.is_some_and(|login| self.refresh_avatar(&login, account.avatar_url(), refresh));
            publish(Some(account), GithubStatus::SignedIn, update, avatar_refreshed);
        }
    }

    /// Fetches the picture of `login` at `url` where the one kept is a day old, or at once to
    /// `refresh` it; whether there's a new one.
    fn refresh_avatar(&self, login: &str, url: Option<url::Url>, refresh: bool) -> bool {
        if !refresh && self.cache.avatar(login).is_some_and(|(_, fresh)| fresh) {
            return false;
        }
        let png = url.and_then(|url| github::avatar_png(self.runner.as_ref(), &url));
        png.and_then(|png| self.cache.save_avatar(login, &png)).is_some()
    }
}

/// The name of someone nothing names.
pub const UNKNOWN: &str = "Unknown";

fn profile(name: Option<&str>, email: Option<&str>, github_login: Option<String>, avatar: Option<PathBuf>) -> Profile {
    let email = email.map(str::trim).filter(|email| !email.is_empty()).map(str::to_owned);
    let name = name.map(str::trim).filter(|name| !name.is_empty()).or(github_login.as_deref()).unwrap_or(UNKNOWN);
    let avatar = avatar.map_or_else(|| initials(name, email.as_deref().unwrap_or(name)), Avatar::Image);
    Profile { name: name.to_owned(), email, github_login, github_status: GithubStatus::default(), avatar }
}

/// The initials of `name`, for someone without a picture, on a color kept by `key`: an id, an
/// address (in any case) or a name.
pub fn initials(name: &str, key: &str) -> Avatar {
    let mut words = name.split_whitespace();
    let first = words.next().and_then(|word| word.chars().next()).unwrap_or('?');
    let last = words.next_back().and_then(|word| word.chars().next());
    let text = std::iter::once(first).chain(last).flat_map(char::to_uppercase).collect();
    let color_index = sha1_smol::Sha1::from(key.to_ascii_lowercase().as_bytes()).digest().bytes()[0] % 12;
    Avatar::Initials { text, color_index }
}

#[cfg(test)]
mod tests;
