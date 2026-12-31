use std::path::{MAIN_SEPARATOR, Path};

use ar_data::{Entity, Hub, SeqItem};
use ar_store::automations::{self, Automation, StoredAutomation, Trigger};
use ar_store::backups::{BackupAction, Backups};
use ar_store::bots::Bot;
use ar_store::thread_data::{self, StoredDraft, StoredQueue, StoredThread, repo_key};
use ar_store::threads::ThreadState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::*;
use crate::{Connection, Host};

const FROM: &str = "/home/ada/.local/share/agent-hub";

/// Whatever a test needs in the data, as it was when the backup was made.
struct Seed(fn(&mut Tx<'_>));

impl Action for Seed {
    fn name(&self) -> &'static str {
        "test.seed"
    }
    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        (self.0)(tx);
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct Said(Value);

impl SeqItem for Said {
    const KIND: &'static str = "transcript_item";
}

fn thread(tx: &mut Tx<'_>, id: &str, repo: &str, more: &Value) {
    let mut body = json!({ "repo_key": repo_key(Path::new(repo)), "id": id, "agent": "hub", "title": id,
        "created": 1, "updated": 1, "session_id": "s" });
    body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    tx.put(&serde_json::from_value::<StoredThread>(body).unwrap());
}

fn read<T: Entity>(hub: &Hub, id: &str) -> T {
    hub.read(|read| read.get::<T>(id)).unwrap().unwrap()
}

fn settle(to: &str) -> Settle {
    Settle { made: 100, from: FROM.into(), to: to.into() }
}

fn seeded(seed: fn(&mut Tx<'_>)) -> Hub {
    let hub = Hub::in_memory().unwrap();
    hub.apply(&Actor::App, &Seed(seed)).unwrap();
    hub
}

#[test]
fn every_thread_waits_for_the_user_and_nothing_wakes_it() {
    let hub = seeded(|tx| {
        thread(tx, "running", "/work", &json!({ "state": "running" }));
        thread(tx, "resuming", "/work", &json!({ "state": "interrupted", "resume_on_start": true }));
        thread(tx, "background", "/work", &json!({ "state": "idle", "background": true }));
        thread(tx, "retrying", "/work", &json!({ "state": "retrying", "retry": { "attempt": 1, "at": 9 } }));
        thread(tx, "limited", "/work", &json!({ "state": "paused", "paused": { "since": 1, "until": 9 } }));
        let by = json!({ "name": "Hubie" });
        thread(
            tx,
            "held",
            "/work",
            &json!({ "state": "paused", "paused": { "since": 1, "until": 9, "interrupted": false, "by": by } }),
        );
        thread(tx, "idle", "/work", &json!({ "state": "idle" }));
        thread(tx, "done", "/work", &json!({ "state": "done", "finished_at": 1 }));
        tx.put(&StoredQueue { thread: "new-bot".into(), ..StoredQueue::default() });
    });
    hub.apply(&Actor::App, &settle(FROM)).unwrap();
    let threads: Vec<StoredThread> = hub.read(thread_data::all).unwrap();
    for StoredThread { meta, .. } in threads {
        assert!(!meta.resume_on_start && !meta.background && meta.retry.is_none(), "{}", meta.id);
        assert_eq!(meta.session_id.as_deref(), Some("s"));
        if meta.id == "done" {
            assert_eq!((meta.state, meta.paused), (ThreadState::Done, None));
            continue;
        }
        let pause = meta.paused.unwrap();
        assert_eq!((meta.state, pause.until), (ThreadState::Paused, None), "{}: no time ends it", meta.id);
        assert_eq!(pause.label(), "Paused by Agent Hub: restored from a backup");
        assert_eq!(pause.interrupted, !["idle", "held"].contains(&meta.id.as_str()), "{}", meta.id);
    }
    assert!(read::<StoredQueue>(&hub, "new-bot").held);
}

#[test]
fn nothing_is_sent_and_what_waited_is_the_users_to_send_again() {
    let hub = seeded(|tx| {
        tx.effect("linear", "issue.update", json!({ "title": "Unsent" }));
        tx.effect("github", "comment", json!({}));
        tx.effect("git_push", "push", json!({}));
        tx.effect("review-delivery", "review.feedback", json!({}));
        tx.put(&Connection { from_cli: true, ..Connection::new(Host::Linear) });
        tx.put(&Connection::new(Host::Github));
    });
    hub.apply(&Actor::App, &settle(FROM)).unwrap();
    for name in ["linear", "github", "git_push", "review-delivery"] {
        assert!(hub.pending_effects(name).unwrap().is_empty(), "{name}");
        let unsent = hub.read(|read| read.unsent(name)).unwrap();
        assert_eq!(unsent.len(), usize::from(name != "review-delivery"), "{name}");
        assert!(unsent.iter().all(|one| one.failed && one.error.as_deref() == Some(HELD)), "{name}");
    }
    assert!(hub.read(connections).unwrap().iter().all(|connection| !connection.on));
    // Only once: what the user connects and sends since stays as it is.
    hub.apply(&Actor::Operator, &ConnectionAction::SyncNow { host: Host::Linear }).unwrap();
    hub.apply(&Actor::App, &Seed(|tx| tx.effect("linear", "issue.update", json!({})))).unwrap();
    let again = hub.apply(&Actor::App, &settle(FROM)).unwrap();
    assert_eq!(again.changes.changes, []);
    assert!(read::<Connection>(&hub, "linear").on);
    assert_eq!(hub.pending_effects("linear").unwrap().len(), 1);
    assert!(hub.apply(&Actor::Operator, &Settle { made: 5, ..settle(FROM) }).is_err(), "only the app does");
}

fn bot() -> Bot {
    serde_json::from_value(
        json!({ "version": 3, "id": "hubie", "name": "Hubie", "agent": "hub", "thread": "of-bot", "created": 1 }),
    )
    .unwrap()
}

#[test]
fn a_bot_is_found_in_another_data_folder_with_its_automations_off() {
    let hub = seeded(|tx| {
        tx.put(&bot());
        let automation: Automation = serde_json::from_value(json!({ "id": "a1", "name": "Check in",
            "trigger": { "type": "every", "minutes": 1 }, "action": { "type": "message", "text": "Go" }, "created": 0 }))
        .unwrap();
        assert!(matches!(automation.trigger, Trigger::Every { .. }) && automation.enabled);
        tx.put(&StoredAutomation { bot: "hubie".into(), automation });
        thread(tx, "of-bot", &format!("{FROM}/bots/hubie"), &json!({}));
        thread(tx, "loose", &format!("{FROM}/no-repo"), &json!({}));
        thread(tx, "of-repo", "/work", &json!({ "workspace": "/work/tree" }));
        let draft = json!({ "repo_key": repo_key(Path::new(&format!("{FROM}/no-repo"))), "thread": null,
            "draft": { "version": 0, "text": "half a thought" } });
        tx.put(&serde_json::from_value::<StoredDraft>(draft).unwrap());
        let image = format!("{FROM}/threads/k/loose.scratch/attachments/a.png");
        tx.put_at("loose", 0, &Said(json!({ "type": "user", "text": "See this", "images": [image] })));
        tx.put_at("loose", 1, &Said(json!({ "type": "agent", "text": format!("Not {FROM}-old/a.png") })));
        let made = backups::Made { file: "/media/usb/one".into(), at: 1, bytes: 1 };
        BackupAction::Made { made, daily: true }.apply(tx).unwrap();
    });
    let to = "/home/grace/agent \"hub\"";
    let keys = hub.read(|read| restored::moved_keys(read, FROM, Path::new(to))).unwrap();
    hub.apply(&Actor::App, &settle(to)).unwrap();
    let no_repo = repo_key(&Path::new(to).join("no-repo"));
    let home = repo_key(&Path::new(to).join("bots").join("hubie"));
    assert_eq!(read::<StoredThread>(&hub, "of-bot").repo_key, home);
    assert_eq!(read::<StoredThread>(&hub, "loose").repo_key, no_repo);
    assert_eq!(read::<StoredThread>(&hub, "of-repo").repo_key, repo_key(Path::new("/work")));
    let draft = hub.read(|read| thread_data::draft(read, &Path::new(to).join("no-repo"), None)).unwrap();
    assert_eq!(draft.unwrap().text, "half a thought");
    assert_eq!(keys.iter().map(|(_, new)| new.clone()).collect::<Vec<_>>(), [no_repo, home]);
    let said: Vec<(usize, Said)> = hub.read(|read| read.seq_range("loose", 0..2)).unwrap();
    assert_eq!(said[0].1.0["images"][0], format!("{to}{MAIN_SEPARATOR}threads/k/loose.scratch/attachments/a.png"));
    assert_eq!(said[1].1.0["text"], format!("Not {FROM}-old/a.png"), "another folder's path");
    assert!(!hub.read(|read| automations::of(read, "hubie")).unwrap()[0].enabled);
    // The backups listed are the other computer's: this one never removes them.
    assert!(hub.read(|read| read.get::<Backups>("backups")).unwrap().is_none());
    assert_eq!(hub.read(|read| restored::moved_keys(read, to, Path::new(to))).unwrap(), []);
}
