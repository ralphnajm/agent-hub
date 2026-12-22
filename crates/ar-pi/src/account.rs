//! The `ChatGPT` sign-in Agent Hub's own agent runs GPT with. The app keeps it
//! ([`Account`]); what needs OpenAI (signing in, refreshing, reading usage,
//! naming a chat) is one run of the helper each, with the secrets on its
//! standard input and output, never in its arguments or environment.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context as _, Result};
use ar_agents::AccessToken;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{WITHOUT_ENV, wire};

/// The model provider the sign-in is for, as the helper names its models.
pub const PROVIDER: &str = "openai-codex";

/// The app's keeper of the sign-in.
pub trait Account: Send + Sync + std::fmt::Debug {
    fn signed_in(&self) -> bool;

    /// The access token as it is, which may have expired: what a session
    /// starts with, without waiting for a refresh.
    fn current(&self) -> Option<AccessToken>;

    /// A token that works, refreshed first when it has expired, is about to,
    /// or is the one that expires at `refused`. One refresh runs at a time,
    /// with the helper at `program`, and whoever waited gets its token. Blocks
    /// on the network: call it off the UI thread.
    ///
    /// # Errors
    ///
    /// Says why there's no token, such as that the user has to sign in.
    fn fresh(&self, program: &Path, refused: Option<i64>) -> Result<AccessToken, String>;

    /// The command that signs in, for the user to run in a terminal.
    fn sign_in_command(&self) -> String;
}

/// A sign-in as the helper makes or refreshes it, whole.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedIn {
    pub access: String,
    /// Works once: each refresh gives the next one.
    pub refresh: String,
    /// When `access` stops working, in Unix milliseconds.
    pub expires: i64,
}

impl std::fmt::Debug for SignedIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignedIn").field("expires", &self.expires).finish_non_exhaustive()
    }
}

/// Why a refresh gave no token.
#[derive(Debug, PartialEq, Eq)]
pub enum RefreshError {
    /// The refresh token doesn't work any more: the user signs in again.
    SignInAgain,
    /// It couldn't be done now, such as offline.
    Failed(String),
}

/// Runs the helper's account mode `args` with `input`, and reads what it prints.
fn run(program: &Path, args: &[&str], input: &str, timeout: Duration) -> Result<String> {
    let folder = tempfile::tempdir()?;
    let mut command = Command::new(program);
    for name in WITHOUT_ENV {
        command.env_remove(name);
    }
    command.args(args).current_dir(folder.path());
    let output = ar_agents::supervisor::run_with_input(&mut command, Some(input), timeout, || false)?;
    anyhow::ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr).trim());
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Spends `refresh` for the next sign-in.
///
/// # Errors
///
/// Says whether the user has to sign in again. Never holds a token.
pub fn refresh(program: &Path, refresh: &str) -> Result<SignedIn, RefreshError> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Answer {
        Signed(SignedIn),
        Failed {
            error: String,
            #[serde(default, rename = "signIn")]
            sign_in: bool,
        },
    }
    let input = json!({"refresh": refresh}).to_string();
    let failed = |err: String| RefreshError::Failed(err);
    let out =
        run(program, &["--refresh"], &input, Duration::from_secs(45)).map_err(|err| failed(format!("{err:#}")))?;
    match serde_json::from_str(&out) {
        Ok(Answer::Signed(signed)) => Ok(signed),
        Ok(Answer::Failed { sign_in: true, .. }) => Err(RefreshError::SignInAgain),
        Ok(Answer::Failed { error, .. }) => Err(failed(error)),
        // The parser's message could quote what it read: it isn't passed on.
        Err(_) => Err(failed("The helper's answer to the refresh can't be read".to_owned())),
    }
}

/// The plan's usage; `None` when the token is refused.
pub(crate) fn usage(program: &Path, access: &str) -> Result<Option<wire::Limits>> {
    #[derive(Deserialize)]
    struct Refused {
        refused: bool,
    }
    let out = run(program, &["--usage"], &json!({"access": access}).to_string(), Duration::from_secs(30))?;
    if serde_json::from_str::<Refused>(&out).is_ok_and(|answer| answer.refused) {
        return Ok(None);
    }
    serde_json::from_str(&out).map(Some).context("Couldn't read the helper's usage")
}

/// What a small model says when asked `prompt`.
pub(crate) fn title(program: &Path, token: &AccessToken, prompt: &str) -> Result<String> {
    let token = json!({"provider": PROVIDER, "access": token.access.expose(), "expires": token.expires});
    run(program, &["--title"], &json!({"prompt": prompt, "token": token}).to_string(), Duration::from_secs(45))
}
