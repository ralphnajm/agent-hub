//! Whose code it is by its source, that the user's word is for one commit and only theirs to give, and where it runs.

use ar_data::Hub;
use ar_repo::files::{Changes, WorkspaceInfo};
use ar_store::git_data::GitAction;
use ar_store::processes::{ProcessAction, Status};
use serde_json::json;

use super::*;
use crate::model::{MergeCommit, PullRequestSnapshot};
use crate::people::PersonAccount;
use crate::pull_request::{HostedPullRequest, PullRequestStatus};
use crate::pull_request_git::Tip;

#[derive(Debug)]
struct Put<T>(T);
impl<T: Entity + std::fmt::Debug + Send + Sync> Action for Put<T> {
    fn name(&self) -> &'static str {
        "test.put"
    }
    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        tx.put(&self.0);
        Ok(())
    }
}

fn put(hub: &Hub, entity: impl Entity + std::fmt::Debug + Send + Sync + 'static) {
    hub.apply(&DataActor::App, &Put(entity)).unwrap();
}

/// The work at `commit` by those with these addresses, in a repo the user commits to as `me@example.com`.
fn made(commit: &str, emails: &[&str]) -> Makers {
    let maker = |email: &&str| Maker { name: email.split('@').next().unwrap().into(), email: (*email).into() };
    let people = emails.iter().map(maker).collect();
    Makers { commit: commit.into(), people, all: true, own: Some("me@example.com".into()) }
}

fn local(id: u64) -> PullRequest {
    let mut review: PullRequest = serde_json::from_value(json!({
        "id": format!("r{id}"), "title": "Round once", "repo": "/work/shop", "on": {"type": "unlinked"},
        "created_by": {"type": "operator"}, "created": 1, "updated": 1,
    }))
    .unwrap();
    review.request.snapshot = Some(PullRequestSnapshot {
        head: "h1".into(),
        branch: Some("round".into()),
        base_branch: Some("main".into()),
        ..PullRequestSnapshot::default()
    });
    review
}

/// One on GitHub by `author`, with its commits in `from`.
fn hosted(author: Actor, from: Option<&str>) -> PullRequest {
    let mut review = local(7);
    review.id = PullRequestId::hosted(7);
    review.created_by = author;
    review.remote = serde_json::from_value(json!({
        "host": "github", "connection": "github", "id": "PR_7", "key": "shop#7", "scope": "me-gh/shop",
    }))
    .unwrap();
    review.request.hosted = Some(HostedPullRequest {
        number: 7,
        draft: false,
        checks: crate::pull_request::PullRequestChecks::None,
        checks_head: None,
        checks_unreported: false,
        checks_truncated: false,
        head_repo: from.map(str::to_owned),
        in_scope: true,
    });
    review
}

fn ada() -> Actor {
    Actor::Person { id: "ada".into() }
}

fn hub() -> Hub {
    let hub = Hub::in_memory().unwrap();
    let mut operator = Person::operator();
    let account = PersonAccount { login: Some("Me-GH".into()), ..PersonAccount::new("1") };
    operator.learn(Host::Github, PersonAccount { email: Some("Me@Home.example".into()), ..account });
    put(&hub, operator);
    hub
}

fn said(hub: &Hub, makers: &Makers, of: Option<&PullRequest>) -> String {
    match hub.read(|read| whose(read, makers, of)).unwrap() {
        Whose::Yours => "yours".into(),
        Whose::Theirs(Theirs::Party(Party::Person { id } | Party::Bot { id })) => id,
        Whose::Theirs(Theirs::Maker(maker)) => maker.name,
        Whose::Unclear => "unclear".into(),
    }
}

#[test]
fn whose_code_it_is_comes_from_its_commits_and_whose_pull_request_it_is() {
    let hub = hub();
    let mine = made("h1", &["me@example.com"]);
    // On this computer: by who wrote and committed it, any address of the user's in any case.
    assert_eq!(said(&hub, &mine, Some(&local(1))), "yours");
    assert_eq!(said(&hub, &made("h1", &[]), None), "yours", "nothing the main branch doesn't have");
    let own = ["ME@example.com", "me@home.example", "12+me-gh@users.noreply.github.com"];
    assert_eq!(said(&hub, &made("h1", &own), None), "yours");
    assert_eq!(said(&hub, &made("h1", &["me@example.com", "eve@example.com"]), Some(&local(1))), "eve");
    assert_eq!(said(&hub, &made("h1", &["12+eve@users.noreply.github.com"]), None), "12+eve");
    assert_eq!(said(&hub, &made("h1", &[""]), None), "", "it names nobody");
    // An address GitHub says is the user's.
    let mut old = GitAuthor::new("old@example.com").unwrap();
    assert_eq!(said(&hub, &made("h1", &["old@example.com"]), None), "old");
    old.github = Some(crate::GithubAuthor { login: "me-gh".into(), name: None, number: None });
    put(&hub, old);
    assert_eq!(said(&hub, &made("h1", &["old@example.com"]), None), "yours");
    // Not everyone is known.
    assert_eq!(said(&hub, &Makers { all: false, ..mine.clone() }, None), "unclear");
    // On GitHub: the user's own, from the repository or a fork of theirs.
    for from in ["Me-GH/shop", "me-gh/shop-fork"] {
        assert_eq!(said(&hub, &mine, Some(&hosted(Actor::Operator, Some(from)))), "yours", "{from}");
    }
    for from in [None, Some("eve/shop")] {
        assert_eq!(said(&hub, &mine, Some(&hosted(Actor::Operator, from))), "unclear", "{from:?}");
    }
    // Someone else's is theirs, whatever its commits say of themselves.
    let theirs = hosted(ada(), Some("me-gh/shop"));
    assert_eq!(said(&hub, &mine, Some(&theirs)), "ada");
    // Also as it's found checked out somewhere, or asked about again here.
    put(&hub, theirs);
    assert_eq!(said(&hub, &mine, None), "ada");
    assert_eq!(said(&hub, &mine, Some(&local(1))), "ada");
    assert_eq!(said(&hub, &made("h2", &["me@example.com"]), None), "yours");
}

/// What git read of pull request `review` at `commit`, made by `emails`.
fn read_at(hub: &Hub, review: &PullRequest, commit: &str, emails: &[&str]) {
    let mut git = PullRequestGit::new(review.id, 1);
    git.head = Some(Tip { branch: "round".into(), commit: commit.into() });
    git.makers = Some(made(commit, emails));
    git.starts = vec![start::Found { name: None, command: "npm run dev".into() }];
    let change = |path: &str| {
        serde_json::from_value(json!({
            "path": path, "kind": "Modified", "additions": 4, "deletions": 0, "blob": "b",
        }))
        .unwrap()
    };
    git.files = vec![change("package.json"), change("src/a.ts")];
    put(hub, git);
}

fn run(hub: &Hub, of: &Of, agree: bool) -> RunApp {
    let state = hub.read(|read| state(read, of)).unwrap();
    let agreed = agree.then(|| state.asks().unwrap().commit.clone());
    RunApp { command: state.found.unwrap().remove(0), place: state.place.unwrap(), agreed }
}

#[test]
fn someone_elses_code_is_asked_about_at_every_new_commit() {
    let hub = hub();
    let theirs = hosted(ada(), Some("ada/shop"));
    put(&hub, theirs.clone());
    let of = Of::PullRequest(theirs.id);
    let shown = || hub.read(|read| state(read, &of)).unwrap();
    assert_eq!(shown().off.as_deref(), Some("Its commits are being read"));
    read_at(&hub, &theirs, "h1", &["ada@example.com"]);
    let asked = shown().asks().cloned().unwrap();
    assert_eq!((asked.commit.as_str(), asked.whose), ("h1", Whose::Theirs(Theirs::Party(ada().party().unwrap()))));
    assert_eq!(asked.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(), ["package.json"]);
    let checked = |commit: &str| {
        let makers = made(commit, &["ada@example.com"]);
        hub.read(|read| check(read, &makers, Some("q7"))).unwrap().is_ok()
    };
    assert!(!checked("h1"));
    // Started without a word on it, it's still not agreed to.
    hub.apply(&DataActor::Operator, &run(&hub, &of, false)).unwrap();
    assert!(shown().asks().is_some() && !checked("h1"));
    hub.apply(&DataActor::Operator, &run(&hub, &of, true)).unwrap();
    assert!(shown().asks().is_none() && checked("h1"));
    // New commits are other code.
    read_at(&hub, &theirs, "h2", &["ada@example.com"]);
    assert_eq!(shown().asks().unwrap().commit, "h2");
    assert!(!checked("h2") && checked("h1"));
}

#[test]
fn only_the_user_agrees() {
    let hub = hub();
    let theirs = hosted(ada(), Some("ada/shop"));
    put(&hub, theirs.clone());
    read_at(&hub, &theirs, "h1", &["ada@example.com"]);
    let of = Of::PullRequest(theirs.id);
    let agree = run(&hub, &of, true);
    let others = [
        DataActor::Agent { thread: "t".into() },
        DataActor::Bot { id: "hubie".into() },
        DataActor::App,
        DataActor::Connector { name: processes::CONNECTOR.into() },
    ];
    for actor in others {
        assert!(hub.apply(&actor, &agree).is_err(), "{actor:?}");
        assert!(hub.apply(&actor, &RunApp { agreed: None, ..agree.clone() }).is_err(), "{actor:?}");
    }
    let agreed = || hub.read(|read| read.filter::<AgreedCode>("1", &[])).unwrap().len();
    assert_eq!(agreed(), 0);
    assert_eq!(hub.read(processes::all).unwrap(), []);
    hub.apply(&DataActor::Operator, &agree).unwrap();
    assert_eq!(agreed(), 1);
}

#[test]
fn a_pull_request_runs_in_its_agents_folder_while_that_has_its_branch() {
    let hub = hub();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_path_buf();
    let thread = crate::ThreadRef { repo: "/work/shop".into(), id: "t".into() };
    let review = PullRequest { requester: Some(thread), ..local(1) };
    put(&hub, review.clone());
    let meta = serde_json::from_value(json!({
        "id": "t", "agent": "claude", "title": "t", "created": 1, "updated": 1, "state": "idle", "workspace": folder,
    }))
    .unwrap();
    hub.apply(&DataActor::App, &ar_store::thread_data::ThreadAction::Save { repo: "/work/shop".into(), meta }).unwrap();
    read_at(&hub, &review, "h1", &["me@example.com"]);
    let of = Of::PullRequest(review.id);
    let shown = || hub.read(|read| state(read, &of)).unwrap();
    let copy = Some(CopyOf { review: "r1".into(), commit: "h1".into() });
    assert_eq!(hub.read(|read| folder_to_read(read, review.id)).unwrap().as_ref(), Some(&folder));
    assert_eq!(shown().place.unwrap().copy, copy, "nothing says what the folder has");
    let has = |branch: &str| {
        let info = WorkspaceInfo {
            folder: folder.clone(),
            root: Some(folder.clone()),
            worktree_of: Some("/work/shop".into()),
            branch: Some(branch.into()),
            base_branch: Some("main".into()),
        };
        let state = GitState {
            folder: folder.clone(),
            info,
            changes: Changes::default(),
            git_dir: None,
            branches: Vec::new(),
            makers: Some(made("h9", &["me@example.com"])),
            removal: None,
            at: 1,
        };
        let connector = DataActor::Connector { name: ar_store::git_data::CONNECTOR.into() };
        hub.apply(&connector, &GitAction::Read { state: Box::new(state), asked_at: 1 }).unwrap();
    };
    has("round");
    let place = shown().place.unwrap();
    assert_eq!((place.folder.as_path(), place.thread.as_str(), place.copy), (folder.as_path(), "t", None));
    assert_eq!(shown().code.unwrap().commit, "h9", "what the folder has, which may be ahead");
    has("other");
    let place = shown().place.unwrap();
    assert_eq!((place.thread.as_str(), place.copy), ("", copy.clone()));
    assert!(place.folder.ends_with("apps/shop-r1"));
    // What runs in the folder made for it is still shown once its agent has the branch.
    hub.apply(&DataActor::Operator, &run(&hub, &of, false)).unwrap();
    has("round");
    assert_eq!(shown().place.unwrap().copy, copy);
    // Over, there's nothing to run but what its agent's folder still has.
    has("other");
    hub.apply(&DataActor::Operator, &ProcessAction::Stop { id: "p1".into() }).unwrap();
    put(&hub, PullRequest { status: PullRequestStatus::Closed, ..review });
    assert_eq!((shown().place, shown().off.as_deref()), (None, Some("Nothing to run: it's closed")));
}

#[test]
fn the_folder_made_for_one_is_let_go_once_its_over() {
    let hub = hub();
    let review = local(1);
    put(&hub, review.clone());
    read_at(&hub, &review, "h1", &["me@example.com"]);
    let place = run(&hub, &Of::PullRequest(review.id), false).place;
    let copy = WorkCopy { review: review.id, folder: place.folder.clone(), commit: "h1".into() };
    let by = |name: &str| DataActor::Connector { name: name.into() };
    let made = CopyAction::Made { copy: copy.clone(), moved: true };
    assert!(hub.apply(&DataActor::Operator, &made).is_err());
    put(&hub, AppFolder { folder: place.folder, made: None, port: 21_000, ready: Some("npm install".into()) });
    hub.apply(&by(processes::CONNECTOR), &made).unwrap();
    assert_eq!(hub.read(apps::folders).unwrap()[0].ready, None, "its code is new, so what runs first does again");
    hub.apply(&DataActor::Operator, &run(&hub, &Of::PullRequest(review.id), false)).unwrap();
    assert_eq!(hub.read(over).unwrap(), []);
    let mut merged = PullRequest { status: PullRequestStatus::Closed, ..review };
    merged.request.merged = Some(MergeCommit { commit: "m".into(), subject: "s".into(), at: 2 });
    put(&hub, merged);
    assert_eq!(hub.read(over).unwrap(), std::slice::from_ref(&copy));
    hub.apply(&by(SWEEP), &CopyAction::Stop { copy: copy.clone() }).unwrap();
    assert_eq!(hub.read(processes::all).unwrap()[0].status, Status::Exited);
    hub.apply(&by(SWEEP), &CopyAction::Removed { copy }).unwrap();
    assert_eq!((hub.read(over).unwrap().len(), hub.read(apps::folders).unwrap().len()), (0, 0));
}
