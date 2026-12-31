use std::fs;
use std::path::{Path, PathBuf};

use crate::{FORMAT, Failure, Manifest, Run, Source, needs_password, unpack, write};

const RUN: Run<'static> = Run { stop: &|| false, room: None };

fn manifest() -> Manifest {
    Manifest { format: FORMAT, app: "2.0.0".into(), schema: 14, at: 5, data_dir: "/home/ada/data".into() }
}

/// A folder with a database, a bot's folder and a large file that doesn't compress.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        fs::create_dir_all(data.join("bots/hubie/memory")).unwrap();
        fs::create_dir_all(dir.path().join("out")).unwrap();
        fs::write(data.join("hub.db"), "the database").unwrap();
        fs::write(data.join("bots/hubie/memory/MEMORY.md"), "remember").unwrap();
        let mut seed = 1_u32;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed.to_le_bytes()[3]
        })
        .take(600_000)
        .collect();
        fs::write(data.join("bots/hubie/noise"), noise).unwrap();
        Self { dir }
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn target(&self) -> PathBuf {
        self.dir.path().join("out/backup")
    }

    fn sources(&self) -> Vec<Source> {
        let source = |name: &str, needed| Source { path: self.data().join(name), name: name.into(), needed };
        vec![source("hub.db", true), source("bots", false), source("tasks", false)]
    }

    fn write(&self, password: Option<&str>) -> crate::Written {
        write(&self.target(), &manifest(), &self.sources(), password, RUN).unwrap()
    }

    fn unpack(&self, password: Option<&str>) -> Result<PathBuf, Failure> {
        let into = tempfile::tempdir_in(self.dir.path()).unwrap().keep();
        assert_eq!(unpack(&self.target(), password, &into, &|_| Ok(()), RUN)?, manifest());
        Ok(into)
    }

    /// Everything in the folder the backup goes to.
    fn written(&self) -> Vec<PathBuf> {
        fs::read_dir(self.dir.path().join("out")).unwrap().map(|entry| entry.unwrap().path()).collect()
    }
}

fn same(from: &Path, to: &Path, name: &str) {
    assert!(fs::read(from.join(name)).unwrap() == fs::read(to.join(name)).unwrap(), "{name}");
}

#[test]
fn what_goes_in_comes_out_with_and_without_a_password() {
    let fixture = Fixture::new();
    for password in [None, Some("open sesame")] {
        let written = fixture.write(password);
        assert_eq!((written.bytes, written.left_out), (fs::metadata(fixture.target()).unwrap().len(), vec![]));
        assert_eq!(needs_password(&fixture.target()), Ok(password.is_some()));
        assert_eq!(fixture.written(), [fixture.target()], "nothing beside it");
        let into = fixture.unpack(password).unwrap();
        for name in ["hub.db", "bots/hubie/memory/MEMORY.md", "bots/hubie/noise"] {
            same(&fixture.data(), &into, name);
        }
    }
}

#[test]
fn a_wrong_password_is_told_from_a_damaged_file() {
    let fixture = Fixture::new();
    fixture.write(Some("open sesame"));
    assert_eq!(fixture.unpack(Some("open")).unwrap_err(), Failure::WrongPassword);
    assert_eq!(fixture.unpack(None).unwrap_err(), Failure::WrongPassword);
    // Nothing of it is there to read.
    let bytes = fs::read(fixture.target()).unwrap();
    assert!(!bytes.windows(9).any(|part| part == b"hub.db\0\0\0" || part == b"backup.js"));
}

#[test]
fn a_file_cut_off_anywhere_says_so() {
    let fixture = Fixture::new();
    for password in [None, Some("open sesame")] {
        fixture.write(password);
        let whole = fs::read(fixture.target()).unwrap();
        for length in [0, 3, 40, 200, 1_000, whole.len() / 2, whole.len() - 5, whole.len() - 1] {
            fs::write(fixture.target(), &whole[..length]).unwrap();
            let failure = fixture.unpack(password).unwrap_err();
            assert!(matches!(failure, Failure::CutOff | Failure::CutOffOrDamaged), "{length}: {failure:?}");
        }
    }
}

#[test]
fn a_changed_file_is_damaged_and_another_isnt_a_backup() {
    let fixture = Fixture::new();
    for password in [None, Some("open sesame")] {
        fixture.write(password);
        let mut bytes = fs::read(fixture.target()).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x55;
        fs::write(fixture.target(), &bytes).unwrap();
        assert_eq!(fixture.unpack(password).unwrap_err(), Failure::Damaged);
    }
    fs::write(fixture.target(), "a letter to a friend").unwrap();
    assert_eq!(fixture.unpack(None).unwrap_err(), Failure::NotABackup);
    // A zstd file of something else.
    fs::write(fixture.target(), zstd::encode_all(&[7_u8; 4096][..], 3).unwrap()).unwrap();
    assert!(matches!(fixture.unpack(None).unwrap_err(), Failure::NotABackup | Failure::Damaged));
}

#[test]
fn a_backup_from_a_newer_version_is_refused_before_its_unpacked() {
    let fixture = Fixture::new();
    let newer = Manifest { format: FORMAT + 1, app: "9.0.0".into(), ..manifest() };
    write(&fixture.target(), &newer, &fixture.sources(), None, RUN).unwrap();
    assert_eq!(fixture.unpack(None).unwrap_err(), Failure::Newer("9.0.0".into()));
    fixture.write(None);
    let into = fixture.dir.path().join("into");
    let refuse = |found: &Manifest| Err(Failure::Newer(found.app.clone()));
    assert_eq!(unpack(&fixture.target(), None, &into, &refuse, RUN), Err(Failure::Newer("2.0.0".into())));
    assert!(!into.exists());
}

#[test]
fn a_full_disk_leaves_no_file_and_keeps_the_one_before() {
    let fixture = Fixture::new();
    fixture.write(None);
    let before = fs::read(fixture.target()).unwrap();
    for password in [None, Some("open sesame")] {
        let run = Run { room: Some(100_000), ..RUN };
        let failed = write(&fixture.target(), &manifest(), &fixture.sources(), password, run);
        assert_eq!(failed, Err(Failure::Full(fixture.dir.path().join("out"))));
        assert_eq!(fixture.written(), [fixture.target()]);
    }
    assert!(fs::read(fixture.target()).unwrap() == before);
    // Unpacking fills one too.
    let into = fixture.dir.path().join("into");
    let full = unpack(&fixture.target(), None, &into, &|_| Ok(()), Run { room: Some(100_000), ..RUN });
    assert!(matches!(full, Err(Failure::Full(_))), "{full:?}");
}

#[test]
fn quitting_stops_it() {
    let fixture = Fixture::new();
    let run = Run { stop: &|| true, room: None };
    let stopped = write(&fixture.target(), &manifest(), &fixture.sources(), None, run);
    assert_eq!(stopped, Err(Failure::Stopped));
    assert_eq!(fixture.written(), Vec::<PathBuf>::new());
}

#[test]
fn a_file_that_must_be_there_fails_it_and_another_is_left_out() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.data().join("hub.db")).unwrap();
    let failed = write(&fixture.target(), &manifest(), &fixture.sources(), None, RUN);
    assert!(matches!(failed, Err(Failure::Io(path, _)) if path.ends_with("hub.db")));
}

#[test]
fn nothing_is_written_outside_the_folder() {
    assert_eq!(super::read::inside(Path::new("./bots/a")), Some("bots/a".into()));
    for path in ["../a", "/etc/passwd", "bots/../../a", ".", ""] {
        assert_eq!(super::read::inside(Path::new(path)), None, "{path}");
    }
}

#[cfg(unix)]
#[test]
fn links_modes_and_times_stay() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let fixture = Fixture::new();
    let script = fixture.data().join("bots/hubie/run.sh");
    fs::write(&script, "true").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).unwrap();
    let long_ago = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    fs::File::options().write(true).open(&script).unwrap().set_modified(long_ago).unwrap();
    // One that leads out, with a file of the same name below it elsewhere: kept as a link, never followed.
    symlink("/usr/bin/env", fixture.data().join("bots/hubie/env")).unwrap();
    symlink("memory", fixture.data().join("bots/hubie/notes")).unwrap();
    // Unreadable: left out, and said.
    let locked = fixture.data().join("bots/hubie/locked");
    fs::write(&locked, "x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let readable = fs::read(&locked).is_ok(); // As root.
    let written = fixture.write(None);
    assert_eq!(written.left_out, if readable { vec![] } else { vec![locked] });
    let into = fixture.unpack(None).unwrap().join("bots/hubie");
    let meta = fs::metadata(into.join("run.sh")).unwrap();
    assert_eq!((meta.permissions().mode() & 0o777, meta.modified().unwrap()), (0o750, long_ago));
    assert_eq!(fs::read_link(into.join("env")).unwrap(), Path::new("/usr/bin/env"));
    assert_eq!(fs::read_link(into.join("notes")).unwrap(), Path::new("memory"));
    assert_eq!(fs::metadata(fixture.target()).unwrap().permissions().mode() & 0o777, 0o600);
}
