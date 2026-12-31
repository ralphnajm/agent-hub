use std::fs;
use std::path::PathBuf;

use ar_data::{Action, Tx};
use ar_store::thread_data::{ThreadAction, repo_key};
use ar_store::threads::ThreadState;
use serde_json::json;

use super::*;

struct Fixture {
    dir: tempfile::TempDir,
    backup: PathBuf,
}

struct AddBot;

impl Action for AddBot {
    fn name(&self) -> &'static str {
        "test.bot"
    }
    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        let bot = json!({ "version": 3, "id": "hubie", "name": "Hubie", "agent": "hub", "thread": "t", "created": 1 });
        tx.put(&serde_json::from_value::<Bot>(bot).unwrap());
        Ok(())
    }
}

/// A backup of a bot at work, made in one data folder, and another that's empty.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    let home = old.join("bots").join("hubie");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("instructions.md"), "Look after it").unwrap();
    let attached = old.join(THREADS).join(repo_key(&home)).join("t.scratch/attachments");
    fs::create_dir_all(&attached).unwrap();
    fs::write(attached.join("a.png"), "attached").unwrap();
    fs::create_dir_all(dir.path().join("backups")).unwrap();
    let hub = Hub::open(&old.join(DATABASE)).unwrap();
    let meta = json!({ "id": "t", "agent": "hub", "title": "Hubie", "created": 1, "updated": 1, "state": "running" });
    let create = ThreadAction::Create { repo: home, meta: serde_json::from_value(meta).unwrap() };
    hub.apply(&Actor::App, &create).unwrap();
    hub.apply(&Actor::App, &AddBot).unwrap();
    super::super::make(&hub, &old, &dir.path().join("backups"), Some("sesame"), false).unwrap();
    let backup = hub.read(ar_store::backups::read).unwrap().last.unwrap().file;
    fs::create_dir_all(dir.path().join("new")).unwrap();
    Fixture { dir, backup }
}

impl Fixture {
    fn new_data(&self) -> PathBuf {
        self.dir.path().join("new")
    }

    fn stage(&self) {
        stage_in(&self.new_data().join(STAGED), &self.backup, Some("sesame")).unwrap();
    }
}

#[test]
fn a_backup_takes_the_place_of_the_empty_data_wherever_the_app_stops() {
    let fixture = fixture();
    let data = fixture.new_data();
    assert!(put_in(&data).unwrap().is_none());
    // The app's own empty data, open once, with its log beside it.
    drop(Hub::open(&data.join(DATABASE)).unwrap());
    fs::write(data.join("hub.db-wal"), "of the empty one").unwrap();
    fs::create_dir_all(data.join("bots/empty")).unwrap();
    fixture.stage();
    // Stopped after one part was put in place.
    let staged = data.join(STAGED);
    fs::remove_dir_all(data.join("bots")).unwrap();
    fs::rename(staged.join("bots"), data.join("bots")).unwrap();
    let manifest = put_in(&data).unwrap().unwrap();
    assert!(!staged.exists() && !data.join("hub.db-wal").exists());
    // Stopped before it was put to rest: the next start still knows.
    assert_eq!(put_in(&data).unwrap(), Some(manifest.clone()));

    let hub = Hub::open(&data.join(DATABASE)).unwrap();
    assert!(!is_offered(&hub));
    settle_in(&hub, &manifest, &data).unwrap();
    assert!(put_in(&data).unwrap().is_none());
    let thread = hub.read(|read| read.get::<StoredThread>("t")).unwrap().unwrap();
    let key = repo_key(&data.join("bots").join("hubie"));
    assert_eq!((thread.meta.state, &thread.repo_key), (ThreadState::Paused, &key));
    assert_eq!(fs::read_to_string(data.join("bots/hubie/instructions.md")).unwrap(), "Look after it");
    let attached = data.join(THREADS).join(key).join("t.scratch/attachments/a.png");
    assert_eq!(fs::read_to_string(attached).unwrap(), "attached");
}

#[test]
fn what_was_unpacked_only_in_part_is_removed_and_never_used() {
    let fixture = fixture();
    let data = fixture.new_data();
    fixture.stage();
    fs::remove_file(data.join(STAGED).join(READY)).unwrap();
    assert!(put_in(&data).unwrap().is_none());
    assert!(!data.join(STAGED).exists() && !data.join(DATABASE).exists());
}

#[test]
fn a_wrong_password_or_a_database_that_isnt_one_stages_nothing() {
    let fixture = fixture();
    let staged = fixture.new_data().join(STAGED);
    assert_eq!(stage_in(&staged, &fixture.backup, Some("open")), Err(Failure::WrongPassword));
    let run = ar_backup::Run { stop: &|| false, room: None };
    let file = fixture.dir.path().join("odd");
    let database = fixture.dir.path().join("text");
    fs::write(&database, "not a database").unwrap();
    let sources = [ar_backup::Source { path: database, name: DATABASE.into(), needed: true }];
    let mut manifest = Manifest { format: 1, app: "9.9.9".into(), schema: 1, at: 1, data_dir: "/d".into() };
    ar_backup::write(&file, &manifest, &sources, None, run).unwrap();
    assert_eq!(stage_in(&staged, &file, None), Err(Failure::Damaged));
    manifest.schema = ar_data::migrate::latest() + 1;
    ar_backup::write(&file, &manifest, &sources, None, run).unwrap();
    assert_eq!(stage_in(&staged, &file, None), Err(Failure::Newer("9.9.9".into())));
    assert!(!staged.join(READY).exists());
}

#[test]
fn only_an_empty_app_offers_it() {
    let hub = Hub::in_memory().unwrap();
    assert!(is_offered(&hub));
    hub.apply(&Actor::App, &AddBot).unwrap();
    assert!(!is_offered(&hub));
}
