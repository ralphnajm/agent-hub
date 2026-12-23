//! Signing in to the subscriptions, and out, from the app. A sign-in is the
//! app's, not a screen's: it goes on with Settings closed, and ends with the
//! app. Its outcome is a toast; rows and buttons show how it's going.

use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

use ar_agents::AgentKind;
use ar_pi::account::{CALLBACK_PORT, SignInStep, SignedIn};
use gpui::{App, AppContext as _, ClipboardItem, Context, Entity, Global};
use gpui_component::notification::Notification;

use super::notifications::toast;
use crate::login_process::{self, Control, Ended, Said};

/// How long the user has to finish signing in.
const WITHIN: Duration = Duration::from_mins(15);

/// A subscription the user signs in to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subscription {
    ChatGpt,
}

impl Subscription {
    pub fn name(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT",
        }
    }
}

/// A sign-in that's waiting for the user.
pub struct Flow {
    control: Control,
    /// The address to sign in at, once it's known.
    pub link: Option<String>,
    /// The browser can't come back to the app: the user pastes what it ends on.
    pub paste: bool,
}

/// What's going on with one subscription.
#[derive(Default)]
pub struct State {
    pub flow: Option<Flow>,
    pub signing_out: bool,
    /// Why the last sign-in didn't work.
    pub failed: Option<String>,
}

#[derive(Default)]
pub struct Subscriptions {
    chatgpt: State,
}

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

/// Where the browser comes back to; the checks have a loopback address of their own.
fn callback_host() -> Ipv4Addr {
    let test = if cfg!(debug_assertions) { std::env::var("AGENT_HUB_CHATGPT_CALLBACK").ok() } else { None };
    test.and_then(|host| host.parse().ok()).unwrap_or(Ipv4Addr::LOCALHOST)
}

fn port_is_taken() -> bool {
    TcpListener::bind((callback_host(), CALLBACK_PORT)).is_err_and(|err| err.kind() == std::io::ErrorKind::AddrInUse)
}

impl Subscriptions {
    pub fn state(&self, which: Subscription) -> &State {
        match which {
            Subscription::ChatGpt => &self.chatgpt,
        }
    }

    fn state_mut(&mut self, which: Subscription) -> &mut State {
        match which {
            Subscription::ChatGpt => &mut self.chatgpt,
        }
    }

    pub fn sign_in(&mut self, which: Subscription, cx: &mut Context<Self>) {
        if self.state(which).flow.is_some() || self.state(which).signing_out {
            return;
        }
        self.state_mut(which).failed = None;
        match which {
            Subscription::ChatGpt => self.sign_in_to_chatgpt(cx),
        }
        cx.notify();
    }

    /// Stops the sign-in that's waiting; it says so by going away.
    pub fn cancel(&self, which: Subscription) {
        if let Some(flow) = &self.state(which).flow {
            flow.control.stop();
        }
    }

    pub fn copy_link(&self, which: Subscription, cx: &mut Context<Self>) {
        if let Some(link) = self.state(which).flow.as_ref().and_then(|flow| flow.link.clone()) {
            cx.write_to_clipboard(ClipboardItem::new_string(link));
            toast(Notification::success("Link copied"), cx);
        }
    }

    /// Gives the waiting sign-in what the user copied from the browser.
    pub fn paste(&self, which: Subscription, cx: &mut Context<Self>) {
        let Some(flow) = &self.state(which).flow else { return };
        let copied = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
        match copied.trim().lines().next() {
            Some(line) => {
                flow.control.send(line);
            }
            None => toast(Notification::error("Copy it in the browser first"), cx),
        }
    }

    fn fail(&mut self, which: Subscription, why: String, cx: &mut Context<Self>) {
        tracing::info!("A {} sign-in didn't work", which.name());
        toast(Notification::error(format!("Couldn't sign in to {}: {why}", which.name())), cx);
        self.state_mut(which).failed = Some(why);
    }

    fn sign_in_to_chatgpt(&mut self, cx: &mut Context<Self>) {
        let which = Subscription::ChatGpt;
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
                                toast(Notification::success("Signed in to ChatGPT"), cx);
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

    /// Opens the sign-in page, and keeps its address for the user to copy.
    fn open(&mut self, which: Subscription, url: String, cx: &mut Context<Self>) {
        if let Err(err) = ar_oauth::open_in_browser(&url) {
            tracing::warn!("Couldn't open a browser to sign in: {err}");
            toast(Notification::error("Couldn't open the browser: copy the link instead"), cx);
        }
        if let Some(flow) = &mut self.state_mut(which).flow {
            flow.link = Some(url);
        }
        cx.notify();
    }

    pub fn sign_out(&mut self, which: Subscription, cx: &mut Context<Self>) {
        if self.state(which).signing_out || self.state(which).flow.is_some() {
            return;
        }
        let state = self.state_mut(which);
        (state.signing_out, state.failed) = (true, None);
        match which {
            Subscription::ChatGpt => {
                cx.spawn(async move |this, cx| {
                    cx.background_spawn(async { crate::chatgpt::ACCOUNT.replace(None) }).await;
                    let _ = this.update(cx, |this, cx| {
                        this.chatgpt.signing_out = false;
                        toast(Notification::success("Signed out of ChatGPT"), cx);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }
}
