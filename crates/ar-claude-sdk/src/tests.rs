//! Against a server on this machine, through the real `curl`.

use std::io::{BufRead as _, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const PACKAGE: &str = "@anthropic-ai/claude-agent-sdk";

/// npm, as far as a download goes: every request gets `answer`, and is counted.
struct Server {
    url: String,
    asked: Arc<AtomicUsize>,
}

fn server(answer: impl Fn(&mut TcpStream) + Send + 'static) -> Server {
    serve(TcpListener::bind("127.0.0.1:0").unwrap(), answer)
}

fn serve(listener: TcpListener, answer: impl Fn(&mut TcpStream) + Send + 'static) -> Server {
    let url = format!("http://{}/sdk.tgz", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = BufReader::new(stream.try_clone().unwrap());
            for line in request.lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            count.fetch_add(1, Ordering::SeqCst);
            answer(&mut stream);
        }
    });
    Server { url, asked }
}

fn sends(body: Vec<u8>) -> impl Fn(&mut TcpStream) + Send + 'static {
    move |stream| {
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
        let _ = stream.write_all(&body);
    }
}

/// An archive of `files`, whose names are written as they are, also those `tar` wouldn't write.
fn archive(files: &[(&str, &str)]) -> Vec<u8> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
    for (name, text) in files {
        let mut header = tar::Header::new_gnu();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append(&header, text.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn package(version: &str) -> String {
    format!(r#"{{"name":"{PACKAGE}","version":"{version}","scripts":{{"postinstall":"touch /tmp/ran"}}}}"#)
}

fn sdk(version: &str) -> Vec<u8> {
    let json = package(version);
    archive(&[("package/package.json", &json), ("package/sdk.mjs", "export {};\n"), ("package/a/b.txt", version)])
}

fn pin(version: &str, url: &str, archive: &[u8]) -> Pin {
    Pin { package: PACKAGE.into(), version: version.into(), url: url.into(), integrity: integrity(archive) }
}

fn store(dir: &Path, pin: Pin) -> Store {
    Store::new(dir, pin, Http::with_curl("curl"))
}

/// What's in `dir`, without the locks.
fn left(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut names: Vec<String> = names.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
    names.retain(|name| Path::new(name).extension().is_none_or(|extension| extension != "lock"));
    names.sort();
    names
}

/// `store` has nothing, and nothing half done.
fn has_nothing(store: &Store) {
    assert!(store.installed().is_none());
    assert_eq!(left(&store.dir), [""; 0]);
}

#[test]
fn the_pin_is_one_of_npms() {
    let pin = Pin::built_in();
    assert_eq!(pin.package, PACKAGE);
    assert!(pin.url.starts_with("https://registry.npmjs.org/@anthropic-ai/claude-agent-sdk/-/"), "{}", pin.url);
    assert!(pin.url.ends_with(&format!("-{}.tgz", pin.version)));
    let sum = BASE64_STANDARD.decode(pin.integrity.strip_prefix("sha512-").unwrap()).unwrap();
    assert_eq!(sum.len(), 64);
}

#[test]
fn a_good_download_is_whole_in_its_versions_folder() {
    let dir = tempfile::tempdir().unwrap();
    let good = sdk("1.0.0");
    let server = server(sends(good.clone()));
    let store = store(&dir.path().join("sdk"), pin("1.0.0", &server.url, &good));
    assert!(store.installed().is_none());
    let sdk = store.install(&|| false).unwrap();
    assert_eq!(sdk.folder, dir.path().join("sdk/1.0.0"));
    assert_eq!(fs::read_to_string(sdk.folder.join("sdk.mjs")).unwrap(), "export {};\n");
    assert_eq!(fs::read_to_string(sdk.folder.join("a/b.txt")).unwrap(), "1.0.0");
    assert_eq!(left(&store.dir), ["1.0.0"]);
    assert_eq!(store.installed().unwrap().folder, sdk.folder);
    assert_eq!(server.asked.load(Ordering::SeqCst), 1);

    // One that something broke isn't there, and a download takes its place.
    fs::remove_file(sdk.folder.join("sdk.mjs")).unwrap();
    assert!(store.installed().is_none());
    store.install(&|| false).unwrap();
    assert!(store.installed().is_some());
    assert_eq!(left(&store.dir), ["1.0.0"]);
}

#[test]
fn a_wrong_checksum_is_refused_before_unpacking() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(sends(sdk("1.0.0")));
    let store = store(dir.path(), pin("1.0.0", &server.url, b"another"));
    assert_eq!(store.install(&|| false).unwrap_err(), Problem::WrongFile);
    has_nothing(&store);
}

#[test]
fn a_cut_off_download_is_no_sdk() {
    let dir = tempfile::tempdir().unwrap();
    let good = sdk("1.0.0");
    let half = good[..good.len() / 2].to_vec();
    let length = good.len();
    let says_it_all = half.clone();
    let cut = server(move |stream| {
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n").unwrap();
        stream.write_all(&says_it_all).unwrap();
    });
    let cut_store = store(dir.path(), pin("1.0.0", &cut.url, &good));
    assert!(matches!(cut_store.install(&|| false).unwrap_err(), Problem::Broken(_)));
    has_nothing(&cut_store);

    // Nor when the server doesn't say how much there is.
    let quiet = server(move |stream| {
        write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n").unwrap();
        stream.write_all(&half).unwrap();
    });
    let quiet_store = store(dir.path(), pin("1.0.0", &quiet.url, &good));
    assert_eq!(quiet_store.install(&|| false).unwrap_err(), Problem::WrongFile);
    has_nothing(&quiet_store);
}

#[test]
fn an_unpacking_that_was_killed_isnt_installed_and_is_cleared_away() {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path(), pin("1.0.0", "http://127.0.0.1:9/", b""));
    let partial = dir.path().join(".partial-x/next");
    fs::create_dir_all(&partial).unwrap();
    fs::write(partial.join("package.json"), package("1.0.0")).unwrap();
    assert!(store.installed().is_none());
    store.remove_old();
    has_nothing(&store);
}

#[test]
fn an_error_of_npms_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(|stream| {
        let _ = stream.write_all(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    });
    let store = store(dir.path(), pin("1.0.0", &server.url, b""));
    let problem = store.install(&|| false).unwrap_err();
    assert_eq!(problem, Problem::Refused(503));
    assert_eq!(problem.to_string(), "an error there (503)");
    has_nothing(&store);
}

#[test]
fn offline_fails_and_online_again_it_works() {
    let dir = tempfile::tempdir().unwrap();
    let good = sdk("1.0.0");
    // A port that nothing listens on.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let store = store(dir.path(), pin("1.0.0", &format!("http://{port}/sdk.tgz"), &good));
    assert_eq!(store.install(&|| false).unwrap_err(), Problem::Offline);
    has_nothing(&store);
    serve(TcpListener::bind(port).unwrap(), sends(good));
    store.install(&|| false).unwrap();
    assert!(store.installed().is_some());
}

#[test]
fn a_download_nobody_waits_for_ends() {
    let dir = tempfile::tempdir().unwrap();
    let server = server(|_| std::thread::sleep(std::time::Duration::from_secs(60)));
    let store = store(dir.path(), pin("1.0.0", &server.url, b""));
    let asked = server.asked.clone();
    let started = std::time::Instant::now();
    let stopped = store.install(&|| asked.load(Ordering::SeqCst) > 0);
    assert_eq!(stopped.unwrap_err(), Problem::Stopped);
    assert!(started.elapsed().as_secs() < 30);
    has_nothing(&store);
}

#[test]
fn an_archive_that_reaches_outside_its_folder_is_refused_whole() {
    let json = package("1.0.0");
    let files = |name| archive(&[("package/package.json", &json), ("package/sdk.mjs", ""), (name, "out")]);
    let link = |kind| {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(0);
        tar.append_link(&mut header, "package/out", "/etc/passwd").unwrap();
        tar.into_inner().unwrap().finish().unwrap()
    };
    let bad = [
        files("package/../../out"),
        files("package/a/../../../out"),
        files("../out"),
        files("/tmp/agent-hub-sdk-out"),
        files("elsewhere/out"),
        files("package"),
        link(tar::EntryType::Symlink),
        link(tar::EntryType::Link),
    ];
    for (at, bad) in bad.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        // Its checksum is right: that alone doesn't let it out.
        let pin = pin("1.0.0", &server(sends(bad.clone())).url, &bad);
        let store = store(&dir.path().join("data/sdk"), pin);
        let problem = store.install(&|| false).unwrap_err();
        assert!(matches!(problem, Problem::BadArchive(_)), "{at}: {problem:?}");
        has_nothing(&store);
        assert_eq!(left(dir.path()), ["data"], "{at}");
        assert_eq!(left(&dir.path().join("data")), ["sdk"], "{at}");
    }
    assert!(!Path::new("/tmp/agent-hub-sdk-out").exists());
}

#[test]
fn another_version_takes_the_old_ones_place_once_nothing_uses_that() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (sdk("1.0.0"), sdk("1.1.0"));
    let old_store = store(dir.path(), pin("1.0.0", &server(sends(old.clone())).url, &old));
    let running = old_store.install(&|| false).unwrap();

    let new_store = store(dir.path(), pin("1.1.0", &server(sends(new.clone())).url, &new));
    assert!(new_store.installed().is_none(), "the old version isn't the one wanted");
    new_store.install(&|| false).unwrap();
    new_store.remove_old();
    assert_eq!(left(dir.path()), ["1.0.0", "1.1.0"], "an agent runs with the old one");
    assert!(running.folder.join("sdk.mjs").is_file());
    drop(running);
    // A `curl` another test is just starting holds the lock too, until it runs.
    for _ in 0..200 {
        new_store.remove_old();
        if left(dir.path()) == ["1.1.0"] {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(left(dir.path()), ["1.1.0"]);
    assert!(!dir.path().join("1.0.0.lock").exists());

    // What says it's another version than the pin isn't taken for it.
    let wrong = store(dir.path(), pin("1.2.0", &server(sends(old.clone())).url, &old));
    assert!(matches!(wrong.install(&|| false).unwrap_err(), Problem::BadArchive(_)));
}

/// The real thing, which needs the network and `make adapters`: npm's archive, and Claude Code's adapter
/// that answers with it, in an empty home. `cargo test -p ar-claude-sdk -- --ignored`
#[test]
#[ignore = "downloads from npm"]
fn npms_sdk_starts_claude_codes_adapter() {
    use std::process::{Command, Stdio};

    let program = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/adapters/bin/agent-hub-acp");
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("sdk"), Pin::built_in(), Http::system());
    let sdk = store.install(&|| false).unwrap();
    let home = dir.path().join("home");
    fs::create_dir(&home).unwrap();
    // It only asks `claude` whether it's signed in, which this one isn't.
    let mut adapter = Command::new(program)
        .arg("claude")
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .env("CLAUDE_CODE_EXECUTABLE", "/usr/bin/false")
        .env("AGENT_HUB_CLAUDE_SDK", &sdk.folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ask = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":2,"capabilities":{},"info":{"name":"agent-hub","version":"0"}}}"#;
    let mut stdin = adapter.stdin.take().unwrap();
    writeln!(stdin, "{ask}").unwrap();
    let mut answer = String::new();
    BufReader::new(adapter.stdout.take().unwrap()).read_line(&mut answer).unwrap();
    drop(stdin);
    assert!(adapter.wait().unwrap().success());
    assert!(answer.contains(r#""id":1,"result""#) && answer.contains(r#""protocolVersion":2"#), "{answer}");
}
