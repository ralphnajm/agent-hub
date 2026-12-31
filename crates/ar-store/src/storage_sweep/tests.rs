// Empty checks read best as checks, and rows as values.
#![allow(clippy::assert_is_empty, clippy::needless_pass_by_value)]

use std::fs;

use ar_agents::transcript::Item;
use ar_data::Hub;
use serde_json::json;

use super::*;
use crate::thread_data::{ThreadAction, TranscriptAction};

const DAY: i64 = 86_400;
const NOW: i64 = 100 * DAY;
const REPO: &str = "/work/demo";

fn old() -> Facts {
    Facts { tickets: vec![Some(NOW - WAIT)], active: NOW - WAIT, ..Facts::default() }
}

#[test]
fn a_pad_goes_only_when_every_condition_holds() {
    let says = |facts: Facts| verdict(&facts, NOW);
    assert_eq!(says(old()), Verdict::Clean, "14 days to the second");
    assert_eq!(says(Facts { bot: true, ..old() }), Verdict::Keep(Reason::Bot));
    assert_eq!(says(Facts { tickets: vec![], ..old() }), Verdict::Keep(Reason::NoTicket));
    assert_eq!(says(Facts { tickets: vec![None], ..old() }), Verdict::Keep(Reason::Open), "open, or reopened");
    let two = |last| Facts { tickets: vec![Some(NOW - 50 * DAY), last], ..old() };
    assert_eq!(says(two(None)), Verdict::Keep(Reason::Open), "one of two is open");
    assert_eq!(says(two(Some(NOW - DAY))), Verdict::Keep(Reason::Recent), "the last of them counts");
    assert_eq!(says(Facts { tickets: vec![Some(NOW - WAIT + 1)], ..old() }), Verdict::Keep(Reason::Recent));
    assert_eq!(says(Facts { active: NOW - WAIT + 1, ..old() }), Verdict::Keep(Reason::Recent), "used since");
    assert_eq!(says(Facts { busy: true, ..old() }), Verdict::Keep(Reason::Busy));
    assert_eq!(says(Facts { named: true, ..old() }), Verdict::Keep(Reason::Named));
}

/// Writes any row, as the app's domains do.
struct Row(&'static str, serde_json::Value);

impl Action for Row {
    fn name(&self) -> &'static str {
        "test.row"
    }
    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        ar_data::data_migrations::EntityRow { id: "row".into(), body: self.1.clone() }.put(tx, self.0);
        Ok(())
    }
}

fn stored(value: serde_json::Value) -> StoredThread {
    let mut body = json!({ "repo_key": repo_key(Path::new(REPO)), "id": "1a2b-3c-4", "agent": "hub", "title": "Fix it",
        "created": 1, "updated": 1, "state": "idle" });
    body.as_object_mut().unwrap().extend(value.as_object().unwrap().clone());
    serde_json::from_value(body).unwrap()
}

#[test]
fn a_thread_that_works_or_waits_is_busy_and_a_bots_home_is_a_bots() {
    let hub = Hub::in_memory().unwrap();
    let bot = json!({ "version": 3, "id": "ada", "name": "Ada", "agent": "hub", "thread": "9f-1-0", "created": 1 });
    hub.apply(&Actor::App, &Row(Bot::KIND, bot)).unwrap();
    let homes = Path::new("/data/bots");
    let of = |thread: &StoredThread| {
        hub.read(|read| {
            let bots = BotChats::read(read, homes)?;
            facts(read, thread, Path::new("/pads/1a2b-3c-4.scratch"), vec![], &bots, &Mentions::default())
        })
        .unwrap()
    };
    assert_eq!(of(&stored(json!({}))), Facts { active: 1, ..Facts::default() });
    assert_eq!(of(&stored(json!({ "finished_at": 9 }))).active, 9);
    for state in ["running", "paused", "retrying"] {
        assert!(of(&stored(json!({ "state": state }))).busy, "{state}");
    }
    assert!(of(&stored(json!({ "resume_on_start": true }))).busy);
    assert!(of(&stored(json!({ "id": "9f-1-0" }))).bot, "its chat");
    assert!(of(&stored(json!({ "repo_key": repo_key(&homes.join("ada")) }))).bot, "another chat in its home");

    let process = json!({ "id": "p1", "thread": "other", "command": "x", "folder": "/pads/1a2b-3c-4.scratch/app",
        "status": "running", "started": 1, "run": 1, "by": "operator" });
    hub.apply(&Actor::App, &Row("process", process)).unwrap();
    assert!(of(&stored(json!({}))).busy, "a process of another thread runs in it");
}

fn mentioned(hub: &Hub, mentions: &mut Mentions, folders: &[PathBuf]) -> bool {
    hub.read(|read| mentions.update(read, folders)).unwrap();
    mentions.name("1a2b-3c-4")
}

#[test]
fn whatever_names_a_pad_counts_but_not_what_only_works_in_it() {
    let path = "see /home/x/threads/00ff/1a2b-3c-4.scratch/report.zip";
    for kind in
        ["task", "task_entry", "review", "doc_version", "project", "automation", "thread_queue", "thread_draft", "new"]
    {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Row(kind, json!({ "text": path }))).unwrap();
        assert!(mentioned(&hub, &mut Mentions::default(), &[]), "{kind}");
    }
    for kind in ["git_state", "worktree_removal", "review_git"] {
        let hub = Hub::in_memory().unwrap();
        hub.apply(&Actor::App, &Row(kind, json!({ "folder": path }))).unwrap();
        assert!(!mentioned(&hub, &mut Mentions::default(), &[]), "{kind}");
    }
}

#[test]
fn a_pad_is_found_however_its_path_is_written() {
    let hub = Hub::in_memory().unwrap();
    for text in [
        "\n1a2b-3c-4.scratch",
        "C:\\threads\\1a2b-3c-4.scratch\\a",
        "file:///t%2F1a2b-3c-4.scratch",
        "`1a2b-3c-4.scratch`",
    ] {
        hub.apply(&Actor::App, &Row("task", json!({ "text": text }))).unwrap();
        assert!(mentioned(&hub, &mut Mentions::default(), &[]), "{text}");
    }
    hub.apply(&Actor::App, &Row("task", json!({ "text": "1a2b-3c-41.scratch, 1a2b-3c-4 and a .scratch" }))).unwrap();
    assert!(!mentioned(&hub, &mut Mentions::default(), &[]), "another's");
}

#[test]
fn a_ticket_that_tells_its_thread_of_its_pad_doesnt_name_it() {
    let hub = Hub::in_memory().unwrap();
    let told = format!("Task AH-1: Index\n\n{SCRATCH_PAD}/home/a user/00ff/1a2b-3c-4.scratch\n\nWork in the worktree");
    hub.apply(&Actor::App, &Row("task", json!({ "text": told }))).unwrap();
    assert!(!mentioned(&hub, &mut Mentions::default(), &[]));
    // What's said of it besides counts.
    let more = format!("{told}. The shots are in 1a2b-3c-4.scratch/shots");
    hub.apply(&Actor::App, &Row("task", json!({ "text": more }))).unwrap();
    assert!(mentioned(&hub, &mut Mentions::default(), &[]));
}

#[test]
fn a_message_names_a_pad_and_a_tool_call_doesnt() {
    let hub = Hub::in_memory().unwrap();
    let meta = stored(json!({ "id": "other" })).meta;
    hub.apply(&Actor::App, &ThreadAction::Create { repo: REPO.into(), meta }).unwrap();
    let text = "/t/1a2b-3c-4.scratch/run.sh";
    let say = |index: usize, item: serde_json::Value| {
        let item: Item = serde_json::from_value(item).unwrap();
        let connector = Actor::Connector { name: "hub".into() };
        hub.apply(
            &connector,
            &TranscriptAction::Write { thread: "other".into(), items: vec![(index, item)], entries: vec![] },
        )
        .unwrap();
    };
    let mut mentions = Mentions::default();
    say(0, json!({ "type": "tool", "id": "1", "name": "Bash", "kind": "run", "summary": text, "status": "done" }));
    assert!(!mentioned(&hub, &mut mentions, &[]));
    // Said since the pads were looked at: heard of by the check before one goes.
    say(1, json!({ "type": "agent", "text": text }));
    assert!(mentioned(&hub, &mut mentions, &[]));
}

#[test]
fn a_bots_files_name_pads() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::in_memory().unwrap();
    let homes = [dir.path().join("bots"), dir.path().join("no-trash")];
    fs::create_dir_all(homes[0].join("ada/memory")).unwrap();
    let mut mentions = Mentions::default();
    assert!(!mentioned(&hub, &mut mentions, &homes));
    let note = homes[0].join("ada/memory/shots.md");
    fs::write(&note, "The shots are in 00ff/1a2b-3c-4.scratch/shots").unwrap();
    assert!(mentioned(&hub, &mut mentions, &homes));
    assert!(mentioned(&hub, &mut mentions, &homes), "read before, and unchanged");
    fs::remove_file(&note).unwrap();
    assert!(!mentioned(&hub, &mut mentions, &homes));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/t/1a2b-3c-4.scratch/shots", homes[0].join("ada/shots")).unwrap();
        assert!(mentioned(&hub, &mut mentions, &homes), "a link into it");
    }
}

/// Writes `files`, making their folders.
fn write(root: &Path, files: &[&str]) {
    for file in files {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "something").unwrap();
    }
}

/// The files left under `root`, by their paths from it.
fn left(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                found.push(entry.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn documents_stay_while_builds_and_the_rest_go() {
    let dir = tempfile::tempdir().unwrap();
    let pad = dir.path().join("a.scratch");
    let stay = [
        "attachments/ab12",
        "attachments/tool.bin",
        "notes/plan.md",
        "report.PDF",
        "shots/after.png",
        "shots/x/data.csv",
    ];
    write(&pad, &stay);
    write(
        &pad,
        &[
            "run.sh",
            "hub.db",
            "shots/run.log",
            "shots/x/fill.py",
            "target/debug/app",
            "target/doc/index.html",
            "build/CACHEDIR.TAG",
            "build/readme.md",
            "clone/.git/HEAD",
            "clone/README.md",
            "env/pyvenv.cfg",
            "env/a.txt",
            "app/node_modules/x/README.md",
            "app/main.js",
            "logs/a/b.log",
        ],
    );
    // A linked worktree's `.git` is a file.
    write(&pad, &["tree/.git", "tree/docs/a.md"]);
    let found = doomed(&pad);
    assert!(found.bytes > 0);
    assert!(found.paths.contains(&pad.join("app")), "whole, with nothing in it to stay");
    assert!(found.paths.contains(&pad.join("shots/run.log")));

    assert!(clean(&pad, &|| true) > 0);
    assert_eq!(left(&pad), stay);
    assert_eq!(doomed(&pad), Doomed::default(), "a second sweep finds nothing");
    assert_eq!(clean(&pad, &|| true), 0);
    assert_eq!(doomed(&dir.path().join("gone.scratch")), Doomed::default());
}

#[test]
fn a_clean_up_told_to_stop_leaves_the_rest_for_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let pad = dir.path().join("a.scratch");
    write(&pad, &["target/a/x", "target/b/y"]);
    clean(&pad, &|| false);
    assert_eq!(left(&pad), ["target/a/x", "target/b/y"]);
    clean(&pad, &|| true);
    assert!(left(&pad).is_empty());
}

#[cfg(unix)]
#[test]
fn links_are_never_followed_and_read_only_folders_go() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let dir = tempfile::tempdir().unwrap();
    let (pad, outside) = (dir.path().join("a.scratch"), dir.path().join("outside"));
    write(&outside, &["repo/main.rs", "one.rs"]);
    write(&pad, &["target/cache/mod/x.go", "target/keep", "locked/run.sh", "locked/notes.md"]);
    symlink(outside.join("repo"), pad.join("repo")).unwrap();
    symlink(outside.join("repo"), pad.join("target/repo")).unwrap();
    symlink(outside.join("one.rs"), pad.join("target/one")).unwrap();
    let mode = |path: &str, mode| fs::set_permissions(pad.join(path), fs::Permissions::from_mode(mode)).unwrap();
    mode("target/cache/mod", 0o555);
    mode("locked", 0o555);

    clean(&pad, &|| true);
    assert_eq!(left(&outside), ["one.rs", "repo/main.rs"]);
    assert_eq!(left(&pad), ["locked/notes.md"]);
    assert_eq!(fs::metadata(pad.join("locked")).unwrap().permissions().mode() & 0o777, 0o555, "as it was");
    mode("locked", 0o755);
    // Nor is a pad that is a link itself.
    symlink(&outside, dir.path().join("b.scratch")).unwrap();
    assert_eq!(doomed(&dir.path().join("b.scratch")), Doomed::default());
}

#[test]
fn nothing_is_queued_until_the_user_asks_and_every_sweep_cleans_from_then_on() {
    let hub = Hub::in_memory().unwrap();
    let connector = Actor::Connector { name: CONNECTOR.into() };
    let pads = vec![CleanPad { thread: "a".into(), bytes: 70 }, CleanPad { thread: "b".into(), bytes: 30 }];
    let swept = StorageAction::Swept { pads: pads.clone() };
    let found = || hub.read(summary).unwrap().unwrap();

    assert!(hub.apply(&connector, &swept).unwrap().effects.is_empty());
    assert_eq!((found().pads, found().bytes, found().cleaning, found().freed), (2, 100, 0, None));
    assert!(hub.apply(&connector, &StorageAction::CleanUp).is_err(), "only the user");
    assert!(hub.apply(&Actor::Bot { id: "ada".into() }, &StorageAction::CleanUp).is_err());
    hub.apply(&Actor::Operator, &StorageAction::CleanUp).unwrap();

    for _ in 0..2 {
        let effects = hub.apply(&connector, &swept).unwrap().effects;
        assert_eq!(effects.len(), 2);
        assert_eq!(serde_json::from_value::<CleanPad>(effects[0].payload.clone()).unwrap(), pads[0]);
        assert_eq!(found().cleaning, 2);
        // One goes; the other is needed again.
        hub.apply(&connector, &StorageAction::Cleaned { pad: pads[0].clone(), freed: 70 }).unwrap();
        assert_eq!((found().pads, found().bytes, found().cleaning), (1, 30, 1));
        hub.apply(&connector, &StorageAction::Cleaned { pad: pads[1].clone(), freed: 0 }).unwrap();
        assert_eq!((found().pads, found().bytes, found().cleaning), (0, 0, 0));
        assert_eq!(found().freed.unwrap().bytes, 70);
    }
    // A sweep with nothing to do keeps what the last one freed.
    hub.apply(&connector, &StorageAction::Swept { pads: vec![] }).unwrap();
    assert_eq!(found().freed.unwrap().bytes, 70);
}
