//! Backing up from Settings and daily, and restoring from setup: what runs, the password in the keyring, and what's
//! said of each ([`crate::backup`] does the work).

use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use gpui::{
    App, AppContext as _, Context, Entity, Global, PathPromptOptions, Subscription, Task, TaskExt as _, Window,
};

use ar_backup::{Failure, Written};
use ar_data::Actor;
use ar_store::backups::{self, BackupAction, Backups};
use ar_store::settings::store::Change;
use ar_tasks::Host;

use super::outcomes::{Kind, Outcome, clear, say};
use super::settings;
use super::settings::size_label;
use crate::backup::{self, restore};
use crate::clock::now;
use crate::{data, keyring};

/// What the outcomes are about, so that a success takes the failure before away.
const ABOUT: &str = "backup";
/// How often it's looked at whether a daily backup is due, and how long after the start for the first time.
const LOOK: Duration = Duration::from_mins(10);
const FIRST_LOOK: Duration = Duration::from_secs(30);
/// How long after a daily backup failed it's tried again, in seconds.
const RETRY: i64 = 60 * 60;

const PASSWORD: keyring::Item =
    keyring::Item { label: "Agent Hub: backup password", kind: "backup-password", url: "agent-hub://backup-password" };

/// What the app knows of the password.
#[derive(Clone)]
enum Known {
    /// The keyring hasn't answered.
    Unread,
    Read(Option<String>),
}

/// The backups at work.
pub(super) struct Runs {
    running: bool,
    password: Known,
    /// A daily one that failed isn't tried again before this time.
    retry_at: i64,
    _settings: Option<Subscription>,
}

struct TheRuns(Entity<Runs>);

impl Global for TheRuns {}

pub(super) fn runs(cx: &App) -> Entity<Runs> {
    cx.global::<TheRuns>().0.clone()
}

/// Reads the password, starts looking for a daily backup that's due, and says so after a restore.
pub(super) fn init(cx: &mut App) {
    backup::clean_up();
    let runs = cx.new(|cx: &mut Context<Runs>| {
        // Turned on, the first is made at once.
        let settings = settings::changes(cx).map(|changes| {
            cx.subscribe(&changes, |this: &mut Runs, _, change: &Change, cx| {
                if matches!(change, Change::Setting(id) if id == "backup.daily") {
                    this.retry_at = 0;
                    this.look(cx);
                }
            })
        });
        Runs { running: false, password: Known::Unread, retry_at: 0, _settings: settings }
    });
    cx.set_global(TheRuns(runs.clone()));
    read_password(cx).detach();
    runs.update(cx, |_, cx| {
        cx.spawn(async move |this, cx| {
            let mut wait = FIRST_LOOK;
            loop {
                cx.background_executor().timer(wait).await;
                wait = LOOK;
                if this.update(cx, Runs::look).is_err() {
                    break;
                }
            }
        })
        .detach();
    });
    cx.on_app_quit(|_| {
        backup::quit();
        async {}
    })
    .detach();
    if restore::was_restored() {
        // This counts as a new computer: the accounts are connected here again.
        for host in Host::ALL {
            crate::integrations::clear(host, cx).detach_and_log_err(cx);
        }
        say(
            Outcome::success(
                "Chats and bots are paused until you write to them or press Resume. Automations, daily backups, Linear \
                 and GitHub are off until you turn them on.",
            )
            .title("Your data is restored")
            .stays(),
            cx,
        );
    }
}

impl Runs {
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Whether there's a password; none while the keyring hasn't answered.
    pub fn has_password(&self) -> Option<bool> {
        match &self.password {
            Known::Unread => None,
            Known::Read(password) => Some(password.is_some()),
        }
    }

    /// Makes the daily backup, if it's due.
    fn look(&mut self, cx: &mut Context<Self>) {
        let daily = settings::store().read(|settings| settings.backup.daily && settings.backup.folder.is_some());
        let at = now();
        if !daily || self.running || at < self.retry_at {
            return;
        }
        if data::hub(cx).read(backups::read).is_ok_and(|backups| backups::is_due(&backups, at)) {
            self.start(true, cx);
        }
    }

    /// Makes a backup in the folder chosen, off the UI thread.
    pub fn start(&mut self, daily: bool, cx: &mut Context<Self>) {
        let Some(folder) = settings::store().read(|settings| settings.backup.folder.clone()) else { return };
        if self.running {
            return;
        }
        self.running = true;
        cx.notify();
        let hub = data::hub(cx);
        let password = match &self.password {
            Known::Read(password) => Task::ready(password.clone()),
            Known::Unread => read_password(cx),
        };
        let made = cx.background_spawn(async move {
            let password = password.await;
            let wanted = hub.read(backups::read).is_ok_and(|backups| backups.password);
            if wanted && password.is_none() {
                return Err(NO_PASSWORD.to_owned());
            }
            backup::back_up(&hub, &folder, password.as_deref(), daily).map(|written| (folder, written)).map_err(
                |failure| match failure {
                    Failure::Stopped => String::new(),
                    failure => failure.to_string(),
                },
            )
        });
        cx.spawn(async move |this, cx| {
            let made = made.await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                this.retry_at = if made.is_err() { now() + RETRY } else { 0 };
                cx.notify();
                match made {
                    Ok((folder, written)) => told(&folder, &written, daily, cx),
                    // Quitting, which nobody is there to hear of.
                    Err(why) if why.is_empty() => {}
                    Err(why) => say(Outcome::error(from_home(&format!("Could not back up. {why}"))).about(ABOUT), cx),
                }
            });
        })
        .detach();
    }
}

const NO_PASSWORD: &str =
    "The password isn't in the system's keyring any more: enter it again in Settings, under Storage";

/// Says what came of a backup: of a daily one only what's wrong with it.
fn told(folder: &Path, written: &Written, daily: bool, cx: &mut App) {
    let left_out = written.left_out.len();
    if left_out > 0 {
        let files = if left_out == 1 { "1 file" } else { &format!("{left_out} files") };
        let list: Vec<String> = written.left_out.iter().take(20).map(|file| file.display().to_string()).collect();
        let title = format!("Backed up without {files} that can't be read");
        say(Outcome::new(Kind::Warning, list.join("\n")).title(title).about(ABOUT).stays(), cx);
    } else if daily {
        clear(ABOUT, cx);
    } else {
        let size = size_label(written.bytes);
        say(Outcome::success(from_home(&format!("Backed up to {} · {size}", folder.display()))).about(ABOUT), cx);
    }
}

/// `text` with the paths in it from home, as people write them.
pub(super) fn from_home(text: &str) -> String {
    let home = std::env::home_dir().filter(|home| home.parent().is_some());
    home.map_or_else(|| text.to_owned(), |home| text.replace(&format!("{}{MAIN_SEPARATOR}", home.display()), "~/"))
}

/// How the last backup was, for the row in Settings.
pub(super) fn last_text(backups: &Backups, now: i64) -> Option<String> {
    let last = backups.last.as_ref()?;
    Some(format!("Backed up {} · {}", ar_store::threads::ago(now, last.at), size_label(last.bytes)))
}

/// Asks for the folder backups go to, then does `then` with the page; nothing when none is picked.
pub(super) fn choose_folder<V: 'static>(
    window: &mut Window,
    cx: &mut Context<V>,
    then: impl FnOnce(&mut V, &mut Window, &mut Context<V>) + 'static,
) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Choose".into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(paths))) = picked.await else { return };
        let Some(folder) = paths.into_iter().next() else { return };
        let _ = this.update_in(cx, |this, window, cx| {
            match settings::store().set("backup.folder", folder.display().to_string().into()) {
                Ok(_) => then(this, window, cx),
                Err(err) => say(Outcome::error(err.to_string()).about(ABOUT), cx),
            }
        });
    })
    .detach();
}

/// The file the password is in without a keyring. No backup has it.
fn password_file() -> PathBuf {
    ar_store::settings::data_dir().join("backup-password")
}

/// Whether it's kept in the file even where there's a keyring (a headless run, where one would ask to be unlocked).
fn file_only() -> bool {
    std::env::var_os(crate::mcp::KEEP_IN).is_some_and(|keep| keep == "file")
}

/// Reads the password from the keyring, or without one from its file, for [`Runs`] to know from then on.
fn read_password(cx: &mut App) -> Task<Option<String>> {
    let read = (!file_only()).then(|| keyring::read(PASSWORD, cx));
    cx.spawn(async move |cx| {
        let kept = match read {
            Some(read) => read.await.inspect_err(|err| tracing::warn!("No keyring to read from: {err:#}")).ok(),
            None => None,
        };
        let kept = match kept.flatten() {
            Some(bytes) => String::from_utf8(bytes).ok(),
            None => std::fs::read_to_string(password_file()).ok(),
        };
        let kept = kept.filter(|password| !password.is_empty());
        cx.update(|cx| {
            runs(cx).update(cx, |runs, cx| {
                cx.notify();
                // One saved or cleared while this read was under way is the one.
                if let Known::Read(known) = &runs.password {
                    return known.clone();
                }
                runs.password = Known::Read(kept.clone());
                kept
            })
        })
    })
}

/// Has the next backups encrypted with `password`.
pub(super) fn save_password(password: &str, cx: &mut App) -> Task<Result<()>> {
    let password = password.to_owned();
    let write = (!file_only()).then(|| keyring::write(PASSWORD, password.as_bytes(), cx));
    cx.spawn(async move |cx| {
        let in_keyring = match write {
            Some(write) => write.await.inspect_err(|err| tracing::warn!("No keyring to write to: {err:#}")).is_ok(),
            None => false,
        };
        if !in_keyring {
            keyring::write_file(&password_file(), &password)?;
        }
        cx.update(|cx| known(Some(password), cx))
    })
}

/// Has the next backups open to anyone.
pub(super) fn clear_password(cx: &mut App) -> Task<Result<()>> {
    let delete = (!file_only()).then(|| keyring::delete(PASSWORD, cx));
    cx.spawn(async move |cx| {
        if let Some(delete) = delete
            && let Err(err) = delete.await
        {
            tracing::warn!("Could not remove the backup password from the keyring: {err:#}");
        }
        match std::fs::remove_file(password_file()) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
        cx.update(|cx| known(None, cx))
    })
}

fn known(password: Option<String>, cx: &mut App) -> Result<()> {
    data::hub(cx).apply(&Actor::Operator, &BackupAction::Password(password.is_some()))?;
    runs(cx).update(cx, |runs, cx| {
        runs.password = Known::Read(password);
        cx.notify();
    });
    Ok(())
}

/// Starts the app again, which then puts the backup that was unpacked in place.
pub(super) fn start_again(cx: &mut App) {
    restore::start_again();
    // Where the app can't become itself anew, the system starts it once this one is gone.
    #[cfg(not(target_os = "linux"))]
    cx.restart();
    #[cfg(target_os = "linux")]
    cx.quit();
}

/// The backup a test hook picks, as headless there's no file chooser to answer (debug builds).
pub(super) fn test_file() -> Option<PathBuf> {
    std::env::var_os("AR_TEST_RESTORE_FILE").filter(|_| cfg!(debug_assertions)).map(PathBuf::from)
}
