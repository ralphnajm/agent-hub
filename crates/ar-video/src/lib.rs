//! Videos, without a media library: what kind a file's bytes are ([`container`]), and, with the
//! `ffmpeg` installed on the machine run as a process, how long one is and a still picture of it
//! ([`Stills`]). A video can come from a stranger, so `ffmpeg` is only let at local files, with
//! the demuxer its bytes call for, never through a shell, and only for a while.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The widest a still is made: twice the widest a video shows.
const STILL_WIDTH: u32 = 1120;
/// The longest a run of `ffmpeg` or `ffprobe` takes before it's ended.
const TIMEOUT: Duration = Duration::from_secs(10);
/// How many videos are looked at at a time.
const AT_ONCE: usize = 2;
/// How much of a file says what it is.
const HEAD: usize = 64;

/// A kind of video file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Mov,
    WebM,
}

impl Container {
    /// What a file of it is named after its dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::WebM => "webm",
        }
    }

    /// The `ffmpeg` demuxer that reads it.
    fn demuxer(self) -> &'static str {
        match self {
            Self::Mp4 | Self::Mov => "mov",
            Self::WebM => "matroska",
        }
    }
}

/// The kind of video that starts with `bytes`, if it's one.
pub fn container(bytes: &[u8]) -> Option<Container> {
    if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        // EBML: WebM says so in its header; other Matroska files aren't taken.
        let head = &bytes[..bytes.len().min(HEAD)];
        return head.windows(4).any(|window| window == b"webm").then_some(Container::WebM);
    }
    if bytes.get(4..8) != Some(b"ftyp") {
        return None;
    }
    let brand = bytes.get(8..12)?;
    if brand == b"qt  " {
        return Some(Container::Mov);
    }
    // Pictures (HEIC, AVIF) and sound come in the same boxes under other brands.
    ["iso", "mp4", "avc", "M4V", "dash", "MSNV"]
        .iter()
        .any(|known| brand.starts_with(known.as_bytes()))
        .then_some(Container::Mp4)
}

/// What a video is like.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    pub width: u32,
    pub height: u32,
    /// How long it runs; unknown for some recordings.
    pub seconds: Option<f64>,
    /// Whether it has sound.
    pub audio: bool,
}

/// A video's still, and what was found of it on the way.
#[derive(Debug, Clone, PartialEq)]
pub struct Still {
    /// The picture, a JPEG.
    pub path: PathBuf,
    pub probe: Probe,
}

/// Why there's no still of a video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// There's no `ffmpeg` here.
    Missing,
    /// It isn't a video this knows, or `ffmpeg` couldn't read it.
    Unreadable(String),
    /// It took too long.
    TimedOut,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("ffmpeg isn't installed"),
            Self::Unreadable(why) => write!(f, "The video couldn't be read: {why}"),
            Self::TimedOut => f.write_str("ffmpeg took too long"),
        }
    }
}

impl std::error::Error for Error {}

/// The `ffmpeg` and `ffprobe` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Tools {
    /// The machine's: on `PATH`, else where Homebrew puts them.
    pub fn find() -> Option<Self> {
        Self::find_in(std::env::var_os("PATH").as_deref())
    }

    fn find_in(path: Option<&OsStr>) -> Option<Self> {
        let mut dirs: Vec<PathBuf> = path.map(std::env::split_paths).into_iter().flatten().collect();
        // An app opened from the Finder doesn't get the shell's `PATH`.
        if cfg!(target_os = "macos") {
            dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        }
        let program = |name: &str| {
            let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
            dirs.iter().filter(|dir| dir.is_absolute()).map(|dir| dir.join(&name)).find(|path| path.is_file())
        };
        Some(Self { ffmpeg: program("ffmpeg")?, ffprobe: program("ffprobe")? })
    }

    /// What the video at `path` is like.
    pub fn probe(&self, path: &Path) -> Result<Probe, Error> {
        let container = read_container(path)?;
        let mut command = quiet(&self.ffprobe);
        command.args(["-v", "error", "-protocol_whitelist", "file,pipe", "-f", container.demuxer()]);
        command.args(["-print_format", "json", "-show_streams", "-show_format", "-i"]).arg(input(path)?);
        parse(&run(command, TIMEOUT)?)
    }

    /// Writes a still of the video at `path`, `from` this many seconds in, to `to`.
    fn frame(&self, path: &Path, container: Container, from: f64, to: &Path) -> Result<(), Error> {
        let mut command = quiet(&self.ffmpeg);
        command.args(["-nostdin", "-v", "error", "-y", "-protocol_whitelist", "file,pipe"]);
        command.args(["-f", container.demuxer(), "-ss", &format!("{from:.3}"), "-i"]).arg(input(path)?);
        let scale = format!("scale='min({STILL_WIDTH},iw)':-2:out_range=full,format=yuvj420p");
        command.args(["-an", "-sn", "-frames:v", "1", "-vf", &scale, "-c:v", "mjpeg", "-q:v", "3"]);
        command.args(["-f", "image2", "-update", "1"]).arg(output(to));
        run(command, TIMEOUT)?;
        // Seeking past the end writes nothing, and doesn't fail.
        match std::fs::metadata(to) {
            Ok(meta) if meta.len() > 0 => Ok(()),
            _ => Err(Error::Unreadable("It has no picture".into())),
        }
    }
}

/// `path` as `ffmpeg` can't take for anything but a file, whatever its name.
fn input(path: &Path) -> Result<OsString, Error> {
    let path = std::path::absolute(path).map_err(|error| Error::Unreadable(error.to_string()))?;
    Ok(output(&path))
}

fn output(path: &Path) -> OsString {
    let mut argument = OsString::from("file:");
    argument.push(path);
    argument
}

fn read_container(path: &Path) -> Result<Container, Error> {
    let mut head = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(HEAD as u64).read_to_end(&mut head))
        .map_err(|error| Error::Unreadable(error.to_string()))?;
    container(&head).ok_or_else(|| Error::Unreadable("It isn't an MP4, MOV or WebM file".into()))
}

fn quiet(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW: no console flashes up.
        command.creation_flags(0x0800_0000);
    }
    command
}

/// What `command` writes, ended after `timeout`.
fn run(mut command: Command, timeout: Duration) -> Result<Vec<u8>, Error> {
    let mut child = command.spawn().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Error::Missing,
        _ => Error::Unreadable(error.to_string()),
    })?;
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(stdout) = stdout {
            // A probe is a few kilobytes; a file made to say more is cut off.
            let _ = stdout.take(1 << 20).read_to_end(&mut out);
        }
        out
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(reader.join().unwrap_or_default()),
            Ok(Some(status)) => return Err(Error::Unreadable(format!("ffmpeg ended with {status}"))),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::TimedOut);
            }
            Err(error) => return Err(Error::Unreadable(error.to_string())),
        }
    }
}

fn parse(json: &[u8]) -> Result<Probe, Error> {
    let value: serde_json::Value =
        serde_json::from_slice(json).map_err(|error| Error::Unreadable(error.to_string()))?;
    let streams = value["streams"].as_array().map_or(&[][..], Vec::as_slice);
    let of = |kind: &str| streams.iter().find(|stream| stream["codec_type"] == kind);
    let video = of("video").ok_or_else(|| Error::Unreadable("It has no picture".into()))?;
    let size = |key: &str| video[key].as_u64().and_then(|size| u32::try_from(size).ok()).unwrap_or(0);
    let seconds = [&value["format"]["duration"], &video["duration"]]
        .into_iter()
        .filter_map(|duration| duration.as_str()?.parse::<f64>().ok())
        .find(|seconds| seconds.is_finite() && *seconds > 0.);
    Ok(Probe { width: size("width"), height: size("height"), seconds, audio: of("audio").is_some() })
}

/// The stills kept in a folder, each made once for a file as it is.
#[derive(Debug)]
pub struct Stills {
    dir: PathBuf,
    /// What couldn't be had, not tried again while this runs.
    failed: Mutex<HashSet<String>>,
    running: Mutex<usize>,
    free: Condvar,
}

impl Stills {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), failed: Mutex::default(), running: Mutex::new(0), free: Condvar::new() }
    }

    /// The still of the video at `path`: the one kept, else one made now with `tools`, a second
    /// in, or of its first frame when it's shorter. Waits for its turn, so not for the UI thread.
    pub fn still(&self, path: &Path, tools: Option<&Tools>) -> Result<Still, Error> {
        let key = key(path)?;
        let picture = self.dir.join(format!("{key}.jpg"));
        let about = self.dir.join(format!("{key}.json"));
        let kept = || {
            let probe = serde_json::from_slice(&std::fs::read(&about).ok()?).ok()?;
            picture.is_file().then(|| Still { path: picture.clone(), probe })
        };
        if let Some(still) = kept() {
            return Ok(still);
        }
        let tools = tools.ok_or(Error::Missing)?;
        if lock(&self.failed).contains(&key) {
            return Err(Error::Unreadable("It couldn't be read before".into()));
        }
        let mut running = lock(&self.running);
        while *running >= AT_ONCE {
            running = self.free.wait(running).unwrap_or_else(PoisonError::into_inner);
        }
        *running += 1;
        drop(running);
        // Another may have made it meanwhile.
        let made = kept().map_or_else(|| self.make(path, tools, &picture, &about), Ok);
        *lock(&self.running) -= 1;
        self.free.notify_one();
        if let Err(error) = &made
            && *error != Error::Missing
        {
            lock(&self.failed).insert(key);
        }
        made
    }

    fn make(&self, path: &Path, tools: &Tools, picture: &Path, about: &Path) -> Result<Still, Error> {
        let probe = tools.probe(path)?;
        let container = read_container(path)?;
        let failed = |error: std::io::Error| Error::Unreadable(error.to_string());
        std::fs::create_dir_all(&self.dir).map_err(failed)?;
        let part = picture.with_extension("part");
        let from = if probe.seconds.is_some_and(|seconds| seconds <= 1.) { 0. } else { 1. };
        let mut made = tools.frame(path, container, from, &part);
        if made.is_err() && from > 0. {
            made = tools.frame(path, container, 0., &part);
        }
        let done = made.and_then(|()| {
            std::fs::rename(&part, picture)
                .and_then(|()| std::fs::write(about, serde_json::to_vec(&probe)?))
                .map_err(failed)
        });
        if done.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        done.map(|()| Still { path: picture.to_path_buf(), probe })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a still is kept under: the file's path, size and time of change.
fn key(path: &Path) -> Result<String, Error> {
    let meta = std::fs::metadata(path).map_err(|error| Error::Unreadable(error.to_string()))?;
    let changed = meta.modified().ok().and_then(|at| at.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
    let name = format!("{}\0{}\0{}", path.display(), meta.len(), changed.as_nanos());
    Ok(uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, name.as_bytes()).simple().to_string())
}

/// How long `seconds` is for people: `0:42`, `1:02:03`.
pub fn length_label(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let all = seconds.max(0.).round() as u64;
    let (hours, minutes, seconds) = (all / 3600, all / 60 % 60, all % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MP4: &[u8] = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2";

    #[test]
    fn videos_are_known_by_their_bytes() {
        assert_eq!(container(MP4), Some(Container::Mp4));
        assert_eq!(container(b"\0\0\0\x14ftypqt  \0\0\x02\0"), Some(Container::Mov));
        assert_eq!(container(b"\x1a\x45\xdf\xa3\x9f\x42\x82\x84webm"), Some(Container::WebM));
        for other in [
            &b"\x1a\x45\xdf\xa3\x9f\x42\x82\x88matroska"[..],
            b"\0\0\0\x18ftypheic\0\0\0\0",
            b"\0\0\0\x18ftypavif\0\0\0\0",
            b"\x89PNG\r\n\x1a\n",
            b"#EXTM3U\n",
            b"",
        ] {
            assert_eq!(container(other), None, "{other:?}");
        }
    }

    #[test]
    fn lengths_read_as_a_players() {
        assert_eq!(length_label(0.4), "0:00");
        assert_eq!(length_label(42.2), "0:42");
        assert_eq!(length_label(62.), "1:02");
        assert_eq!(length_label(3723.), "1:02:03");
    }

    /// `ffmpeg` and `ffprobe` that are shell scripts: the probe says `probe`, and the frame does
    /// `frame`, its output's path in `$out`.
    #[cfg(unix)]
    fn fake(dir: &Path, probe: &str, frame: &str) -> Tools {
        use std::os::unix::fs::PermissionsExt as _;
        let script = |name: &str, body: String| {
            let program = dir.join(name);
            std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            program
        };
        let log = dir.join("log");
        Tools {
            ffprobe: script("ffprobe", format!("echo \"probe $*\" >> '{}'\n{probe}", log.display())),
            ffmpeg: script(
                "ffmpeg",
                format!("echo \"frame $*\" >> '{}'\nfor out; do :; done; out=${{out#file:}}\n{frame}", log.display()),
            ),
        }
    }

    #[cfg(unix)]
    const PROBE: &str = r#"echo '{"streams":[{"codec_type":"video","width":640,"height":360},{"codec_type":"audio"}],"format":{"duration":"42.5"}}'"#;

    #[cfg(unix)]
    #[test]
    fn a_still_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("concat:a.mp4");
        std::fs::write(&clip, MP4).unwrap();
        let tools = fake(dir.path(), PROBE, "printf jpeg > \"$out\"");
        let stills = Stills::new(dir.path().join("stills"));
        let still = stills.still(&clip, Some(&tools)).unwrap();
        assert_eq!(still.probe, Probe { width: 640, height: 360, seconds: Some(42.5), audio: true });
        assert_eq!(std::fs::read(&still.path).unwrap(), b"jpeg");
        // Kept: the next run of the app has it too, even without ffmpeg.
        assert_eq!(Stills::new(dir.path().join("stills")).still(&clip, None).unwrap(), still);
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(log.contains("-protocol_whitelist file,pipe -f mov"), "{log}");
        assert!(log.contains(&format!("-i file:{}", clip.display())), "{log}");
        assert!(log.contains("-nostdin") && log.contains("-ss 1.000"), "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn a_failure_is_remembered_and_a_missing_ffmpeg_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("a.mp4");
        std::fs::write(&clip, MP4).unwrap();
        let stills = Stills::new(dir.path().join("stills"));
        assert_eq!(stills.still(&clip, None), Err(Error::Missing));
        let failing = fake(dir.path(), PROBE, "exit 1");
        assert!(matches!(stills.still(&clip, Some(&failing)), Err(Error::Unreadable(_))));
        let working = fake(dir.path(), PROBE, "printf jpeg > \"$out\"");
        assert!(stills.still(&clip, Some(&working)).is_err(), "not tried again");
        assert!(std::fs::read_dir(dir.path().join("stills")).unwrap().next().is_none());

        // What isn't a video never reaches ffmpeg.
        let text = dir.path().join("b.mp4");
        std::fs::write(&text, "#EXTM3U").unwrap();
        let none = Tools { ffmpeg: "/nonexistent".into(), ffprobe: "/nonexistent".into() };
        assert!(matches!(stills.still(&text, Some(&none)), Err(Error::Unreadable(_))));
    }

    #[cfg(unix)]
    #[test]
    fn a_run_that_takes_too_long_is_ended() {
        let mut command = Command::new("sleep");
        command.arg("30").stdout(Stdio::piped());
        let started = Instant::now();
        assert_eq!(run(command, Duration::from_millis(100)), Err(Error::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_programs_are_found_on_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let name = |name: &str| dir.path().join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(name("ffmpeg"), "").unwrap();
        std::fs::write(name("ffprobe"), "").unwrap();
        let found = Tools::find_in(Some(dir.path().as_os_str())).unwrap();
        assert_eq!(found, Tools { ffmpeg: name("ffmpeg"), ffprobe: name("ffprobe") });
    }
}
