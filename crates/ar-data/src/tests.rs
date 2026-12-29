// Reads in tests read best as closures, and empty checks as checks.
#![allow(clippy::redundant_closure_for_method_calls, clippy::assert_is_empty)]

use serde::{Deserialize, Serialize};

use crate::{Action, Actor, Entity, Error, Hub, Op, Refused, Tx, migrate};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Note {
    id: String,
    text: String,
    #[serde(default)]
    repo: Option<String>,
}

impl Entity for Note {
    const KIND: &'static str = "note";
    fn id(&self) -> String {
        self.id.clone()
    }
}

struct Write(Vec<Note>);

impl Action for Write {
    fn name(&self) -> &'static str {
        "note.write"
    }
    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        for note in &self.0 {
            if note.text.is_empty() {
                return Err(Refused::Invalid("A note needs text".into()));
            }
            tx.put(note);
        }
        Ok(())
    }
}

struct Remove(&'static str);

impl Action for Remove {
    fn name(&self) -> &'static str {
        "note.remove"
    }
    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        tx.delete::<Note>(self.0);
        tx.effect("sync", "note.removed", serde_json::json!({ "id": self.0 }));
        Ok(())
    }
}

fn note(id: &str, text: &str) -> Note {
    Note { id: id.into(), text: text.into(), repo: None }
}

#[test]
fn an_action_writes_logs_its_changes_and_tells_subscribers() {
    let hub = Hub::in_memory().unwrap();
    let heard = hub.subscribe();
    let applied = hub.apply(&Actor::Operator, &Write(vec![note("a", "one"), note("b", "two")])).unwrap();
    assert_eq!(applied.changes.changes.len(), 2);
    assert!(applied.changes.touches("note"));
    let got = hub.read(|read| read.get::<Note>("a")).unwrap();
    assert_eq!(got, Some(note("a", "one")));
    assert_eq!(hub.read(|read| read.all::<Note>()).unwrap(), [note("a", "one"), note("b", "two")]);
    let changes = heard.try_recv().unwrap();
    assert_eq!(changes.seq, applied.changes.seq);
    assert_eq!(changes.changes.iter().map(|change| change.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    // The change log keeps them, for whoever missed them.
    let since = hub.changes_since(0).unwrap();
    assert_eq!(since.len(), 2);
    assert!(since.iter().all(|(_, change)| change.kind == "note" && change.op == Op::Put));
}

#[test]
fn a_refused_action_writes_nothing() {
    let hub = Hub::in_memory().unwrap();
    let heard = hub.subscribe();
    let refused = hub.apply(&Actor::Operator, &Write(vec![note("a", "one"), note("b", "")]));
    assert!(matches!(refused, Err(Error::Refused(Refused::Invalid(_)))));
    assert_eq!(hub.read(|read| read.count::<Note>()).unwrap(), 0);
    assert!(heard.try_recv().is_err());
    assert!(hub.changes_since(0).unwrap().is_empty());
}

#[test]
fn effects_go_to_the_outbox_with_their_actions_number() {
    let hub = Hub::in_memory().unwrap();
    hub.apply(&Actor::Operator, &Write(vec![note("a", "one")])).unwrap();
    let applied = hub.apply(&Actor::Connector { name: "sync".into() }, &Remove("a")).unwrap();
    assert_eq!(applied.changes.changes[0].op, Op::Delete);
    let pending = hub.pending_effects("sync").unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, format!("{}.1", applied.changes.seq));
    assert_eq!(pending[0].payload["id"], "a");
    assert!(hub.pending_effects("other").unwrap().is_empty());
}

#[test]
fn filters_read_the_entities_json() {
    let hub = Hub::in_memory().unwrap();
    let mut a = note("a", "one");
    a.repo = Some("/work/demo".into());
    hub.apply(&Actor::App, &Write(vec![a.clone(), note("b", "two")])).unwrap();
    let found = hub.read(|read| read.filter::<Note>("json_extract(body, '$.repo') = ?2", &[&"/work/demo"])).unwrap();
    assert_eq!(found, [a]);
}

#[test]
fn a_file_is_kept_across_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    {
        let hub = Hub::open(&path).unwrap();
        hub.apply(&Actor::Operator, &Write(vec![note("a", "one")])).unwrap();
        // Reads see the commit through their own connection.
        assert_eq!(hub.read(|read| read.count::<Note>()).unwrap(), 1);
    }
    let hub = Hub::open(&path).unwrap();
    assert_eq!(hub.read(|read| read.get::<Note>("a")).unwrap(), Some(note("a", "one")));
}

#[test]
fn an_older_file_is_backed_up_with_its_data_before_it_moves_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    drop(Hub::open(&path).unwrap());
    let hub = Hub::open(&path).unwrap();
    hub.apply(&Actor::Operator, &Write(vec![note("a", "one")])).unwrap();
    drop(hub);
    // A later build adds a version.
    let mut steps = migrate::STEPS.to_vec();
    steps.push("CREATE TABLE later (x INTEGER);");
    let mut conn = rusqlite::Connection::open(&path).unwrap();
    let backup = migrate::migrate_with(&mut conn, Some(&path), &steps).unwrap().expect("a backup");
    assert_eq!(migrate::version(&conn).unwrap(), migrate::latest() + 1);
    // The backup is the file as it was, data and version.
    let old = rusqlite::Connection::open(&backup).unwrap();
    assert_eq!(migrate::version(&old).unwrap(), migrate::latest());
    let count: i64 = old.query_row("SELECT count(*) FROM entities", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);
    // A new file has nothing to back up.
    let fresh = dir.path().join("new.db");
    let mut conn = rusqlite::Connection::open(&fresh).unwrap();
    assert_eq!(migrate::migrate(&mut conn, Some(&fresh)).unwrap(), None);
}

#[test]
fn older_tasks_keep_only_bot_creators_as_watchers() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    migrate::migrate_with(&mut conn, None, &migrate::STEPS[..5]).unwrap();
    for (id, body) in [
        ("t1", r#"{"created_by":{"type":"bot","id":"hubie"}}"#),
        ("t2", r#"{"created_by":{"type":"agent","thread":{"project":"/p","id":"chat"}}}"#),
        ("t3", r#"{"created_by":{"type":"bot","id":"hubie"},"watchers":[]}"#),
    ] {
        conn.execute("INSERT INTO entities VALUES ('task', ?1, ?2, 0)", [id, body]).unwrap();
    }
    migrate::migrate(&mut conn, None).unwrap();
    migrate::migrate(&mut conn, None).unwrap();
    let watchers = |id| {
        conn.query_row("SELECT json_extract(body, '$.watchers') FROM entities WHERE id = ?1", [id], |row| {
            row.get::<_, Option<String>>(0)
        })
        .unwrap()
    };
    assert_eq!(watchers("t1").as_deref(), Some(r#"[{"type":"bot","id":"hubie"}]"#));
    assert_eq!(watchers("t2"), None);
    assert_eq!(watchers("t3").as_deref(), Some("[]"));
}

#[test]
fn older_agent_settings_keep_the_commands_and_drop_the_session_defaults() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    migrate::migrate_with(&mut conn, None, &migrate::STEPS[..6]).unwrap();
    let body = serde_json::json!({
        "key": "agent_defaults",
        "value": {
            "claude": {"path": "/custom-claude", "model": "opus", "effort": "high", "instructions": "old"},
            "codex": {"path": null, "model": "gpt-5", "effort": "low", "instructions": "old"}
        }
    });
    conn.execute("INSERT INTO entities VALUES ('settings', 'agent_defaults', ?1, 0)", [body.to_string()]).unwrap();

    migrate::migrate(&mut conn, None).unwrap();
    let stored: String = conn
        .query_row("SELECT body FROM entities WHERE kind = 'settings' AND id = 'agent_defaults'", [], |row| row.get(0))
        .unwrap();
    let stored: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored["value"], serde_json::json!({"claude": {"path": "/custom-claude"}, "codex": {"path": null}}));
}

/// The database's version, and the backups beside it.
fn version_and_backups(path: &std::path::Path) -> (i64, usize) {
    let version = migrate::version(&rusqlite::Connection::open(path).unwrap()).unwrap();
    let files = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten();
    (version, files.filter(|file| file.file_name().to_string_lossy().ends_with(".bak")).count())
}

#[test]
fn a_file_from_before_hub_could_be_named_is_backed_up_and_migrated_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    let before = &migrate::STEPS[..12];
    let mut conn = rusqlite::Connection::open(&path).unwrap();
    migrate::migrate_with(&mut conn, Some(&path), before).unwrap();
    drop(conn);
    assert_eq!(version_and_backups(&path), (12, 0));
    for _ in 0..2 {
        let hub = Hub::open(&path).unwrap();
        hub.apply(&Actor::Operator, &Write(vec![note("a", "one")])).unwrap();
        drop(hub);
        assert_eq!(version_and_backups(&path), (migrate::latest(), 1));
    }
    // From then on the release before says the data is newer.
    let mut conn = rusqlite::Connection::open(&path).unwrap();
    let refused = migrate::migrate_with(&mut conn, Some(&path), before);
    assert!(matches!(refused, Err(Error::Newer { supported: 12, .. })));
}

#[test]
fn backups_go_once_the_migrated_database_passes_its_check() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    let mut conn = rusqlite::Connection::open(&path).unwrap();
    migrate::migrate_with(&mut conn, Some(&path), &migrate::STEPS[..12]).unwrap();
    drop(conn);
    std::fs::write(dir.path().join("hub.db.v9-1796000000.bak"), "of an earlier start").unwrap();
    let others = [
        "hub.db.v12-1796000000.bak.old",
        "hub.db.v12-soon.bak",
        "hub.db.v-1796000000.bak",
        "hub.db.v12.bak",
        "my-hub.db.v12-1796000000.bak",
        "other.db.v12-1796000000.bak",
    ];
    for name in others {
        std::fs::write(dir.path().join(name), "someone's").unwrap();
    }
    std::fs::create_dir(dir.path().join("hub.db.v12-1796000001.bak")).unwrap();
    std::fs::create_dir(dir.path().join("backup-2026-12-02")).unwrap();
    std::fs::write(dir.path().join("backup-2026-12-02/hub.db.v12-1796000000.bak"), "elsewhere").unwrap();

    let hub = Hub::open(&path).unwrap();
    hub.apply(&Actor::Operator, &Write(vec![note("a", "one")])).unwrap();
    let removed = hub.remove_backups().unwrap();
    assert_eq!(removed.len(), 2, "this migration's and the earlier one: {removed:?}");
    assert!(removed.iter().all(|(file, _)| !file.exists()));
    assert!(others.iter().all(|name| dir.path().join(name).exists()));
    assert!(dir.path().join("hub.db.v12-1796000001.bak").is_dir());
    assert!(dir.path().join("backup-2026-12-02/hub.db.v12-1796000000.bak").exists());
    assert_eq!(hub.read(|read| read.get::<Note>("a")).unwrap(), Some(note("a", "one")));
    assert!(hub.remove_backups().unwrap().is_empty());
}

#[test]
fn a_database_that_fails_its_check_keeps_its_backups() {
    use std::io::{Seek as _, SeekFrom, Write as _};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    let hub = Hub::open(&path).unwrap();
    let long = "a long note ".repeat(1000);
    hub.apply(&Actor::Operator, &Write((0..50).map(|n| note(&n.to_string(), &long)).collect())).unwrap();
    let backup = hub.backup().unwrap().unwrap();
    drop(hub);
    // Overwrite pages in the middle, where the notes are.
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    let half = file.metadata().unwrap().len() / 2;
    file.seek(SeekFrom::Start(half - half % 4096)).unwrap();
    file.write_all(&vec![0xAB; 16 * 4096]).unwrap();
    drop(file);

    let hub = Hub::open(&path).unwrap();
    assert!(hub.remove_backups().is_err());
    assert!(backup.exists());
}

#[test]
fn a_newer_file_isnt_opened() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    drop(Hub::open(&path).unwrap());
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.pragma_update(None, "user_version", migrate::latest() + 1).unwrap();
    drop(conn);
    assert!(matches!(Hub::open(&path), Err(Error::Newer { .. })));
    assert!(matches!(Hub::read_file(&path, |read| read.count::<Note>()), Err(Error::Newer { .. })));
}

#[test]
fn another_process_reads_the_file_while_the_app_has_it_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    let hub = Hub::open(&path).unwrap();
    hub.apply(&Actor::Operator, &Write(vec![note("a", "one")])).unwrap();
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(Hub::read_file(&path, |read| read.count::<Note>()).unwrap(), 1);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), before);
}

#[test]
fn another_process_commits_reach_the_subscribers_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    let hub = Hub::open(&path).unwrap();
    let changes = hub.subscribe();
    assert_eq!(hub.catch_up().unwrap(), 0);
    // Its own commit is heard as it's made, not again.
    hub.apply(&Actor::Operator, &Write(vec![note("a", "one")])).unwrap();
    assert_eq!(changes.try_recv().unwrap().changes[0].id, "a");
    assert_eq!(hub.catch_up().unwrap(), 0);
    // Another process's commit is heard once caught up.
    let other = Hub::open(&path).unwrap();
    other.apply(&Actor::Operator, &Write(vec![note("b", "two")])).unwrap();
    assert!(changes.try_recv().is_err());
    assert_eq!(hub.catch_up().unwrap(), 1);
    assert_eq!(changes.try_recv().unwrap().changes[0].id, "b");
    assert_eq!(hub.catch_up().unwrap(), 0);
}

#[test]
fn the_task_queries_use_their_indexes() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    migrate::migrate(&mut conn, None).unwrap();
    for n in 0..200 {
        let body = format!(r#"{{"status":"s{}","task":"t{n}","repo_key":"k{}"}}"#, n % 7, n % 3);
        conn.execute("INSERT INTO entities VALUES ('task', ?1, ?2, 0)", rusqlite::params![n.to_string(), body])
            .unwrap();
    }
    // As the hub does when it opens a file.
    conn.execute_batch("PRAGMA optimize = 0x10002").unwrap();
    for (field, index) in [
        ("$.status", "tasks_by_status"),
        ("$.assignee.type", "tasks_by_assignee"),
        ("$.repo", "tasks_by_repo"),
        ("$.project", "tasks_by_project"),
        ("$.parent", "tasks_by_parent"),
        ("$.task", "entries_by_task"),
        ("$.repo_key", "marks_by_repo"),
        ("$.remote.key", "entities_by_remote_key"),
    ] {
        let sql = format!(
            "EXPLAIN QUERY PLAN SELECT id, body FROM entities WHERE kind = ?1 AND (json_extract(body, '{field}') = ?2)"
        );
        let plan: Vec<String> = conn
            .prepare(&sql)
            .unwrap()
            .query_map(rusqlite::params!["task", "x"], |row| row.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(plan.iter().any(|step| step.contains(index)), "{field}: {plan:?}");
    }
    let sql = "EXPLAIN QUERY PLAN SELECT id, body FROM entities WHERE kind = ?1 AND \
        json_extract(body, '$.remote.host') = ?2 AND json_extract(body, '$.remote.id') = ?3";
    let plan: Vec<String> = conn
        .prepare(sql)
        .unwrap()
        .query_map(rusqlite::params!["task", "linear", "x"], |row| row.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(plan.iter().any(|step| step.contains("entities_by_remote ")), "{plan:?}");
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Line {
    text: String,
}

impl crate::SeqItem for Line {
    const KIND: &'static str = "line";
}

struct Lines {
    owner: &'static str,
    from: usize,
    lines: Vec<Line>,
    truncate: bool,
}

impl Action for Lines {
    fn name(&self) -> &'static str {
        "line.write"
    }
    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        if self.truncate {
            tx.truncate::<Line>(self.owner, self.from);
        }
        for (index, line) in (self.from..).zip(&self.lines) {
            tx.put_at(self.owner, index, line);
        }
        Ok(())
    }
}

#[test]
fn a_sequence_writes_reads_windows_and_truncates() {
    let hub = Hub::in_memory().unwrap();
    let heard = hub.subscribe();
    let line = |text: &str| Line { text: text.into() };
    let lines = vec![line("a"), line("b"), line("c")];
    hub.apply(&Actor::App, &Lines { owner: "t1", from: 0, lines, truncate: false }).unwrap();
    // One change for the owner, however many items.
    let changes = heard.try_recv().unwrap();
    assert_eq!((changes.changes.len(), changes.changes[0].id.as_str()), (1, "t1"));
    assert_eq!(hub.read(|read| read.seq_len::<Line>("t1")).unwrap(), 3);
    assert_eq!(hub.read(|read| read.seq_len::<Line>("t2")).unwrap(), 0);
    let window = hub.read(|read| read.seq_range::<Line>("t1", 1..10)).unwrap();
    assert_eq!(window, [(1, line("b")), (2, line("c"))]);
    hub.apply(&Actor::App, &Lines { owner: "t1", from: 1, lines: vec![line("B")], truncate: true }).unwrap();
    assert_eq!(hub.read(|read| read.seq_range::<Line>("t1", 0..10)).unwrap(), [(0, line("a")), (1, line("B"))]);
}

/// How long a 5,000-item thread takes to open, kept as a sequence (the
/// newest 200 read) or as entities (all read, as the entities table can't
/// read a window by place without an index of its own).
#[test]
fn a_long_sequence_opens_fast() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::open(&dir.path().join("hub.db")).unwrap();
    let body = "Some reply text that runs on for a while, as agents' replies do. ".repeat(6);
    let lines: Vec<Line> = (0..5000).map(|n| Line { text: format!("{n} {body}") }).collect();
    let notes: Vec<Note> =
        (0..5000).map(|n| Note { id: format!("t1.{n:06}"), text: format!("{n} {body}"), repo: None }).collect();
    let started = std::time::Instant::now();
    hub.apply(&Actor::App, &Lines { owner: "t1", from: 0, lines, truncate: false }).unwrap();
    let written = started.elapsed();
    hub.apply(&Actor::App, &Write(notes)).unwrap();
    let started = std::time::Instant::now();
    let window = hub
        .read(|read| {
            let len = read.seq_len::<Line>("t1")?;
            read.seq_range::<Line>("t1", len.saturating_sub(200)..len)
        })
        .unwrap();
    let opened = started.elapsed();
    let started = std::time::Instant::now();
    let whole = hub.read(|read| read.seq_range::<Line>("t1", 0..usize::MAX)).unwrap();
    let all = started.elapsed();
    let started = std::time::Instant::now();
    let entities = hub.read(|read| read.all::<Note>()).unwrap();
    let as_entities = started.elapsed();
    eprintln!(
        "5,000 items: written in {written:?}; newest 200 read in {opened:?}; all read in {all:?} \
         (as entities: {as_entities:?})"
    );
    assert_eq!((window.len(), window[0].0, whole.len(), entities.len()), (200, 4800, 5000, 5000));
    assert!(opened < std::time::Duration::from_millis(500), "{opened:?}");
}

/// An action as a connector would write it: a read that changes an entity.
struct Read(&'static str);

impl Action for Read {
    fn name(&self) -> &'static str {
        "test.read"
    }

    fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
        tx.put(&note(self.0, "read"));
        Ok(())
    }
}

fn log_size(hub: &Hub) -> (i64, i64) {
    hub.read(|read| {
        let count = |table: &str| -> Result<i64, Error> {
            Ok(read.conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0))?)
        };
        Ok((count("actions")?, count("changes")?))
    })
    .unwrap()
}

const LOG_START: i64 = 1_800_000_000;

#[test]
fn a_day_of_connector_writes_keeps_the_log_bounded_and_peoples_actions_a_month() {
    let hub = Hub::in_memory().unwrap();
    let connector = Actor::Connector { name: "git".into() };
    let mut now = LOG_START;
    hub.apply_at(&Actor::Operator, &Write(vec![note("mine", "kept")]), now * 1000).unwrap();
    // Two days of a read a minute, pruned hourly as the app does daily (and at start).
    let mut most = 0;
    for _hour in 0..48 {
        for _minute in 0..60 {
            now += 60;
            hub.apply_at(&connector, &Read("git"), now * 1000).unwrap();
        }
        hub.prune_at(now).unwrap();
        most = most.max(log_size(&hub).0);
    }
    // At most a day of reads (and the hour before a prune), and the operator's action.
    assert!(most <= 25 * 60 + 1, "{most}");
    let (actions, changes) = log_size(&hub);
    // The last day's reads (a day old included) and the operator's action.
    assert_eq!((actions, changes), (24 * 60 + 2, 24 * 60 + 2));
    // The operator's stays a month (two days have passed, 27 more), then goes too.
    now += 27 * 86_400;
    hub.prune_at(now).unwrap();
    assert_eq!(log_size(&hub), (1, 1));
    now += 2 * 86_400;
    hub.prune_at(now).unwrap();
    assert_eq!(log_size(&hub), (0, 0));
    // What was written stays: only the log of how is forgotten.
    assert!(hub.read(|read| read.get::<Note>("mine")).unwrap().is_some());
}

#[test]
fn pruning_never_passes_what_the_subscribers_havent_heard() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    let hub = Hub::open(&path).unwrap();
    // Freed pages go back incrementally (2).
    let vacuum: i64 = hub.read(|read| Ok(read.conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?)).unwrap();
    assert_eq!(vacuum, 2);
    // Another process's commits, not caught up yet, however old they are.
    let other = Hub::open(&path).unwrap();
    other.apply_at(&Actor::Connector { name: "git".into() }, &Read("elsewhere"), LOG_START * 1000).unwrap();
    let now = LOG_START + 3 * 86_400;
    assert_eq!(hub.prune_at(now).unwrap(), 0);
    let changes = hub.subscribe();
    assert_eq!(hub.catch_up().unwrap(), 1);
    assert_eq!(changes.try_recv().unwrap().changes[0].id, "elsewhere");
    // Heard, it can go.
    assert_eq!(hub.prune_at(now).unwrap(), 1);
}

#[test]
fn pruning_gives_every_free_page_back() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::open(&dir.path().join("hub.db")).unwrap();
    // More than one part's worth of pages, freed at once.
    hub.writer()
        .execute_batch(
            "CREATE TABLE filler (body BLOB);
            WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
            INSERT INTO filler SELECT zeroblob(4000) FROM n;
            DROP TABLE filler;",
        )
        .unwrap();
    let count =
        |pragma: &str| -> i64 { hub.writer().query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0)).unwrap() };
    assert!(count("freelist_count") > 2500);
    hub.prune().unwrap();
    assert_eq!(count("freelist_count"), 0);
    assert!(count("page_count") < 500);
}

/// Counts the notes each commit changed, as `<id>: <before> -> <now>`, in a note of its own kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Seen {
    n: usize,
    lines: Vec<String>,
}

impl Entity for Seen {
    const KIND: &'static str = "seen";
    fn id(&self) -> String {
        self.n.to_string()
    }
}

fn observed(fail: &'static str) -> Hub {
    let hub = Hub::in_memory().unwrap();
    hub.observe(&["note"], move |tx, touched| {
        let mut lines = Vec::new();
        for touched in touched {
            let text = |note: Option<Note>| note.map_or("-".to_owned(), |note| note.text);
            let before = text(touched.before::<Note>().map_err(|err| Refused::Invalid(err.to_string()))?);
            let now = text(tx.read().get::<Note>(&touched.id).map_err(|err| Refused::Invalid(err.to_string()))?);
            lines.push(format!("{}: {before} -> {now}", touched.id));
        }
        let failing = lines.iter().any(|line| line.ends_with(fail));
        let n = tx.read().count::<Seen>().unwrap();
        tx.put(&Seen { n, lines });
        tx.effect("sync", "seen", serde_json::json!({}));
        if failing { Err(Refused::Invalid("no".into())) } else { Ok(()) }
    });
    hub
}

fn seen(hub: &Hub) -> Vec<Vec<String>> {
    hub.read(|read| read.all::<Seen>()).unwrap().into_iter().map(|seen| seen.lines).collect()
}

#[test]
fn the_observer_sees_each_row_from_before_the_actions_first_write() {
    let hub = observed("never");
    // Written twice in one action: seen once, as it was and as it ends.
    let applied = hub.apply(&Actor::Operator, &Write(vec![note("a", "one"), note("a", "two")])).unwrap();
    assert!(applied.changes.touches("seen"), "what it writes is part of the commit");
    assert_eq!(applied.effects.len(), 1);
    hub.apply(&Actor::Operator, &Write(vec![note("a", "three"), note("b", "new")])).unwrap();
    hub.apply(&Actor::Operator, &Remove("a")).unwrap();
    assert_eq!(seen(&hub), [vec!["a: - -> two"], vec!["a: two -> three", "b: - -> new"], vec!["a: three -> -"]]);
    // A refused action raises nothing, nor does one that writes other kinds or none.
    hub.apply(&Actor::Operator, &Write(vec![note("c", "one"), note("d", "")])).unwrap_err();
    hub.apply(&Actor::Operator, &Write(Vec::new())).unwrap();
    assert_eq!(seen(&hub).len(), 3);
}

#[test]
fn an_observer_that_fails_keeps_nothing_and_stops_nothing() {
    let hub = observed("bad");
    let applied = hub.apply(&Actor::Operator, &Write(vec![note("a", "bad")])).unwrap();
    assert!(!applied.changes.touches("seen") && applied.effects.is_empty());
    assert_eq!(hub.read(|read| read.get::<Note>("a")).unwrap(), Some(note("a", "bad")));
    assert!(seen(&hub).is_empty() && hub.pending_effects("sync").unwrap().is_empty());
    hub.apply(&Actor::Operator, &Write(vec![note("a", "good")])).unwrap();
    assert_eq!(seen(&hub), [["a: bad -> good"]]);
}

/// A second observer beside [`observed`]'s, which fails on a text that ends in `fail`.
#[test]
fn each_observer_sees_its_own_kinds_and_fails_alone() {
    let hub = observed("bad");
    hub.observe(&["note", "seen"], |tx, touched| {
        assert!(touched.iter().all(|touched| touched.kind == "note"), "not what another observer wrote");
        let note = tx.read().get::<Note>(&touched[0].id).unwrap().unwrap();
        let failing = note.text.ends_with("worse");
        tx.put(&Seen { n: 100, lines: vec![note.text] });
        tx.effect("sync", "second", serde_json::json!({}));
        if failing { Err(Refused::Invalid("no".into())) } else { Ok(()) }
    });
    hub.observe(&["seen"], |_, _| panic!("nobody wrote one before the observers ran"));
    let effects = |hub: &Hub| -> Vec<String> {
        hub.pending_effects("sync").unwrap().into_iter().map(|effect| effect.kind).collect()
    };
    // The first fails, and the second still writes.
    hub.apply(&Actor::Operator, &Write(vec![note("a", "bad")])).unwrap();
    assert_eq!((seen(&hub), effects(&hub)), (vec![vec!["bad".to_owned()]], vec!["second".to_owned()]));
    // The second fails, and the first's stays.
    hub.apply(&Actor::Operator, &Write(vec![note("a", "worse")])).unwrap();
    assert_eq!(hub.read(|read| read.get::<Seen>("1")).unwrap().unwrap().lines, ["a: bad -> worse"]);
    assert_eq!(hub.read(|read| read.get::<Seen>("100")).unwrap().unwrap().lines, ["bad"]);
    assert_eq!(effects(&hub), ["second", "seen"]);
}

#[test]
fn what_is_only_brought_in_isnt_observed() {
    struct BringIn;
    impl Action for BringIn {
        fn name(&self) -> &'static str {
            "note.bring_in"
        }
        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            tx.put_unobserved(&note("old", "one"));
            tx.put(&note("new", "one"));
            Ok(())
        }
    }
    struct BringAllIn;
    impl Action for BringAllIn {
        fn name(&self) -> &'static str {
            "note.bring_all_in"
        }
        fn apply(&self, tx: &mut Tx<'_>) -> Result<(), Refused> {
            tx.unobserved();
            tx.put(&note("older", "one"));
            Ok(())
        }
    }
    let hub = observed("never");
    hub.apply(&Actor::App, &BringIn).unwrap();
    hub.apply(&Actor::App, &BringAllIn).unwrap();
    assert_eq!(seen(&hub), [["new: - -> one"]]);
    assert_eq!(hub.read(|read| read.count::<Note>()).unwrap(), 3);
    // Only that action: the next is news again.
    hub.apply(&Actor::App, &Write(vec![note("older", "two")])).unwrap();
    assert_eq!(seen(&hub).last().unwrap(), &["older: one -> two"]);
}
