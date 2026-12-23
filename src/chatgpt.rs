//! The user's `ChatGPT` sign-in, which Agent Hub's own agent runs GPT with.
//!
//! It's kept in the system keyring, or without one in a file only the user
//! reads. A new one (from `agent-hub sign-in chatgpt`, or a refresh) is first
//! written to [`INCOMING`], a file of the same kind, and moved to where it's
//! kept by the running app: so a refresh, whose refresh token works once, is
//! on disk before its access token is used, and the sign-in command needs
//! neither a keyring nor a running app. What a turn gets is the access token
//! alone; nothing of the sign-in is logged.

use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ar_agents::mcp::Secret;
use ar_agents::{AccessToken, AgentKind};
use ar_pi::account::{Account, RefreshError, SignInStep, SignedIn, sign_in_command};
use ar_store::settings;
use gpui::{App, AppContext as _, Entity, Global};
use serde::{Deserialize, Serialize};

use crate::keyring;

/// Where a sign-in waits to be kept, in the app's data.
const INCOMING: &str = "chatgpt-sign-in.new.json";
/// Where it's kept without a keyring.
const KEPT_FILE: &str = "chatgpt-sign-in.json";
const KEYRING: keyring::Item =
    keyring::Item { label: "Agent Hub: ChatGPT sign-in", kind: "chatgpt-sign-in", url: "agent-hub://chatgpt" };
/// A token is replaced this long before it expires, as the helper asks.
const MARGIN_MS: i64 = 5 * 60_000;
/// How long the app waits for a locked keyring as it starts.
const KEYRING_WAIT: Duration = Duration::from_secs(3);
/// How often the app looks for a new sign-in.
const LOOK: Duration = Duration::from_secs(1);
const VERSION: u32 = 1;

/// The file's and the keyring's format.
#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    /// None once it stopped working.
    sign_in: Option<SignedIn>,
}

/// The sign-in in `bytes`; the parser's message could quote a token, so it isn't passed on.
fn parse(bytes: &[u8]) -> Option<Stored> {
    serde_json::from_slice::<Stored>(bytes).ok().filter(|stored| stored.version <= VERSION)
}

fn bytes(sign_in: Option<SignedIn>) -> Vec<u8> {
    serde_json::to_vec(&Stored { version: VERSION, sign_in }).unwrap_or_default()
}

/// Writes `bytes` to `path` whole, as a file only the user can read.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    // A temporary file is the user's alone from the start.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// The sign-in as one app keeps it, in the folder `dir`.
#[derive(Debug)]
pub struct Keeper {
    /// None for the app's data folder.
    dir: Option<PathBuf>,
    /// What's kept, once read.
    kept: Mutex<Option<SignedIn>>,
    /// One refresh at a time: a refresh token is spent once.
    refreshing: Mutex<()>,
    /// The sign-in stopped working, and the user hasn't signed in since.
    ran_out: AtomicBool,
}

pub static ACCOUNT: Keeper = Keeper::new(None);

impl Keeper {
    const fn new(dir: Option<PathBuf>) -> Self {
        Self { dir, kept: Mutex::new(None), refreshing: Mutex::new(()), ran_out: AtomicBool::new(false) }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.clone().unwrap_or_else(settings::data_dir).join(name)
    }

    fn kept(&self) -> MutexGuard<'_, Option<SignedIn>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The sign-in as it is now: a new one waiting, or what's kept.
    fn sign_in(&self) -> Option<SignedIn> {
        match std::fs::read(self.file(INCOMING)).ok().and_then(|bytes| parse(&bytes)) {
            Some(new) => new.sign_in,
            None => self.kept().clone(),
        }
    }

    /// Takes a new sign-in, or that the one there was stopped working.
    fn keep(&self, sign_in: Option<SignedIn>) {
        if let Err(err) = write_private(&self.file(INCOMING), &bytes(sign_in.clone())) {
            tracing::error!("Could not write the ChatGPT sign-in down: {err}");
            *self.kept() = sign_in;
        }
    }

    /// The account's email, to show as whom the user is signed in.
    pub fn email(&self) -> Option<String> {
        self.sign_in().and_then(|signed| ar_pi::account::email(&signed.access))
    }

    /// Whether the sign-in there was stopped working.
    pub fn ran_out(&self) -> bool {
        self.ran_out.load(Ordering::Relaxed)
    }

    /// Takes the user's new sign-in, or signs out: after a refresh that's
    /// running, so its token doesn't bring the old sign-in back. Blocks while
    /// it runs.
    pub fn replace(&self, sign_in: Option<SignedIn>) {
        let _turn = self.refreshing.lock().unwrap_or_else(PoisonError::into_inner);
        self.ran_out.store(false, Ordering::Relaxed);
        self.keep(sign_in);
    }

    fn refreshed(&self, program: &Path, refused: Option<i64>, now_ms: i64) -> Result<AccessToken, String> {
        // Whoever waited finds the token the one before got.
        let _turn = self.refreshing.lock().unwrap_or_else(PoisonError::into_inner);
        let signed = self.sign_in().ok_or_else(|| "Hub isn't signed in to ChatGPT".to_owned())?;
        if signed.expires - MARGIN_MS > now_ms && refused != Some(signed.expires) {
            return Ok(token(&signed));
        }
        match ar_pi::account::refresh(program, &signed.refresh) {
            Ok(fresh) => {
                let token = token(&fresh);
                self.keep(Some(fresh));
                Ok(token)
            }
            Err(RefreshError::SignInAgain) => {
                // Unless the user signed in again meanwhile.
                if self.sign_in().as_ref() == Some(&signed) {
                    tracing::info!("The ChatGPT sign-in ran out: the user signs in again");
                    self.ran_out.store(true, Ordering::Relaxed);
                    self.keep(None);
                }
                Err("The ChatGPT sign-in ran out".to_owned())
            }
            Err(RefreshError::Failed(why)) => Err(format!("Couldn't refresh the ChatGPT sign-in: {why}")),
        }
    }
}

fn token(signed: &SignedIn) -> AccessToken {
    AccessToken { access: Secret::new(signed.access.clone()), expires: signed.expires }
}

fn now_ms() -> i64 {
    i64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis()).unwrap_or(i64::MAX)
}

impl Account for Keeper {
    fn signed_in(&self) -> bool {
        self.sign_in().is_some()
    }

    fn current(&self) -> Option<AccessToken> {
        self.sign_in().as_ref().map(token)
    }

    fn fresh(&self, program: &Path, refused: Option<i64>) -> Result<AccessToken, String> {
        self.refreshed(program, refused, now_ms())
    }

    fn sign_in_command(&self) -> String {
        // An AppImage's own binary is at another path every start.
        let program = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok());
        let program = program.map_or_else(|| "agent-hub".to_owned(), |path| path.display().to_string());
        let program = if program.contains(' ') { format!("\"{program}\"") } else { program };
        format!("{program} sign-in chatgpt")
    }
}

/// Told when the user signs in, or the sign-in stops working.
pub struct Changed;

struct Notifier(Entity<Changed>);

impl Global for Notifier {}

/// What to observe to hear of [`Changed`].
pub fn changes(cx: &mut App) -> Entity<Changed> {
    if let Some(notifier) = cx.try_global::<Notifier>() {
        return notifier.0.clone();
    }
    let entity = cx.new(|_| Changed);
    cx.set_global(Notifier(entity.clone()));
    entity
}

fn changed(cx: &mut App) {
    changes(cx).update(cx, |_, cx| cx.notify());
}

/// Whether the keyring is left alone, as for the MCP servers' values.
fn file_only() -> bool {
    std::env::var_os(crate::mcp::KEEP_IN).is_some_and(|keep| keep == "file")
}

fn hub_is_on() -> bool {
    crate::data::settings().read(|settings| settings.agent_enabled(AgentKind::Hub))
}

fn read_file() -> Option<SignedIn> {
    std::fs::read(ACCOUNT.file(KEPT_FILE)).ok().and_then(|bytes| parse(&bytes))?.sign_in
}

/// Takes what the keyring said, or the file's without one.
fn take(read: anyhow::Result<Option<Vec<u8>>>) {
    *ACCOUNT.kept() = match read {
        Ok(Some(bytes)) => parse(&bytes).and_then(|stored| stored.sign_in),
        // What a run without a keyring left in the file moves over at the next refresh.
        Ok(None) => read_file(),
        Err(err) => {
            tracing::warn!("No keyring to keep the ChatGPT sign-in in ({err:#}): it's kept in a file");
            read_file()
        }
    };
}

/// Reads the sign-in once Hub is on, and keeps the new ones from then on. The
/// keyring is never asked while Hub is off.
pub fn init(cx: &mut App) {
    let mut loaded = false;
    if hub_is_on() {
        loaded = true;
        if file_only() {
            *ACCOUNT.kept() = read_file();
        } else {
            let read = keyring::read(KEYRING, cx);
            // Threads resumed as the app starts need it: wait a moment, no longer.
            match cx.foreground_executor().block_with_timeout(KEYRING_WAIT, read) {
                Ok(read) => take(read),
                Err(read) => {
                    tracing::warn!("The keyring is slow to answer: Hub isn't signed in until it does");
                    cx.spawn(async move |cx| {
                        let read = read.await;
                        cx.update(|cx| {
                            take(read);
                            changed(cx);
                        });
                    })
                    .detach();
                }
            }
        }
    }
    cx.spawn(async move |cx| {
        // A sign-out the keyring wouldn't take: it stays written down, and is tried again next start.
        let mut stuck = None;
        loop {
            cx.background_executor().timer(LOOK).await;
            if !loaded && cx.update(|_| hub_is_on()) {
                loaded = true;
                if file_only() {
                    *ACCOUNT.kept() = read_file();
                } else {
                    let read = cx.update(|cx| keyring::read(KEYRING, cx)).await;
                    take(read);
                }
                cx.update(changed);
            }
            let incoming = ACCOUNT.file(INCOMING);
            let Ok(new) = std::fs::read(&incoming) else { continue };
            if stuck.as_ref() == Some(&new) {
                continue;
            }
            let Some(stored) = parse(&new) else {
                tracing::error!("Could not read the new ChatGPT sign-in; it's left out");
                let _ = std::fs::remove_file(&incoming);
                continue;
            };
            let mut in_keyring = false;
            if !file_only() {
                let write = cx.update(|cx| match &stored.sign_in {
                    Some(_) => keyring::write(KEYRING, &new, cx),
                    None => keyring::delete(KEYRING, cx),
                });
                match write.await {
                    Ok(()) => in_keyring = true,
                    Err(err) => tracing::warn!("Could not write to the keyring ({err:#}): a file is kept instead"),
                }
            }
            let file = ACCOUNT.file(KEPT_FILE);
            if in_keyring || stored.sign_in.is_none() {
                let _ = std::fs::remove_file(&file);
            } else if let Err(err) = write_private(&file, &new) {
                tracing::error!("Could not save the ChatGPT sign-in in {}: {err}", file.display());
                continue;
            }
            let was = ACCOUNT.kept().is_some();
            *ACCOUNT.kept() = stored.sign_in;
            // Unless another arrived while this one was being kept.
            if !in_keyring && !file_only() && ACCOUNT.sign_in().is_none() {
                stuck = Some(new);
            } else if std::fs::read(&incoming).is_ok_and(|now| now == new) {
                let _ = std::fs::remove_file(&incoming);
            }
            // A refresh changes nothing anyone shows.
            if was != ACCOUNT.kept().is_some() {
                cx.update(changed);
            }
        }
    })
    .detach();
}

/// `agent-hub sign-in chatgpt [--device]`, run by the user in a terminal.
pub fn sign_in(args: &[String]) -> ExitCode {
    let device = match args {
        [what] if what == "chatgpt" => false,
        [what, how] if what == "chatgpt" && how == "--device" => true,
        _ => {
            eprintln!("Usage: agent-hub sign-in chatgpt [--device]");
            return ExitCode::from(2);
        }
    };
    let Some(helper) = ar_agents::program_path(AgentKind::Hub) else {
        eprintln!("agent-hub: this build came without Hub's helper, which signs in");
        return ExitCode::FAILURE;
    };
    match run_sign_in(&helper, device) {
        Ok(signed) => {
            ACCOUNT.replace(Some(signed));
            say("Signed in to ChatGPT. Agent Hub takes it up by itself.");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("agent-hub: couldn't sign in: {err}");
            ExitCode::FAILURE
        }
    }
}

/// A line for the person at the terminal.
fn say(line: &str) {
    // A closed terminal has nobody to tell.
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn run_sign_in(helper: &Path, device: bool) -> anyhow::Result<SignedIn> {
    let mut child = sign_in_command(helper, device).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let (mut input, output) = (child.stdin.take(), child.stdout.take());
    // What the user pastes goes to the helper.
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let Some(input) = input.as_mut() else { return };
            if writeln!(input, "{line}").and_then(|()| input.flush()).is_err() {
                return;
            }
        }
    });
    let mut done = None;
    for line in std::io::BufReader::new(output.ok_or_else(|| anyhow::anyhow!("no output"))?).lines() {
        match serde_json::from_str::<SignInStep>(&line?) {
            Ok(SignInStep::Url { url }) => say(&format!(
                "Open this address in your browser to sign in to ChatGPT:\n\n  {url}\n\n\
                 If the browser can't reach this computer, paste the address it ends on here."
            )),
            Ok(SignInStep::Code { url, code }) => say(&format!("Open {url} and enter the code {code}")),
            Ok(SignInStep::Done(signed)) => done = Some(signed),
            Ok(SignInStep::Failed { error }) => anyhow::bail!(error),
            Err(_) => {}
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    done.ok_or_else(|| anyhow::anyhow!("the helper ended before it signed in"))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// A helper whose `--refresh` takes a moment and refuses a refresh token it has seen.
    fn helper(dir: &Path) -> PathBuf {
        let path = dir.join("helper.sh");
        let script = format!(
            "#!/bin/sh\nread -r input\nused=\"{0}/used\"\ntoken=$(printf '%s' \"$input\" | cut -d'\"' -f4)\n\
             if grep -qx \"$token\" \"$used\" 2>/dev/null; then echo '{{\"error\":\"reused\",\"signIn\":true}}'; exit 0; fi\n\
             echo \"$token\" >>\"$used\"\nsleep 0.2\nn=$(wc -l <\"$used\")\n\
             echo \"{{\\\"access\\\":\\\"access-$n\\\",\\\"refresh\\\":\\\"refresh-$n\\\",\\\"expires\\\":$((9000000000000 + n))}}\"\n",
            dir.display()
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn signed(expires: i64) -> SignedIn {
        SignedIn { access: "access-0".into(), refresh: "refresh-0".into(), expires }
    }

    #[test]
    fn two_that_need_a_refresh_at_once_keep_the_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let helper = helper(dir.path());
        let keeper = Keeper::new(Some(dir.path().to_path_buf()));
        keeper.keep(Some(signed(1000)));
        let both: Vec<_> = std::thread::scope(|scope| {
            let asked: Vec<_> = (0..2).map(|_| scope.spawn(|| keeper.refreshed(&helper, None, 1000))).collect();
            asked.into_iter().map(|asked| asked.join().unwrap().unwrap()).collect()
        });
        assert_eq!(both[0], both[1]);
        assert_eq!(both[0].access.expose(), "access-1");
        // A token the backend refused is replaced even before it expires, once.
        let refused = Some(both[0].expires);
        for _ in 0..2 {
            assert_eq!(keeper.refreshed(&helper, refused, 1000).unwrap().access.expose(), "access-2");
        }
        assert_eq!(keeper.sign_in().unwrap().refresh, "refresh-2");
        // Written down for the next run, for the user alone.
        let file = dir.path().join(INCOMING);
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(Keeper::new(Some(dir.path().to_path_buf())).signed_in());
    }

    #[test]
    fn a_refresh_token_that_stopped_working_signs_out_and_nothing_shows_it() {
        let dir = tempfile::tempdir().unwrap();
        let helper = helper(dir.path());
        std::fs::write(dir.path().join("used"), "refresh-0\n").unwrap();
        let keeper = Keeper::new(Some(dir.path().to_path_buf()));
        keeper.keep(Some(signed(1000)));
        assert!(!format!("{:?}", keeper.sign_in()).contains("refresh-0"));
        let err = keeper.refreshed(&helper, None, 1000).unwrap_err();
        assert!(err.starts_with("The ChatGPT sign-in ran out") && !err.contains("refresh-0"), "{err}");
        assert!(!keeper.signed_in() && keeper.current().is_none());
        let err = keeper.refreshed(&helper, None, 1000).unwrap_err();
        assert!(err.contains("isn't signed in to ChatGPT"), "{err}");
    }
}
