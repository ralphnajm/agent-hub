use std::io::Cursor;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;

type GhReply = dyn Fn(&[&str]) -> Option<Value> + Send + Sync;

#[derive(Clone)]
struct Fake {
    calls: Arc<Calls>,
    reply: Arc<GhReply>,
    avatar: Option<Vec<u8>>,
    failure: CommandError,
}

#[derive(Default)]
struct Calls {
    gh: Mutex<Vec<Vec<String>>>,
    avatars: Mutex<Vec<String>>,
}

impl Fake {
    fn new(reply: impl Fn(&[&str]) -> Option<Value> + Send + Sync + 'static) -> Self {
        Self { calls: Arc::default(), reply: Arc::new(reply), avatar: None, failure: CommandError::Failed }
    }

    fn with_avatar(mut self) -> Self {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(96, 96).write_to(&mut bytes, image::ImageFormat::Jpeg).unwrap();
        self.avatar = Some(bytes.into_inner());
        self
    }
}

impl CommandRunner for Fake {
    fn gh(&self, _repo_dir: &Path, args: &[&str]) -> Result<Vec<u8>, CommandError> {
        self.calls.gh.lock().unwrap().push(args.iter().map(|arg| (*arg).to_owned()).collect());
        serde_json::to_vec(&(self.reply)(args).ok_or(self.failure)?).map_err(|_| CommandError::Failed)
    }

    fn download_avatar(&self, url: &str) -> Option<Vec<u8>> {
        self.calls.avatars.lock().unwrap().push(url.to_owned());
        self.avatar.clone()
    }
}

fn run_git(repo: &Path, args: &[&str]) {
    let output = Command::new("git").arg("-C").arg(repo).args(args).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

fn repo(name: &str, email: &str, remote: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    run_git(dir.path(), &["init", "--quiet"]);
    run_git(dir.path(), &["config", "--local", "user.name", name]);
    run_git(dir.path(), &["config", "--local", "user.email", email]);
    run_git(dir.path(), &["remote", "add", "origin", remote]);
    dir
}

fn finish<T>(lookup: Lookup<T>) -> T {
    let mut profile = lookup.initial;
    while let Ok(update) = lookup.updates.recv_blocking() {
        profile = update;
    }
    profile
}

fn author(sha: &str, name: &str, email: &str) -> CommitAuthor {
    CommitAuthor { sha: sha.to_owned(), name: name.to_owned(), email: email.to_owned() }
}

fn age_record(path: &Path) {
    let mut entry: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(entry["version"], 1);
    entry["saved_at"] = json!(SystemTime::UNIX_EPOCH);
    std::fs::write(path, serde_json::to_vec(&entry).unwrap()).unwrap();
}

fn user(login: &str, name: Option<&str>, avatar_url: Option<&str>) -> Value {
    json!({ "login": login, "name": name, "avatar_url": avatar_url })
}

#[test]
fn operator_publishes_git_identity_while_gh_is_busy_and_caches_image() {
    let first = repo("Git Name", "git@example.test", "https://github.com/acme/demo.git");
    let second = repo("Another Name", "another@example.test", "https://git.example.test/acme/demo");
    let no_name = repo("", "", "https://github.com/acme/demo.git");
    let cache = tempfile::tempdir().unwrap();
    let (release, gh_gate) = mpsc::channel();
    let gh_gate = Mutex::new(gh_gate);
    let fake = Fake::new(move |args| {
        assert_eq!(args, ["api", "user", "--hostname", "github.com"]);
        gh_gate.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        Some(user("OctoCat", Some("GitHub Name"), Some("https://avatars.githubusercontent.com/u/42?v=4&s=200")))
    })
    .with_avatar();
    let profiles = Profiles::with_runner(cache.path(), fake.clone());

    let lookup = profiles.operator(first.path());
    assert!(matches!(lookup.initial.avatar, Avatar::Initials { .. }));
    let git = lookup.updates.recv_blocking().unwrap();
    assert_eq!(git.name, "Git Name");
    assert_eq!(git.email.as_deref(), Some("git@example.test"));
    assert_eq!(git.github_login, None);
    release.send(()).unwrap();
    let resolved = finish(lookup);
    let png = cache.path().join("avatars/octocat.png");
    assert_eq!(resolved.github_login.as_deref(), Some("octocat"));
    assert_eq!(resolved.github_status, GithubStatus::SignedIn);
    assert_eq!(resolved.avatar, Avatar::Image(png.clone()));
    assert_eq!(image::open(&png).unwrap().width(), 64);
    assert_eq!(fake.calls.avatars.lock().unwrap().as_slice(), ["https://avatars.githubusercontent.com/u/42?v=4&s=64"]);
    assert_eq!(profiles.operator(first.path()).initial, resolved);
    let another = finish(profiles.operator(second.path()));
    assert_eq!(another.name, "Another Name");
    assert_eq!(another.email.as_deref(), Some("another@example.test"));
    assert_eq!(another.avatar, resolved.avatar);
    let github_name = finish(profiles.operator(no_name.path()));
    assert_eq!(github_name.name, "GitHub Name");
    assert_eq!(github_name.email, None);
    assert_eq!(fake.calls.gh.lock().unwrap().len(), 1);
}

#[test]
fn operator_distinguishes_missing_cli_signed_out_and_unavailable() {
    let repo = repo("Git Name", "git@example.test", "https://github.com/acme/demo.git");
    for (failure, status) in [
        (CommandError::NotFound, GithubStatus::CliNotFound),
        (CommandError::NotSignedIn, GithubStatus::NotSignedIn),
        (CommandError::Failed, GithubStatus::Unavailable),
    ] {
        let cache = tempfile::tempdir().unwrap();
        let fake = Fake { failure, ..Fake::new(|_| None) };
        let profiles = Profiles::with_runner(cache.path(), fake.clone());
        let lookup = profiles.operator(repo.path());
        assert_eq!(lookup.initial.github_status, GithubStatus::Checking);
        let resolved = finish(lookup);
        assert_eq!(resolved.github_status, status);
        assert_eq!(resolved.github_login, None);
        assert!(fake.calls.avatars.lock().unwrap().is_empty());
    }
}

#[test]
fn refresh_rechecks_a_fresh_account_and_retries_a_failed_avatar() {
    let repo = repo("Git Name", "git@example.test", "https://github.com/acme/demo.git");
    let cache = tempfile::tempdir().unwrap();
    let fake = Fake::new(|_| Some(user("octocat", None, Some("https://avatars.githubusercontent.com/u/42"))));
    let profiles = Profiles::with_runner(cache.path(), fake.clone());
    let initial = finish(profiles.operator(repo.path()));
    assert_eq!(initial.github_status, GithubStatus::SignedIn);
    assert!(matches!(initial.avatar, Avatar::Initials { .. }));

    let recovered = Profiles::with_runner(cache.path(), fake.clone().with_avatar());
    let refreshed = finish(recovered.refresh_operator(repo.path()));
    assert_eq!(refreshed.github_status, GithubStatus::SignedIn);
    assert_eq!(refreshed.avatar, Avatar::Image(cache.path().join("avatars/octocat.png")));
    assert_eq!(fake.calls.gh.lock().unwrap().len(), 2);
    assert_eq!(fake.calls.avatars.lock().unwrap().len(), 2);
}

#[test]
fn stale_operator_and_avatar_survive_an_offline_restart() {
    let repo = repo("Git Name", "git@example.test", "https://github.com/acme/demo.git");
    let cache = tempfile::tempdir().unwrap();
    let fake =
        Fake::new(|_| Some(user("octocat", None, Some("https://avatars.githubusercontent.com/u/42")))).with_avatar();
    let online = Profiles::with_runner(cache.path(), fake);
    let original = finish(online.operator(repo.path()));
    age_record(&cache.path().join("operator.json"));
    let Avatar::Image(path) = &original.avatar else { panic!("expected downloaded image") };
    std::fs::File::options().write(true).open(path).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
    let offline_fake = Fake::new(|_| None);
    let offline = Profiles::with_runner(cache.path(), offline_fake.clone());
    assert_eq!(finish(offline.operator(repo.path())), original);
    assert_eq!(offline_fake.calls.gh.lock().unwrap().len(), 1);
    assert_eq!(offline_fake.calls.avatars.lock().unwrap().len(), 1);
}

/// Everyone known of `authors`, by address.
fn known(authors: &[GitAuthor]) -> HashMap<String, GitAuthor> {
    authors.iter().map(|author| (author.email.clone(), author.clone())).collect()
}

const DAY: i64 = 24 * 60 * 60;
const NOW: i64 = 1_800_000_000;

#[test]
fn each_address_is_asked_about_by_one_commit_and_noreply_ones_name_their_account() {
    let repo = repo("Git Name", "git@example.test", "git@github.com:Acme/DEMO.git");
    let cache = tempfile::tempdir().unwrap();
    let fake = Fake::new(|args| {
        assert!(args[5].contains(r#"repository(owner: "acme", name: "demo")"#));
        assert_eq!(args[5].matches("object(expression:").count(), 2);
        assert!(args[5].contains(r#"c0: object(expression: "aaaa")"#));
        assert!(args[5].contains(r#"c1: object(expression: "bbbb")"#));
        Some(json!({"data": {"repository": {
            "c0": {"author": {"user": {"login": "Ada", "avatarUrl": "https://avatars.githubusercontent.com/u/10?s=64&v=4"}}},
            "c1": {"author": {"user": null}}
        }}}))
    }).with_avatar();
    let commits = [
        author("XX", "Build Bot", "12345+Build[bot]@users.noreply.github.com"),
        author("bbbc", "other", "other@example.test"),
        author("aaaa", "Ada Commit", "ada@example.test"),
        author("bbbb", "Other Person", "Other@Example.test"),
        author("cccc", "Legacy", "legacy@users.noreply.github.com"),
        author("dddd", "Nobody", ""),
        // No commit to ask with.
        author("--all", "Odd", "odd@example.test"),
    ];
    let profiles = Profiles::with_runner(cache.path(), fake.clone());
    let out = profiles.authors(repo.path(), &commits, &HashMap::new(), NOW);
    let of = |out: &[GitAuthor]| -> Vec<_> {
        out.iter()
            .map(|a| (a.email.clone(), a.github.as_ref().map(|github| (github.login.clone(), github.number))))
            .collect()
    };
    let expected = [
        ("12345+build[bot]@users.noreply.github.com", Some(("build[bot]", Some(12_345)))),
        ("ada@example.test", Some(("ada", Some(10)))),
        ("legacy@users.noreply.github.com", Some(("legacy", None))),
        ("other@example.test", None),
    ];
    let expected = expected.map(|(email, github)| (email.to_owned(), github.map(|(login, n)| (login.to_owned(), n))));
    assert_eq!(of(&out), expected);
    assert_eq!((out[1].name.as_str(), out[1].asked_at), ("Ada Commit", NOW));
    assert_eq!(out[1].picture, Some(cache.path().join("avatars/ada.png")));
    assert_eq!((out[3].name.as_str(), &out[3].picture), ("Other Person", &None));
    assert_eq!(fake.calls.gh.lock().unwrap().len(), 1);
    let mut avatar_urls = fake.calls.avatars.lock().unwrap().clone();
    avatar_urls.sort();
    assert_eq!(
        avatar_urls,
        [
            "https://avatars.githubusercontent.com/u/10?s=64",
            "https://avatars.githubusercontent.com/u/12345?s=64",
            "https://github.com/legacy.png?s=64",
        ]
    );

    // Not again today.
    let offline = Fake::new(|_| None);
    let restarted = Profiles::with_runner(cache.path(), offline.clone());
    assert_eq!(restarted.authors(repo.path(), &commits, &known(&out), NOW + DAY - 1), []);
    // Tomorrow, only about who has no account yet; offline, the others keep what they have.
    let next = restarted.authors(repo.path(), &commits, &known(&out), NOW + DAY);
    let kept: Vec<GitAuthor> = out[..3].iter().cloned().map(|a| GitAuthor { asked_at: NOW + DAY, ..a }).collect();
    assert_eq!(next, kept);
    let calls = offline.calls.gh.lock().unwrap();
    assert_eq!((calls.len(), calls[0][5].matches("object(expression:").count()), (1, 1));
    assert!(offline.calls.avatars.lock().unwrap().is_empty());
}

#[test]
fn a_known_accounts_picture_is_fetched_again_the_next_day_without_asking() {
    let repo = repo("Git Name", "git@example.test", "https://github.com/acme/demo.git");
    let cache = tempfile::tempdir().unwrap();
    let fake = Fake::new(|_| None).with_avatar();
    let profiles = Profiles::with_runner(cache.path(), fake.clone());
    // Brought over from before, two addresses of one account.
    let ada = |email: &str| GitAuthor {
        github: Some(GithubAuthor { login: "ada".into(), name: None, number: None }),
        ..GitAuthor::new(email).unwrap()
    };
    let known = known(&[ada("ada@example.test"), ada("ada@home.test")]);
    let commits = [author("aaaa", "Ada", "ada@example.test"), author("bbbb", "Ada", "ada@home.test")];
    let out = profiles.authors(repo.path(), &commits, &known, NOW);
    let png = cache.path().join("avatars/ada.png");
    assert!(out.len() == 2 && out.iter().all(|author| author.picture.as_ref() == Some(&png)));
    std::fs::File::options().write(true).open(&png).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
    profiles.authors(repo.path(), &commits, &known, NOW);
    assert_eq!(*fake.calls.avatars.lock().unwrap(), ["https://github.com/ada.png?s=64"; 2]);
    assert!(fake.calls.gh.lock().unwrap().is_empty());
}

#[test]
fn authors_are_asked_about_in_bounded_batches_and_an_error_leaves_theirs_unknown() {
    let repo = repo("Git Name", "git@example.test", "ssh://git@ssh.github.com:443/acme/demo.git");
    let cache = tempfile::tempdir().unwrap();
    let fake = Fake::new(|args| {
        (args[5].contains(r#"c0: object(expression: "0019")"#)).then(|| {
            json!({
                "data": {"repository": {"c0": {"author": {"user": {"login": "octocat"}}}, "c1": null}},
                "errors": [{"message": "Temporary error", "path": ["repository", "c1"]}]
            })
        })
    });
    let commits: Vec<_> =
        (0..27).map(|i| author(&format!("{i:04x}"), "Name", &format!("a{i:02}@example.test"))).collect();
    let profiles = Profiles::with_runner(cache.path(), fake.clone());
    let out = profiles.authors(repo.path(), &commits, &HashMap::new(), NOW);
    assert_eq!(out.iter().map(|author| author.email.as_str()).collect::<Vec<_>>(), ["a25@example.test"]);
    assert_eq!(out[0].github.as_ref().unwrap().login, "octocat");
    let calls = fake.calls.gh.lock().unwrap();
    let sizes: Vec<_> = calls.iter().map(|args| args[5].matches("object(expression:").count()).collect();
    assert_eq!(sizes, [25, 2]);
}

#[test]
fn nobody_is_asked_about_in_a_repo_that_is_not_on_github() {
    let repo = repo("Git Name", "git@example.test", "https://github.com.example.test/acme/demo");
    let cache = tempfile::tempdir().unwrap();
    let fake = Fake::new(|_| None);
    let profiles = Profiles::with_runner(cache.path(), fake.clone());
    let commits =
        [author("aaaa", "Eva Doe", "a@example.test"), author("cccc", "Jane", "123+jane@users.noreply.github.com")];
    assert_eq!(profiles.authors(repo.path(), &commits, &HashMap::new(), NOW), []);
    assert!(fake.calls.gh.lock().unwrap().is_empty());
    assert!(fake.calls.avatars.lock().unwrap().is_empty());
}

#[test]
fn initials_of_a_commit_author_without_a_profile_match_the_resolved_ones() {
    // What the Overview shows for a commit nothing resolved yet: the same circle the connector would give.
    let direct = initials("Éva von Berg", "a@Example.test");
    assert_eq!(direct, initials("Éva von Berg", "a@example.test"));
    let Avatar::Initials { text, .. } = direct else { panic!("expected initials") };
    assert_eq!(text, "ÉB");
}

#[test]
fn an_accounts_picture_is_fetched_once_and_a_new_address_is_a_new_file() {
    let cache = tempfile::tempdir().unwrap();
    let fake = Fake::new(|_| None).with_avatar();
    let profiles = Profiles::with_runner(cache.path(), fake.clone());
    let url = "https://avatars.githubusercontent.com/u/42?v=4";
    let first = profiles.picture("U_42", url).unwrap();
    assert!(first.is_file());
    assert_eq!(profiles.picture("U_42", url), Some(first.clone()));
    assert_eq!(*fake.calls.avatars.lock().unwrap(), ["https://avatars.githubusercontent.com/u/42?v=4&s=64"]);
    assert_ne!(profiles.picture("U_42", "https://avatars.githubusercontent.com/u/42?v=5"), Some(first.clone()));
    assert_ne!(profiles.picture("U_43", url), Some(first));
    // Only GitHub's own, and nothing through its API.
    assert_eq!(profiles.picture("U_42", "https://example.test/u/42"), None);
    assert_eq!(fake.calls.avatars.lock().unwrap().len(), 3);
    assert!(fake.calls.gh.lock().unwrap().is_empty());
}

#[test]
fn a_picture_that_cannot_be_fetched_is_not_asked_for_again_at_once() {
    let cache = tempfile::tempdir().unwrap();
    let fake = Fake::new(|_| None);
    let profiles = Profiles::with_runner(cache.path(), fake.clone());
    let url = "https://avatars.githubusercontent.com/u/42?v=4";
    assert_eq!((profiles.picture("U_42", url), profiles.picture("U_42", url)), (None, None));
    assert_eq!(fake.calls.avatars.lock().unwrap().len(), 1);
}
