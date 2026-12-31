use std::fs;
use std::sync::Arc;

use super::*;

/// A data folder with something in each of its parts, sign-ins and scratch pads included.
fn data() -> (tempfile::TempDir, Arc<Hub>) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    for (file, text) in [
        ("bots/hubie/memory/MEMORY.md", "remember"),
        ("trash/bots/old/instructions.md", "gone"),
        ("tasks/t1/files/f1/plan.png", "a picture"),
        ("reviewed/blobs/ab", "a version"),
        ("threads/k/one.scratch/attachments/a.png", "attached"),
        ("threads/k/one.scratch/target/app", "a build"),
        ("no-repo/one/notes.txt", "work"),
        ("linear-api-key", "lin_api_secret"),
        ("mcp-secrets.json", "secret"),
        ("chatgpt-sign-in.json", "secret"),
        ("backup-password", "secret"),
        ("pi/auth.json", "secret"),
        ("web/cookies.sqlite", "secret"),
    ] {
        fs::create_dir_all(data.join(file).parent().unwrap()).unwrap();
        fs::write(data.join(file), text).unwrap();
    }
    fs::create_dir_all(dir.path().join("backups")).unwrap();
    let hub = Arc::new(Hub::open(&data.join(DATABASE)).unwrap());
    (dir, hub)
}

fn files(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(next).unwrap().flatten() {
            if entry.path().is_dir() {
                folders.push(entry.path());
            } else {
                let inside = entry.path().strip_prefix(folder).unwrap().to_string_lossy().replace('\\', "/");
                found.push(inside);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn what_goes_in_is_the_data_and_never_a_sign_in() {
    let (dir, hub) = data();
    let (data, folder) = (dir.path().join("data"), dir.path().join("backups"));
    make(&hub, &data, &folder, None, false).unwrap();
    let made = hub.read(backups::read).unwrap().last.unwrap();
    assert!(made.file.exists() && made.bytes > 0);
    let into = dir.path().join("into");
    let run = Run { stop: &|| false, room: None };
    let manifest = ar_backup::unpack(&made.file, None, &into, &|_| Ok(()), run).unwrap();
    assert_eq!((Path::new(&manifest.data_dir), manifest.at), (data.as_path(), made.at));
    assert_eq!(
        files(&into),
        [
            "bots/hubie/memory/MEMORY.md",
            "hub.db",
            "reviewed/blobs/ab",
            "tasks/t1/files/f1/plan.png",
            "threads/k/one.scratch/attachments/a.png",
            "trash/bots/old/instructions.md",
        ]
    );
}

#[test]
fn a_folder_that_isnt_there_or_is_the_apps_own_takes_no_backup() {
    let (dir, hub) = data();
    let data = dir.path().join("data");
    for folder in [dir.path().join("unplugged"), data.join("bots")] {
        assert!(matches!(make(&hub, &data, &folder, None, false), Err(Failure::Io(path, _)) if path == folder));
    }
    assert!(!dir.path().join("unplugged").exists());
}

#[test]
fn only_the_newest_daily_backups_stay_and_no_other_file_goes() {
    let (dir, hub) = data();
    let folder = dir.path().join("backups");
    for at in 0..10_i64 {
        let file = folder.join(format!("{at}"));
        fs::write(&file, "x").unwrap();
        // Every third is one the user made.
        hub.apply(&Actor::App, &BackupAction::Made { made: Made { file, at, bytes: 1 }, daily: at % 3 != 2 }).unwrap();
    }
    fs::write(folder.join("Agent Hub 2020-01-01 00.00.00.tar.zst"), "another computer's").unwrap();
    // One is gone already.
    let daily = [10, 11, 12].map(|at| folder.join(format!("{at}")));
    for (at, file) in (10..).zip(daily) {
        hub.apply(&Actor::App, &BackupAction::Made { made: Made { file, at, bytes: 1 }, daily: true }).unwrap();
    }
    forget_old(&hub);
    assert_eq!(files(&folder), ["2", "4", "5", "6", "7", "8", "9", "Agent Hub 2020-01-01 00.00.00.tar.zst"]);
    assert_eq!(hub.read(backups::read).unwrap().daily.len(), KEPT);
}

#[test]
fn a_backup_is_named_for_its_time_and_what_opens_it() {
    let name = file_name(1_798_000_000, true);
    assert!(name.starts_with("Agent Hub 2026-12-2") && name.ends_with(".tar.zst.age"), "{name}");
    assert!(!name.contains(':'), "{name}: Windows has no such names");
}
