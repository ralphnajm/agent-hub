//! Opening a page in the user's browser from any thread.
//!
//! It goes through GPUI (`App::open_url`), which on Wayland asks the
//! compositor for an activation token from the user's click and hands it to
//! the browser. Without one, the page loads in a window that stays behind.
//!
//! A command that opens a page itself, such as Claude Code's sign-in, is given
//! the app as its `BROWSER` ([`relay`]): that run of the app only hands the
//! address back ([`hand_over`]), and the app that runs opens it.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use gpui::App;

/// Set for a command given a [`relay`]: the file its page's address goes to.
const HANDOVER: &str = "AGENT_HUB_BROWSER_PAGE";

/// Where the app's thread takes the pages to open from, once the app runs.
static PAGES: OnceLock<async_channel::Sender<String>> = OnceLock::new();

pub fn init(cx: &App) {
    let (sender, pages) = async_channel::unbounded::<String>();
    if PAGES.set(sender).is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        while let Ok(url) = pages.recv().await {
            cx.update(|cx| cx.open_url(&url));
        }
    })
    .detach();
}

/// Opens the address of what runs on this computer, an app's or a process's: the one place that says where.
pub fn open_address(url: &str, cx: &App) {
    cx.open_url(url);
}

/// Opens `url` in the user's browser and brings it to the front.
pub fn open(url: &str) -> Result<(), ar_oauth::Error> {
    if ar_oauth::test_browser().is_none()
        && let Some(pages) = PAGES.get()
        && pages.try_send(url.to_owned()).is_ok()
    {
        return Ok(());
    }
    ar_oauth::open_in_browser(url)
}

/// Opens `url` in the profile in `folder` of the user's Chrome, `chrome`. On Wayland the page may stay behind: GPUI
/// has no activation token to give but to the pages it opens itself ([`open`]), which go to no profile in particular.
pub fn open_in_chrome(chrome: &Path, folder: &str, url: &str) -> std::io::Result<()> {
    let mut command = Command::new(chrome);
    command.args(ar_tools::gateway::browser::open_args(folder, url));
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn()?;
    // It ends at once when Chrome runs already; otherwise it's Chrome itself.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Opens the pages a command asks its browser for, until dropped.
pub struct Relay {
    _open: mpsc::Sender<()>,
}

/// Has `command` hand the page it would open in a browser to the app, which
/// opens it with [`open`]. Without one, the command opens it itself.
pub fn relay(command: &mut Command) -> Option<Relay> {
    // Gone when an update replaced the app under it.
    let app = std::env::current_exe().ok().filter(|app| app.is_file())?;
    let folder = tempfile::tempdir().inspect_err(|err| tracing::warn!("Couldn't relay to the browser: {err}")).ok()?;
    let page = folder.path().join("page");
    command.env("BROWSER", app).env(HANDOVER, &page);
    let (open_until, dropped) = mpsc::channel();
    std::thread::spawn(move || {
        let _folder = folder;
        while dropped.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
            let Ok(url) = std::fs::read_to_string(&page) else { continue };
            let _ = std::fs::remove_file(&page);
            if let Err(err) = open(&url) {
                tracing::warn!("Couldn't open a browser to sign in: {err}");
            }
        }
    });
    Some(Relay { _open: open_until })
}

/// What this run of the app does as a command's browser: hands the address it
/// was given to the app that asked. None when it was run as anything else.
pub fn hand_over() -> Option<ExitCode> {
    let file = std::env::var_os(HANDOVER)?;
    let url = std::env::args_os().nth(1)?;
    write_page(Path::new(&file), &url)
}

fn write_page(file: &Path, url: &OsStr) -> Option<ExitCode> {
    // Claude Code quotes the address on Windows.
    let url = url.to_str()?.trim_matches('"');
    if !url.starts_with("https://") {
        return None;
    }
    // Renamed into place, so it's never read half written.
    let part = file.with_extension("part");
    let written = std::fs::write(&part, url).and_then(|()| std::fs::rename(&part, file));
    Some(if written.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hands_over_web_addresses_alone() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("page");
        assert!(write_page(&file, OsStr::new("--mcp-tools")).is_none());
        assert!(!file.exists());
        assert!(write_page(&file, OsStr::new("\"https://example.com/?a=1&b=2\"")).is_some());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "https://example.com/?a=1&b=2");
    }
}
