//! Signing in to the subscriptions, and out, from the app. A sign-in is the
//! app's, not a screen's: it goes on with Settings closed, and ends with the
//! app. Its outcome is said in the status bar; rows and buttons show how it's going.

use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

pub use ar_agents::Provider;

use ar_agents::AgentKind;
use ar_pi::account::{Account as _, CALLBACK_PORT, SignInStep, SignedIn};
use gpui::{App, AppContext as _, ClipboardItem, Context, Entity, Global, Hsla, SharedString};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Sizable as _, Theme};

use super::outcomes::{Outcome, clear, say};
use crate::login_process::{self, Control, Ended, Said};

/// How long the user has to finish signing in.
const WITHIN: Duration = Duration::from_mins(15);

/// Where Claude Code is installed from.
const INSTALL_CLAUDE: &str = "https://code.claude.com/docs/en/setup";

/// Claude Code's sign-in, as `claude auth status` last said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ClaudeAccount {
    #[default]
    Unread,
    Missing,
    SignedOut,
    SignedIn {
        email: Option<String>,
        /// None with a login billed by the token.
        plan: Option<String>,
    },
    Unknown,
}

/// Something signed in or out.
#[derive(Debug, Clone, Copy)]
pub struct SignInChanged;

/// A sign-in that's waiting for the user.
pub struct Flow {
    control: Control,
    /// The address to sign in at, once it's known.
    pub link: Option<String>,
    /// What the browser ends on can be pasted: `ChatGPT`'s address when its
    /// port is taken, or Claude's code from the page the link opens.
    pub paste: bool,
}

/// What's going on with one subscription.
#[derive(Default)]
pub struct State {
    pub flow: Option<Flow>,
    pub signing_out: bool,
    /// Sign out asked to be sure.
    pub confirming: bool,
    /// Why the last sign-in didn't work.
    pub failed: Option<String>,
}

#[derive(Default)]
pub struct Subscriptions {
    chatgpt: State,
    claude: State,
    pub account: ClaudeAccount,
    reading: bool,
}

impl gpui::EventEmitter<SignInChanged> for Subscriptions {}

struct Shared(Entity<Subscriptions>);

impl Global for Shared {}

/// The app's sign-ins, to observe and to show.
pub fn global(cx: &mut App) -> Entity<Subscriptions> {
    if let Some(shared) = cx.try_global::<Shared>() {
        return shared.0.clone();
    }
    let entity = cx.new(|_| Subscriptions::default());
    cx.set_global(Shared(entity.clone()));
    entity
}

/// Reads how Claude Code's sign-in stands, as the app starts.
pub fn init(cx: &mut App) {
    global(cx).update(cx, Subscriptions::read_claude);
}

/// Where the browser comes back to; the checks have a loopback address of their own.
fn callback_host() -> Ipv4Addr {
    let test = if cfg!(debug_assertions) { std::env::var("AGENT_HUB_CHATGPT_CALLBACK").ok() } else { None };
    test.and_then(|host| host.parse().ok()).unwrap_or(Ipv4Addr::LOCALHOST)
}

fn port_is_taken() -> bool {
    TcpListener::bind((callback_host(), CALLBACK_PORT)).is_err_and(|err| err.kind() == std::io::ErrorKind::AddrInUse)
}

/// What the outcomes of signing in to `which`, or out, are about.
fn about(which: Provider) -> String {
    format!("sign-in-{}", which.name())
}

impl Subscriptions {
    pub fn state(&self, which: Provider) -> &State {
        match which {
            Provider::ChatGpt => &self.chatgpt,
            Provider::Claude => &self.claude,
        }
    }

    fn state_mut(&mut self, which: Provider) -> &mut State {
        match which {
            Provider::ChatGpt => &mut self.chatgpt,
            Provider::Claude => &mut self.claude,
        }
    }

    /// Asks Claude Code how its sign-in stands.
    pub fn read_claude(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.reading, true) {
            return;
        }
        let program = crate::agents::claude_command();
        cx.spawn(async move |this, cx| {
            let account = cx.background_spawn(async move { claude_account(program) }).await;
            let _ = this.update(cx, |this, cx| {
                this.reading = false;
                this.account = account;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn sign_in(&mut self, which: Provider, cx: &mut Context<Self>) {
        if self.state(which).flow.is_some() || self.state(which).signing_out {
            return;
        }
        let state = self.state_mut(which);
        (state.failed, state.confirming) = (None, false);
        clear(about(which), cx);
        match which {
            Provider::ChatGpt => self.sign_in_to_chatgpt(cx),
            Provider::Claude => self.sign_in_to_claude(cx),
        }
        cx.notify();
    }

    /// Stops the sign-in that's waiting; it says so by going away.
    pub fn cancel(&self, which: Provider) {
        if let Some(flow) = &self.state(which).flow {
            flow.control.stop();
        }
    }

    pub fn copy_link(&self, which: Provider, cx: &mut Context<Self>) {
        if let Some(link) = self.state(which).flow.as_ref().and_then(|flow| flow.link.clone()) {
            cx.write_to_clipboard(ClipboardItem::new_string(link));
            say(Outcome::success("Link copied"), cx);
        }
    }

    /// Gives the waiting sign-in what the user copied from the browser.
    pub fn paste(&self, which: Provider, cx: &mut Context<Self>) {
        let Some(flow) = &self.state(which).flow else { return };
        let copied = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
        match copied.trim().lines().next() {
            Some(line) => {
                flow.control.send(line);
            }
            None => say(Outcome::warning("Copy it in the browser first"), cx),
        }
    }

    fn fail(&mut self, which: Provider, why: String, cx: &mut Context<Self>) {
        tracing::info!("A {} sign-in didn't work", which.name());
        say(Outcome::error(format!("Couldn't sign in to {}: {why}", which.name())).about(about(which)), cx);
        self.state_mut(which).failed = Some(why);
    }

    fn sign_in_to_chatgpt(&mut self, cx: &mut Context<Self>) {
        let which = Provider::ChatGpt;
        let Some(helper) = ar_agents::program_path(AgentKind::Hub) else {
            return self.fail(which, "this build came without Hub".to_owned(), cx);
        };
        let paste = port_is_taken();
        let mut command = ar_pi::account::sign_in_command(&helper, false);
        command.current_dir(ar_store::settings::data_dir());
        let (control, said) = match login_process::start(command, WITHIN) {
            Ok(started) => started,
            Err(err) => return self.fail(which, format!("Hub's helper didn't start: {err}"), cx),
        };
        self.chatgpt.flow = Some(Flow { control, link: None, paste });
        cx.spawn(async move |this, cx| {
            let (mut signed, mut error): (Option<SignedIn>, Option<String>) = (None, None);
            while let Ok(said) = said.recv().await {
                match said {
                    // Never logged: what it says when done holds the tokens.
                    Said::Line(line) => match serde_json::from_str::<SignInStep>(&line) {
                        Ok(SignInStep::Url { url }) => {
                            let _ = this.update(cx, |this, cx| this.open(which, url, cx));
                        }
                        Ok(SignInStep::Done(done)) => signed = Some(done),
                        Ok(SignInStep::Failed { error: why }) => error = Some(why),
                        Ok(SignInStep::Code { .. }) | Err(_) => {}
                    },
                    Said::Ended(ended) => {
                        if let Some(signed) = signed.take() {
                            cx.background_spawn(async move { crate::chatgpt::ACCOUNT.replace(Some(signed)) }).await;
                            let _ = this.update(cx, |this, cx| {
                                this.chatgpt.flow = None;
                                say(Outcome::success("Signed in to ChatGPT").about(about(which)), cx);
                                cx.notify();
                            });
                            break;
                        }
                        let _ = this.update(cx, |this, cx| {
                            this.chatgpt.flow = None;
                            match ended {
                                Ended::Stopped => {}
                                Ended::TimedOut => this.fail(which, "it took too long".to_owned(), cx),
                                Ended::Succeeded | Ended::Failed => {
                                    let why = error.take().unwrap_or_else(|| "Hub's helper stopped".to_owned());
                                    this.fail(which, why, cx);
                                }
                            }
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    fn sign_in_to_claude(&mut self, cx: &mut Context<Self>) {
        let which = Provider::Claude;
        let Some(claude) = crate::agents::claude_command() else {
            self.account = ClaudeAccount::Missing;
            return self.fail(which, "Claude Code isn't installed".to_owned(), cx);
        };
        let mut command = std::process::Command::new(&claude);
        command.args(ar_claude::SIGN_IN_ARGS).current_dir(std::env::temp_dir());
        // The address it opens comes back by itself; the one it prints ends on a code to paste.
        let relay = crate::browser::relay(&mut command);
        let (control, said) = match login_process::start(command, WITHIN) {
            Ok(started) => started,
            Err(err) => return self.fail(which, format!("Claude Code didn't start: {err}"), cx),
        };
        self.claude.flow = Some(Flow { control, link: None, paste: true });
        cx.spawn(async move |this, cx| {
            let _relay = relay;
            while let Ok(said) = said.recv().await {
                match said {
                    // Only the address is taken from what it prints, and none of it is logged.
                    Said::Line(line) => {
                        if let Some(url) = line.split_whitespace().find(|word| word.starts_with("https://")) {
                            let url = url.to_owned();
                            let _ = this.update(cx, |this, cx| {
                                if let Some(flow) = &mut this.claude.flow {
                                    flow.link = Some(url);
                                    cx.notify();
                                }
                            });
                        }
                    }
                    Said::Ended(ended) => {
                        let account = cx.background_spawn(async move { claude_account(Some(claude)) }).await;
                        let _ = this.update(cx, |this, cx| {
                            this.claude.flow = None;
                            let signed_in = matches!(account, ClaudeAccount::SignedIn { .. });
                            this.account = account;
                            match ended {
                                Ended::Stopped => {}
                                Ended::Succeeded if signed_in => {
                                    say(Outcome::success("Signed in to Claude").about(about(which)), cx);
                                }
                                Ended::TimedOut => this.fail(which, "it took too long".to_owned(), cx),
                                Ended::Succeeded | Ended::Failed => {
                                    this.fail(which, "Claude Code didn't finish signing in".to_owned(), cx);
                                }
                            }
                            cx.emit(SignInChanged);
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Asks to be sure before signing out, or takes that back.
    pub fn confirm_sign_out(&mut self, which: Provider, confirming: bool, cx: &mut Context<Self>) {
        self.state_mut(which).confirming = confirming;
        cx.notify();
    }

    /// Opens the sign-in page, and keeps its address for the user to copy.
    fn open(&mut self, which: Provider, url: String, cx: &mut Context<Self>) {
        if let Err(err) = crate::browser::open(&url) {
            tracing::warn!("Couldn't open a browser to sign in: {err}");
            say(Outcome::error("Couldn't open the browser: copy the link instead").about(about(which)), cx);
        }
        if let Some(flow) = &mut self.state_mut(which).flow {
            flow.link = Some(url);
        }
        cx.notify();
    }

    pub fn sign_out(&mut self, which: Provider, cx: &mut Context<Self>) {
        if self.state(which).signing_out || self.state(which).flow.is_some() {
            return;
        }
        let state = self.state_mut(which);
        (state.signing_out, state.failed, state.confirming) = (true, None, false);
        match which {
            Provider::ChatGpt => {
                cx.spawn(async move |this, cx| {
                    cx.background_spawn(async { crate::chatgpt::ACCOUNT.replace(None) }).await;
                    let _ = this.update(cx, |this, cx| {
                        this.chatgpt.signing_out = false;
                        say(Outcome::success("Signed out of ChatGPT").about(about(which)), cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            Provider::Claude => {
                let program = crate::agents::claude_command();
                cx.spawn(async move |this, cx| {
                    let (signed_out, account) = cx
                        .background_spawn(async move {
                            let signed_out = program.as_deref().map(ar_claude::sign_out);
                            (signed_out, claude_account(program))
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.claude.signing_out = false;
                        this.account = account;
                        match signed_out {
                            Some(Ok(())) => say(Outcome::success("Signed out of Claude").about(about(which)), cx),
                            _ => say(Outcome::error("Couldn't sign out of Claude").about(about(which)), cx),
                        }
                        cx.emit(SignInChanged);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }
}

fn claude_account(program: Option<std::path::PathBuf>) -> ClaudeAccount {
    let Some(program) = program else { return ClaudeAccount::Missing };
    match ar_claude::auth_status(&program) {
        Some(status) if status.logged_in => {
            ClaudeAccount::SignedIn { email: status.email, plan: status.subscription_type }
        }
        Some(_) => ClaudeAccount::SignedOut,
        None => ClaudeAccount::Unknown,
    }
}

/// Where a subscription's buttons are.
#[derive(Debug, Clone, Copy)]
pub enum Spot<'a> {
    /// Its row in Settings, under this id; `usable` is false where signing in
    /// would lead nowhere.
    Row { id: &'a str, usable: bool },
    /// Where a thread needs the sign-in; `named` says which, where there's a choice.
    Thread { id: &'static str, named: bool },
}

/// The buttons that sign in to `which`, or out, as it stands: the same in
/// Settings and in a thread that needs it.
pub fn buttons(which: Provider, spot: Spot, cx: &App) -> Vec<Button> {
    let Some(shared) = cx.try_global::<Shared>().map(|shared| shared.0.clone()) else { return Vec::new() };
    let name = which.name();
    let at = match spot {
        Spot::Row { id, .. } | Spot::Thread { id, .. } => id,
    };
    let button = |id: &str, label: &'static str, accessible: String| {
        Button::new(SharedString::from(format!("subscription-{id}-{name}-{at}")))
            .label(label)
            .accessibility_label(accessible)
            .small()
            .outline()
    };
    let this = shared.read(cx);
    let state = this.state(which);
    if let Some(flow) = &state.flow {
        let mut buttons = Vec::new();
        if flow.paste {
            let what = if which == Provider::Claude { "code" } else { "address" };
            let shared = shared.clone();
            buttons.push(
                button("paste", "Paste", format!("Paste {name} {what}"))
                    .on_click(move |_, _, cx| shared.update(cx, |this, cx| this.paste(which, cx))),
            );
        }
        let copy = shared.clone();
        buttons.push(
            button("copy", "Copy link", format!("Copy {name} sign-in link"))
                .disabled(flow.link.is_none())
                .on_click(move |_, _, cx| copy.update(cx, |this, cx| this.copy_link(which, cx))),
        );
        buttons.push(
            button("cancel", "Cancel", format!("Cancel {name} sign-in"))
                .on_click(move |_, _, cx| shared.update(cx, |this, _| this.cancel(which))),
        );
        return buttons;
    }
    if which == Provider::Claude && this.account == ClaudeAccount::Missing {
        return vec![
            button("install", "Install", "Install Claude Code".to_owned())
                .on_click(|_, _, cx| cx.open_url(INSTALL_CLAUDE)),
        ];
    }
    let sign_in = |label: &'static str| {
        let shared = shared.clone();
        button("in", label, format!("Sign in to {name}"))
            .on_click(move |_, _, cx| shared.update(cx, |this, cx| this.sign_in(which, cx)))
    };
    let usable = match spot {
        // A thread asks for it, whatever was last heard of it.
        Spot::Thread { named, .. } => {
            let label = match (named, which) {
                (false, _) => "Sign in",
                (true, Provider::ChatGpt) => "Sign in to ChatGPT",
                (true, Provider::Claude) => "Sign in to Claude",
            };
            return vec![sign_in(label)];
        }
        Spot::Row { usable, .. } => usable,
    };
    let signing_out = state.signing_out;
    let signed_in = match which {
        Provider::ChatGpt => usable && crate::chatgpt::ACCOUNT.signed_in(),
        Provider::Claude => matches!(this.account, ClaudeAccount::SignedIn { .. }),
    };
    if state.confirming && signed_in {
        let (keep, out) = (shared.clone(), shared.clone());
        return vec![
            button("keep", "Cancel", format!("Stay signed in to {name}")).on_click(move |_, _, cx| {
                keep.update(cx, |this, cx| this.confirm_sign_out(which, false, cx));
            }),
            button("confirm", "Sign out", format!("Confirm signing out of {name}"))
                .danger()
                .on_click(move |_, _, cx| out.update(cx, |this, cx| this.sign_out(which, cx))),
        ];
    }
    if signed_in || signing_out {
        let shared = shared.clone();
        return vec![button("out", "Sign out", format!("Sign out of {name}")).disabled(signing_out).on_click(
            move |_, _, cx| {
                shared.update(cx, |this, cx| {
                    // Claude's is Claude Code's, used beyond this app: it says so first.
                    if which == Provider::Claude {
                        this.confirm_sign_out(which, true, cx);
                    } else {
                        this.sign_out(which, cx);
                    }
                });
            },
        )];
    }
    let unread = which == Provider::Claude && this.account == ClaudeAccount::Unread;
    vec![sign_in("Sign in").disabled(!usable || unread)]
}

/// What stands in for [`line`] of `ChatGPT` without Hub's helper, which signs in to it.
pub const WITHOUT_HUB: &str = "This build came without Hub";

/// How `which` stands, in a line.
pub fn line(which: Provider, cx: &App) -> (String, Tone) {
    let plain = |line: &str| (line.to_owned(), Tone::Plain);
    let Some(shared) = cx.try_global::<Shared>() else { return plain("Checking…") };
    let this = shared.0.read(cx);
    let state = this.state(which);
    if let Some((line, warn)) = waiting(which, cx) {
        return (line, if warn { Tone::Warning } else { Tone::Plain });
    }
    if state.signing_out {
        return plain("Signing out…");
    }
    if state.confirming {
        return ("Signs out Claude Code everywhere on this computer".to_owned(), Tone::Warning);
    }
    let failed = || state.failed.as_ref().map(|why| (format!("Error: {why}"), Tone::Error));
    let as_whom =
        |email: Option<&str>| email.map_or_else(|| "Signed in".to_owned(), |email| format!("Signed in as {email}"));
    match which {
        Provider::ChatGpt => {
            let account = &crate::chatgpt::ACCOUNT;
            if account.signed_in() {
                return (as_whom(account.email().as_deref()), Tone::Plain);
            }
            failed().unwrap_or_else(|| {
                let line = if account.ran_out() { "Needs sign-in: it ran out" } else { "Needs sign-in" };
                (line.to_owned(), Tone::Warning)
            })
        }
        Provider::Claude => match &this.account {
            ClaudeAccount::Unread => plain("Checking…"),
            ClaudeAccount::Missing => ("Claude Code isn't installed".to_owned(), Tone::Warning),
            ClaudeAccount::Unknown => ("Error: couldn't ask Claude Code".to_owned(), Tone::Error),
            ClaudeAccount::SignedOut => failed().unwrap_or(("Needs sign-in".to_owned(), Tone::Warning)),
            // Hub runs Claude on a plan alone.
            ClaudeAccount::SignedIn { plan: None, .. } => {
                ("Signed in without a Claude plan, which Hub needs".to_owned(), Tone::Warning)
            }
            ClaudeAccount::SignedIn { email, plan: Some(tier) } => {
                (format!("{} · {tier} plan", as_whom(email.as_deref())), Tone::Plain)
            }
        },
    }
}

/// How a state reads.
#[derive(Clone, Copy)]
pub enum Tone {
    Plain,
    Warning,
    Error,
}

impl Tone {
    pub fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Plain => theme.muted_foreground,
            Self::Warning => theme.warning,
            Self::Error => theme.danger,
        }
    }
}

/// What to do while a sign-in to `which` waits, and whether it needs
/// attention; none when none waits.
pub fn waiting(which: Provider, cx: &App) -> Option<(String, bool)> {
    let flow = cx.try_global::<Shared>()?.0.read(cx).state(which).flow.as_ref()?;
    Some(match which {
        Provider::ChatGpt if flow.paste => {
            (format!("Port {CALLBACK_PORT} is busy: sign in, then paste the address you land on"), true)
        }
        Provider::ChatGpt => ("Waiting for the browser. Didn't open? Copy the link".to_owned(), false),
        Provider::Claude => ("No browser? Copy the link, then paste its code".to_owned(), false),
    })
}

/// Whether `which` is known to need a sign-in before its models run: not while
/// how Claude Code stands is still unread, or couldn't be asked.
pub fn signed_out(which: Provider, cx: &App) -> bool {
    match which {
        Provider::ChatGpt => !crate::chatgpt::ACCOUNT.signed_in(),
        Provider::Claude => cx.try_global::<Shared>().is_some_and(|shared| {
            let account = &shared.0.read(cx).account;
            // Hub runs Claude on a plan alone.
            matches!(
                account,
                ClaudeAccount::Missing | ClaudeAccount::SignedOut | ClaudeAccount::SignedIn { plan: None, .. }
            )
        }),
    }
}

/// Whether a thread on Hub would still have to sign in to `which`.
pub fn lacks(which: Provider, cx: &App) -> bool {
    let Some(shared) = cx.try_global::<Shared>() else { return false };
    let this = shared.0.read(cx);
    this.state(which).flow.is_some()
        || match which {
            Provider::ChatGpt => !crate::chatgpt::ACCOUNT.signed_in(),
            Provider::Claude => !matches!(this.account, ClaudeAccount::SignedIn { plan: Some(_), .. }),
        }
}
