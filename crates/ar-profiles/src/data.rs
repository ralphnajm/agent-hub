//! People in the data layer: who the operator is in each repo ([`OperatorProfile`]) and who makes
//! commits, by address ([`GitAuthor`]), as the profile connector (git config and the GitHub CLI,
//! on the sync engine) last resolved them. The app asks ([`ProfileAction::Ask`]) and the views
//! follow the entities; pictures stay image files in the cache, which the entities name.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use ar_data::sync::{Connector, ConnectorStatus, Context, Outcome, Schedule, SyncError, Trigger};
use ar_data::{Action, Actor, Effect, Entity, Error, Reader, Refused, Tx};

use ar_tasks::GitAuthor;
use ar_tasks::people::{address, join};

use crate::{CommitAuthor, Lookup, Profile, Profiles, one_each};

/// The connector's name.
pub const CONNECTOR: &str = "github-profile";
/// How often the operators' profiles are looked up again (the GitHub account
/// and picture are kept a day in the cache).
const REFRESH: Duration = Duration::from_hours(1);

/// Who the operator is in a repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorProfile {
    pub repo: PathBuf,
    pub profile: Profile,
}

impl Entity for OperatorProfile {
    const KIND: &'static str = "operator_profile";
    fn id(&self) -> String {
        self.repo.display().to_string()
    }
}

/// What's asked of the connector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Ask {
    /// The operator in the repo; `refresh` looks the GitHub account up again now.
    Operator { refresh: bool },
    /// Who made these commits, one for each address.
    Authors { authors: Vec<CommitAuthor> },
}

/// Something asked of the connector, until it answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRequest {
    pub repo: PathBuf,
    pub ask: Ask,
    /// When it was asked (Unix seconds); an answer started before it doesn't count.
    pub at: i64,
}

impl Entity for ProfileRequest {
    const KIND: &'static str = "profile_request";
    fn id(&self) -> String {
        request_id(&self.repo, &self.ask)
    }
}

fn request_id(repo: &Path, ask: &Ask) -> String {
    let what = match ask {
        Ask::Operator { .. } => "operator",
        Ask::Authors { .. } => "authors",
    };
    format!("{what}:{}", repo.display())
}

/// What's waiting to be answered.
pub fn requests(read: &Reader<'_>) -> Result<Vec<ProfileRequest>, Error> {
    read.all::<ProfileRequest>()
}

/// The operator's profile in every repo looked up.
pub fn operators(read: &Reader<'_>) -> Result<Vec<OperatorProfile>, Error> {
    read.all::<OperatorProfile>()
}

/// Everyone known to make commits, by address.
pub fn authors(read: &Reader<'_>) -> Result<Vec<GitAuthor>, Error> {
    read.all::<GitAuthor>()
}

/// The changes to profiles.
#[derive(Debug, Clone)]
pub enum ProfileAction {
    /// Asks the connector for `ask` in `repo`; authors join those already asked for there.
    Ask { repo: PathBuf, ask: Ask },
    /// The operator in `repo`, as resolved for a request at `asked_at`.
    Operator { repo: PathBuf, profile: Profile, asked_at: i64 },
    /// The authors found of those `asked` for (their addresses) in `repo`.
    Authors { repo: PathBuf, asked: Vec<String>, authors: Vec<GitAuthor> },
}

impl Action for ProfileAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Ask { .. } => "profile.ask",
            Self::Operator { .. } => "profile.operator",
            Self::Authors { .. } => "profile.authors",
        }
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let connector = matches!(tx.actor(), Actor::Connector { name } if name == CONNECTOR);
        let invalid = |err: Error| Refused::Invalid(err.to_string());
        if !matches!(self, Self::Ask { .. }) && !connector {
            return Err(Refused::NotAllowed("Only the profile connector resolves profiles".into()));
        }
        match self {
            Self::Ask { repo, ask } => {
                if !matches!(tx.actor(), Actor::Operator | Actor::App) {
                    return Err(Refused::NotAllowed("Only the app asks for profiles".into()));
                }
                let mut request = ProfileRequest { repo: repo.clone(), ask: ask.clone(), at: tx.now() };
                if let Ask::Authors { authors } = &mut request.ask {
                    let waiting = tx.read().get::<ProfileRequest>(&request_id(repo, ask)).map_err(invalid)?;
                    let waiting = match waiting.map(|request| request.ask) {
                        Some(Ask::Authors { authors }) => authors,
                        _ => Vec::new(),
                    };
                    *authors = one_each(waiting.iter().chain(&*authors).cloned());
                    if *authors == waiting {
                        return Ok(());
                    }
                }
                tx.put(&request);
            }
            Self::Operator { repo, profile, asked_at } => {
                let entity = OperatorProfile { repo: repo.clone(), profile: profile.clone() };
                let known = tx.read().get::<OperatorProfile>(&entity.id()).map_err(invalid)?;
                if known.as_ref() != Some(&entity) {
                    tx.put(&entity);
                    // Whoever has that address is the operator.
                    if known.is_none_or(|known| known.profile.email != entity.profile.email) {
                        join::run(tx)?;
                    }
                }
                retire(tx, &request_id(repo, &Ask::Operator { refresh: false }), *asked_at)?;
            }
            Self::Authors { repo, asked, authors } => {
                let mut accounts = false;
                for author in authors {
                    let known = tx.read().get::<GitAuthor>(&author.id()).map_err(invalid)?;
                    if known.as_ref() != Some(author) {
                        tx.put(author);
                        accounts |= known.and_then(|known| known.github) != author.github;
                    }
                }
                // GitHub's word on whose an address is may tell that two people are one.
                if accounts {
                    join::run(tx)?;
                }
                // Those asked for meanwhile still wait.
                let id = request_id(repo, &Ask::Authors { authors: Vec::new() });
                if let Some(mut request) = tx.read().get::<ProfileRequest>(&id).map_err(invalid)?
                    && let Ask::Authors { authors } = &mut request.ask
                {
                    authors.retain(|author| address(&author.email).is_some_and(|email| !asked.contains(&email)));
                    if authors.is_empty() {
                        tx.delete::<ProfileRequest>(&id);
                    } else {
                        tx.put(&request);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Forgets the request `id`, unless it was asked again after `asked_at`.
fn retire(tx: &mut Tx<'_>, id: &str, asked_at: i64) -> Result<(), Refused> {
    let request = tx.read().get::<ProfileRequest>(id).map_err(|err| Refused::Invalid(err.to_string()))?;
    if request.is_some_and(|request| request.at <= asked_at) {
        tx.delete::<ProfileRequest>(id);
    }
    Ok(())
}

/// Waits for a lookup to settle: its last snapshot. The lookup's worker ends
/// once git and the GitHub CLI have answered, or failed.
fn settle<T>(lookup: Lookup<T>) -> T {
    let mut last = lookup.initial;
    while let Ok(next) = lookup.updates.recv_blocking() {
        last = next;
    }
    last
}

/// Git config and the GitHub CLI, as the sync engine's connector: it answers
/// the app's requests and looks the operators up again every hour.
pub struct ProfileConnector {
    profiles: Profiles,
    /// When the operators were last looked up on schedule (Unix seconds).
    last_round: std::cell::Cell<i64>,
    /// Whether what was kept by commit is still to be removed.
    commits_kept: std::cell::Cell<bool>,
}

impl ProfileConnector {
    pub fn new(profiles: Profiles) -> Self {
        Self { profiles, last_round: std::cell::Cell::new(0), commits_kept: std::cell::Cell::new(true) }
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
}

impl Connector for ProfileConnector {
    fn name(&self) -> &str {
        CONNECTOR
    }

    fn schedule(&self) -> Schedule {
        Schedule {
            interval: Some(REFRESH),
            triggers: vec![Trigger::Change(ProfileRequest::KIND)],
            ..Schedule::default()
        }
    }

    /// Whether GitHub answers shows in the profiles themselves (their status).
    fn status(&self) -> ConnectorStatus {
        ConnectorStatus::Synced { at: 0 }
    }

    fn pull(&self, ctx: &mut Context<'_>) -> Result<Vec<Box<dyn Action>>, SyncError> {
        if self.commits_kept.replace(false) {
            self.profiles.forget_commits();
        }
        let started = now();
        let mut requests = ctx.read(requests)?;
        // On schedule, every operator known is looked up again.
        if started - self.last_round.get() >= i64::try_from(REFRESH.as_secs()).unwrap_or(i64::MAX) {
            self.last_round.set(started);
            for known in ctx.read(operators)? {
                if !requests.iter().any(|request| request.repo == known.repo) {
                    let ask = Ask::Operator { refresh: false };
                    requests.push(ProfileRequest { repo: known.repo, ask, at: started });
                }
            }
        }
        // With what this round finds, so an address is asked about once whichever repo it's in.
        let mut known: HashMap<String, GitAuthor> = HashMap::new();
        if requests.iter().any(|request| matches!(request.ask, Ask::Authors { .. })) {
            known.extend(ctx.read(authors)?.into_iter().map(|author| (author.id(), author)));
        }
        let mut actions: Vec<Box<dyn Action>> = Vec::new();
        for request in requests {
            if ctx.is_stopping() {
                break;
            }
            let repo = request.repo.clone();
            match request.ask {
                Ask::Operator { refresh } => {
                    let lookup =
                        if refresh { self.profiles.refresh_operator(&repo) } else { self.profiles.operator(&repo) };
                    let profile = settle(lookup);
                    actions.push(Box::new(ProfileAction::Operator { repo, profile, asked_at: started }));
                }
                Ask::Authors { authors: commits } => {
                    let authors = self.profiles.authors(&repo, &commits, &known, started);
                    known.extend(authors.iter().map(|author| (author.id(), author.clone())));
                    let asked = commits.iter().filter_map(|commit| address(&commit.email)).collect();
                    actions.push(Box::new(ProfileAction::Authors { repo, asked, authors }));
                }
            }
        }
        Ok(actions)
    }

    fn push(&self, _effect: &Effect, _ctx: &Context<'_>) -> Result<Outcome, SyncError> {
        Ok(Outcome::Done)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::time::Instant;

    use ar_data::Hub;
    use ar_data::sync::Engine;
    use ar_tasks::GithubAuthor;

    use super::*;
    use crate::{Avatar, CommandError, CommandRunner, GithubStatus};

    fn commit(sha: &str, email: &str) -> CommitAuthor {
        CommitAuthor { sha: sha.into(), name: "Sam".into(), email: email.into() }
    }

    fn person(name: &str) -> Profile {
        Profile {
            name: name.into(),
            email: None,
            github_login: None,
            github_status: GithubStatus::NotSignedIn,
            avatar: Avatar::Initials { text: name[..1].into(), color_index: 1 },
        }
    }

    #[test]
    fn what_the_app_asks_the_connector_answers_and_the_views_read() {
        let hub = Hub::in_memory().unwrap();
        let repo = PathBuf::from("/p");
        let ask = |ask| ProfileAction::Ask { repo: repo.clone(), ask };
        hub.apply(&Actor::App, &ask(Ask::Operator { refresh: false })).unwrap();
        hub.apply(&Actor::App, &ask(Ask::Authors { authors: vec![commit("abc", "Sam@example.test")] })).unwrap();
        let asked = hub.read(requests).unwrap();
        assert_eq!(asked.len(), 2);
        let connector = Actor::Connector { name: CONNECTOR.into() };
        let answer = ProfileAction::Operator { repo: repo.clone(), profile: person("Ada"), asked_at: asked[0].at };
        // Only the connector answers.
        assert!(hub.apply(&Actor::App, &answer).is_err());
        hub.apply(&connector, &answer).unwrap();
        assert_eq!(hub.read(operators).unwrap()[0].profile.name, "Ada");

        // Another view asks before the first is answered: both wait, and one asked for again is one.
        hub.apply(&Actor::App, &ask(Ask::Authors { authors: vec![commit("def", "kay@example.test")] })).unwrap();
        hub.apply(&Actor::App, &ask(Ask::Authors { authors: vec![commit("abd", "SAM@example.test")] })).unwrap();
        let waiting = || match hub.read(requests).unwrap().pop().map(|request| request.ask) {
            Some(Ask::Authors { authors }) => authors.into_iter().map(|author| author.sha).collect(),
            _ => Vec::new(),
        };
        assert_eq!(waiting(), ["def", "abd"]);
        let sam = GitAuthor::new("sam@example.test").unwrap();
        let found =
            |asked: &str, authors| ProfileAction::Authors { repo: repo.clone(), asked: vec![asked.into()], authors };
        assert!(hub.apply(&Actor::App, &found(&sam.email, vec![sam.clone()])).is_err());
        hub.apply(&connector, &found(&sam.email, vec![sam.clone()])).unwrap();
        assert_eq!(waiting(), ["def"]);
        // One who couldn't be asked about waits no longer either, and isn't stored.
        hub.apply(&connector, &found("kay@example.test", Vec::new())).unwrap();
        assert_eq!(hub.read(authors).unwrap(), [sam]);
        assert_eq!(hub.read(requests).unwrap(), []);
        // Without an address there's nothing to ask.
        hub.apply(&Actor::App, &ask(Ask::Authors { authors: vec![commit("abc", " ")] })).unwrap();
        assert_eq!(hub.read(requests).unwrap(), []);
    }

    struct Put(Vec<ar_tasks::people::Person>);

    impl Action for Put {
        fn name(&self) -> &'static str {
            "test.people"
        }

        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            self.0.iter().for_each(|person| tx.put(person));
            Ok(())
        }
    }

    #[test]
    fn whose_an_address_is_joins_the_people_it_tells_are_one() {
        use ar_tasks::Host;
        use ar_tasks::people::{Person, PersonAccount};
        let person = |id: &str, host, account: PersonAccount| {
            let mut person = Person::new(id, id);
            person.learn(host, account);
            person
        };
        let at = |email: &str| PersonAccount { email: Some(email.into()), ..PersonAccount::new(email) };
        let hub = Hub::in_memory().unwrap();
        let sam = PersonAccount { login: Some("Sam-S".into()), ..PersonAccount::new("U_sam") };
        let people = vec![
            person("sam", Host::Linear, at("sam@example.test")),
            person("sam-s", Host::Github, sam),
            person("ada", Host::Linear, at("ada@example.test")),
        ];
        hub.apply(&Actor::App, &Put(people)).unwrap();
        #[allow(clippy::redundant_closure_for_method_calls)] // the method alone is not general enough
        let ids = || hub.read(|read| read.all::<Person>()).unwrap().into_iter().map(|p| p.id).collect::<Vec<_>>();
        let connector = Actor::Connector { name: CONNECTOR.into() };
        let github = GithubAuthor { login: "sam-s".into(), name: None, number: Some(7) };
        let author = GitAuthor { github: Some(github), ..GitAuthor::new("sam@example.test").unwrap() };
        let repo = PathBuf::from("/p");
        let found = ProfileAction::Authors { repo: repo.clone(), asked: Vec::new(), authors: vec![author] };
        hub.apply(&connector, &found).unwrap();
        assert_eq!(ids(), ["ada", "sam"]);
        // Git's own address here is the operator's.
        let profile = Profile { email: Some("ADA@example.test".into()), ..self::person("Ada") };
        hub.apply(&connector, &ProfileAction::Operator { repo, profile, asked_at: 0 }).unwrap();
        assert_eq!(ids(), ["operator", "sam"]);
        assert_eq!(hub.read(requests).unwrap(), []);
    }

    /// GitHub's word on every commit asked about, or no connection; counts the questions.
    #[derive(Clone)]
    struct Gh {
        online: Arc<AtomicBool>,
        questions: Arc<AtomicUsize>,
    }

    impl CommandRunner for Gh {
        fn gh(&self, _: &Path, args: &[&str]) -> Result<Vec<u8>, CommandError> {
            self.questions.fetch_add(1, SeqCst);
            assert_eq!(args[1], "graphql");
            assert_eq!(args[5].matches("object(expression:").count(), 1, "one commit stands for the author");
            let answer = r#"{"data": {"repository": {"c0": {"author": {"user": {"login": "Kay-U", "name": "Kay",
                "avatarUrl": "https://avatars.githubusercontent.com/u/77?v=4"}}}}}}"#;
            if self.online.load(SeqCst) { Ok(answer.into()) } else { Err(CommandError::Failed) }
        }
        fn download_avatar(&self, _: &str) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn fifty_commits_by_one_unknown_author_are_one_question_and_none_is_lost_offline() {
        let dir = tempfile::tempdir().unwrap();
        let repos = ["one", "two"].map(|name| dir.path().join(name));
        for repo in &repos {
            let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).status().unwrap().success());
            git(&["init", "--quiet", &repo.display().to_string()]);
            let at = repo.display().to_string();
            git(&["-C", &at, "remote", "add", "origin", "https://github.com/acme/demo.git"]);
        }
        std::fs::create_dir_all(dir.path().join("cache/commits")).unwrap();
        std::fs::write(dir.path().join("cache/commits/0a.json"), "{}").unwrap();
        let gh = Gh { online: Arc::default(), questions: Arc::default() };
        let hub = Arc::new(Hub::open(&dir.path().join("hub.db")).unwrap());
        let profiles = Profiles::with_runner(dir.path().join("cache"), gh.clone());
        let engine = Engine::start(&hub, vec![Box::new(ProfileConnector::new(profiles))]).unwrap();
        let ask = |repo: &Path| {
            let commits = (0..50).map(|n| commit(&format!("{n:040x}"), "Kay@Example.test")).collect();
            let ask = ProfileAction::Ask { repo: repo.into(), ask: Ask::Authors { authors: commits } };
            hub.apply(&Actor::App, &ask).unwrap();
            let started = Instant::now();
            while !hub.read(requests).unwrap().is_empty() {
                assert!(started.elapsed() < Duration::from_secs(30), "the request wasn't answered");
                std::thread::sleep(Duration::from_millis(10));
            }
            hub.read(authors).unwrap()
        };

        // Offline: it's tried, nothing is made up, and it's asked again later.
        assert_eq!(ask(&repos[0]), []);
        assert_eq!(gh.questions.load(SeqCst), 1);
        assert!(!dir.path().join("cache/commits").exists());
        gh.online.store(true, SeqCst);
        let known = ask(&repos[0]);
        assert_eq!(gh.questions.load(SeqCst), 2);
        let github = GithubAuthor { login: "kay-u".into(), name: Some("Kay".into()), number: Some(77) };
        assert_eq!((known.len(), &known[0].email[..], &known[0].name[..]), (1, "kay@example.test", "Sam"));
        assert_eq!((known[0].github.as_ref(), known[0].picture.as_ref()), (Some(&github), None));
        // Known now, in any repo.
        assert_eq!((ask(&repos[0]), ask(&repos[1])), (known.clone(), known));
        assert_eq!(gh.questions.load(SeqCst), 2);
        engine.shutdown();
    }
}
