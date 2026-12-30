//! Settings › Integrations › Browser: the user's own Chrome for the agents
//! (`ar_tools::gateway::browser`). To the sessions it's one more MCP server;
//! here it's an integration, and the user sees none of that: a row, and a
//! dialog that asks for Playwright's extension and then for its token.

use std::collections::BTreeMap;
use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, FontWeight, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use super::sections::row;
use crate::data::{self, Live};
use crate::ui::icons::{IconName, icon};
use crate::ui::outcomes::{Outcome, say};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::Actor;
use ar_store::mcp::{self as store, Health, McpAction, McpServer, McpState, Transport};
use ar_tools::gateway::browser::{self, Profiles};

/// How often the dialog looks whether the extension is there now.
const LOOK_EVERY: Duration = Duration::from_secs(2);

/// The servers, and what the probe last found about each.
type Servers = (Vec<McpServer>, BTreeMap<String, McpState>);

fn watch(cx: &mut App) -> Entity<Live<Servers>> {
    Live::new(store::KINDS, |read| Ok((store::all(read)?, store::states(read)?)), cx)
}

/// The folder of the Chrome profile `server` connects to.
fn folder_of(server: &McpServer) -> &str {
    match &server.transport {
        Transport::Stdio { args, .. } => browser::profile(args),
        Transport::Remote { .. } => browser::DEFAULT_PROFILE,
    }
}

/// How it stands: whether it's on and in which profile, or why it can't be used. Not that it's connected, which the
/// probe can't tell: it reaches neither Chrome nor the extension.
fn status(server: &McpServer, state: Option<&McpState>, profiles: &Profiles) -> String {
    if !server.enabled {
        return "Off".to_owned();
    }
    let failed = state.filter(|state| state.health == Health::Failed);
    if let Some(state) = failed {
        return state.error.clone().unwrap_or_else(|| "It didn't start".to_owned());
    }
    format!("On · {}", profiles.name(folder_of(server)))
}

/// `saved` in the Chrome profile in `folder`, or a new server for it beside `others`.
fn server_for(saved: Option<&McpServer>, folder: &str, others: &[McpServer]) -> McpServer {
    let mut server = saved.cloned().unwrap_or_else(|| {
        let (command, args) = browser::command();
        let taken = |name: &str| others.iter().any(|other| other.name == name);
        let mut names =
            std::iter::once(browser::NAME.to_owned()).chain((2..).map(|n| format!("{}-{n}", browser::NAME)));
        McpServer {
            id: store::new_id(),
            name: names.find(|name| !taken(name)).unwrap_or_default(),
            transport: Transport::Stdio { command, args, env: Vec::new(), cwd: None },
            enabled: true,
            shared: false,
            created: crate::clock::now(),
            imported_from: None,
        }
    });
    if let Transport::Stdio { args, env, .. } = &mut server.transport {
        *args = browser::with_profile(args, folder);
        if !env.iter().any(|name| name == browser::TOKEN) {
            env.push(browser::TOKEN.to_owned());
        }
    }
    server
}

/// The Browser row, as it stands.
pub(super) struct BrowserRow {
    live: Entity<Live<Servers>>,
    profiles: Profiles,
    _subscription: Subscription,
}

impl BrowserRow {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let live = watch(cx);
        let subscription = cx.observe(&live, |this, _, cx| this.follow(cx));
        let mut row = Self { live, profiles: Profiles::default(), _subscription: subscription };
        row.follow(cx);
        row
    }

    /// Reads what the profiles are called once there's one to name.
    fn follow(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        if !self.profiles.all.is_empty() || !self.set_up(cx) {
            return;
        }
        let read = cx.background_spawn(async { browser::profiles() });
        cx.spawn(async move |this, cx| {
            let profiles = read.await;
            let _ = this.update(cx, |this, cx| {
                this.profiles = profiles;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_up(&self, cx: &App) -> bool {
        crate::mcp::browser(&self.live.read(cx).get().0).is_some()
    }

    /// How it stands, in place of the row's description; none until it's set up.
    pub(super) fn line(&self, cx: &App) -> Option<String> {
        let (servers, states) = self.live.read(cx).get();
        let server = crate::mcp::browser(servers)?;
        Some(status(server, states.get(&server.id), &self.profiles))
    }

    /// Enable, or Manage once it's set up: both open the dialog.
    pub(super) fn control(&self, cx: &App) -> AnyElement {
        let label = if self.set_up(cx) { "Manage" } else { "Enable" };
        Button::new("integration-browser")
            .label(label)
            .accessibility_label(format!("{label} Browser"))
            .small()
            .outline()
            .on_click(|_, window, cx| BrowserDialog::open(window, cx))
            .into_any_element()
    }
}

/// The dialog that sets the browser up, and manages it once it is.
struct BrowserDialog {
    live: Entity<Live<Servers>>,
    /// Chrome's profiles; none until they're read.
    profiles: Option<Profiles>,
    /// The folder of the profile picked.
    folder: String,
    /// Whether the extension is in that profile; none when it can't be told, which stops nothing.
    extension: Option<bool>,
    token: Entity<InputState>,
    /// The token is being replaced.
    replacing: bool,
    _look: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl BrowserDialog {
    fn open(window: &mut Window, cx: &mut App) {
        let dialog = cx.new(|cx| Self::new(window, cx));
        let title = if dialog.read(cx).saved(cx).is_some() { "Manage Browser" } else { "Set up Browser" };
        window.open_dialog(cx, move |dialog_window, _, _| {
            let entered = dialog.clone();
            dialog_window
                .title(title)
                .w(px(560.))
                // Enter in the token's field connects, and presses what else has the focus.
                .on_ok(move |_, window, cx| {
                    entered.update(cx, |dialog, cx| {
                        if dialog.token.read(cx).focus_handle(cx).is_focused(window) {
                            dialog.connect(window, cx);
                        } else {
                            cx.propagate();
                        }
                    });
                    false
                })
                .child(dialog.clone())
        });
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let live = watch(cx);
        let token = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Token"));
        let subscriptions = vec![
            cx.observe(&live, |_, _, cx| cx.notify()),
            cx.subscribe(&token, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let saved = crate::mcp::browser(&live.read(cx).get().0).map(|server| folder_of(server).to_owned());
        let look = cx.spawn_in(window, async move |this, cx| {
            let read = cx.background_spawn(async {
                let profiles = browser::profiles();
                let suggested = profiles.suggested(|folder| browser::has_extension(folder) == Some(true));
                (profiles, suggested)
            });
            let (profiles, suggested) = read.await;
            let Ok(()) = this.update(cx, |this, cx| {
                this.profiles = Some(profiles);
                if this.saved(cx).is_none() {
                    this.folder = suggested;
                }
                cx.notify();
            }) else {
                return;
            };
            // Until it's there, for as long as the dialog is open.
            loop {
                let Ok(missing) = this.update(cx, |this, cx| {
                    (this.asking(cx) && this.extension != Some(true)).then(|| this.folder.clone())
                }) else {
                    return;
                };
                if let Some(folder) = missing {
                    let looked = folder.clone();
                    let found = cx.background_spawn(async move { browser::has_extension(&looked) }).await;
                    let _ = this.update_in(cx, |this, window, cx| this.looked(&folder, found, window, cx));
                }
                cx.background_executor().timer(LOOK_EVERY).await;
            }
        });
        Self {
            live,
            profiles: None,
            folder: saved.unwrap_or_else(|| browser::DEFAULT_PROFILE.to_owned()),
            extension: None,
            token,
            replacing: false,
            _look: look,
            _subscriptions: subscriptions,
        }
    }

    /// The browser as it's saved, once it's set up.
    fn saved<'a>(&self, cx: &'a App) -> Option<&'a McpServer> {
        crate::mcp::browser(&self.live.read(cx).get().0)
    }

    /// Whether the dialog asks for the extension and the token: for a new browser, a new token, or another profile,
    /// whose extension has a token of its own.
    fn asking(&self, cx: &App) -> bool {
        self.replacing || self.saved(cx).is_none_or(|saved| folder_of(saved) != self.folder)
    }

    /// The extension was looked for in `folder`.
    fn looked(&mut self, folder: &str, found: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder != folder || self.extension == found {
            return;
        }
        self.extension = found;
        if found == Some(true) {
            self.token.update(cx, |token, cx| token.focus(window, cx));
        }
        cx.notify();
    }

    fn pick(&mut self, folder: String, window: &mut Window, cx: &mut Context<Self>) {
        self.folder.clone_from(&folder);
        self.extension = None;
        self.token.update(cx, |token, cx| token.set_value("", window, cx));
        cx.notify();
        let looked = folder.clone();
        let found = cx.background_spawn(async move { browser::has_extension(&looked) });
        cx.spawn_in(window, async move |this, cx| {
            let found = found.await;
            let _ = this.update_in(cx, |this, window, cx| this.looked(&folder, found, window, cx));
        })
        .detach();
    }

    fn get_extension(&self, cx: &mut App) {
        let Some(chrome) = browser::chrome() else {
            if let Err(err) = crate::browser::open(browser::EXTENSION_URL) {
                say(Outcome::error(err.to_string()), cx);
            }
            say(Outcome::warning("Chrome wasn't found: the extension's page opened in your browser"), cx);
            return;
        };
        self.open_in(&chrome, browser::EXTENSION_URL, cx);
    }

    fn show_token(&self, cx: &mut App) {
        match browser::chrome() {
            Some(chrome) => self.open_in(&chrome, browser::TOKEN_URL, cx),
            None => {
                say(Outcome::warning("Chrome wasn't found: click the extension's icon in it instead"), cx);
            }
        }
    }

    fn open_in(&self, chrome: &std::path::Path, url: &str, cx: &mut App) {
        if let Err(err) = crate::browser::open_in_chrome(chrome, &self.folder, url) {
            say(Outcome::error(format!("Couldn't open Chrome: {err}")).about("browser"), cx);
        }
    }

    /// Whether there's a token to connect with, and maybe an extension it's from.
    fn ready(&self, cx: &App) -> bool {
        self.extension != Some(false) && !browser::token(&self.token.read(cx).value()).is_empty()
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let token = browser::token(&self.token.read(cx).value()).to_owned();
        let servers = &self.live.read(cx).get().0;
        let saved = crate::mcp::browser(servers);
        let new = saved.is_none();
        let server = server_for(saved, &self.folder, servers);
        if let Err(err) = store::validate(&server, servers) {
            say(Outcome::warning(err).about("browser"), cx);
            return;
        }
        crate::mcp::save(server, BTreeMap::from([(browser::TOKEN.to_owned(), token)]), cx);
        say(Outcome::success(if new { "Browser is set up" } else { "Saved Browser" }).about("browser"), cx);
        window.close_dialog(cx);
    }

    fn remove(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.saved(cx).map(|server| server.id.clone()) else { return };
        crate::mcp::delete(&id, cx);
        say(Outcome::success("Removed Browser"), cx);
        window.close_dialog(cx);
    }

    /// The Chrome profile, to pick; none when there's no choice.
    fn profile_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let profiles = self.profiles.as_ref().filter(|profiles| profiles.all.len() > 1)?;
        let current = SharedString::from(profiles.name(&self.folder).to_owned());
        let (all, picked, dialog) = (profiles.all.clone(), self.folder.clone(), cx.weak_entity());
        let menu = Button::new("chrome-profile")
            .accessibility_label(format!("Chrome profile: {current}"))
            .child(
                h_flex()
                    .gap_1p5()
                    .child(current)
                    .child(icon(IconName::ChevronDown, IconSize::Sm).text_color(cx.theme().muted_foreground)),
            )
            .small()
            .outline()
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |menu, _, _| {
                all.iter().fold(menu, |menu, profile| {
                    let (dialog, folder) = (dialog.clone(), profile.folder.clone());
                    menu.item(
                        PopupMenuItem::new(SharedString::from(profile.name.clone()))
                            .checked(profile.folder == picked)
                            .on_click(move |_, window, cx| {
                                let _ = dialog.update(cx, |this, cx| this.pick(folder.clone(), window, cx));
                            }),
                    )
                })
            });
        Some(menu.into_any_element())
    }

    /// Asks for the extension, then for its token.
    fn steps(&self, with_profile: bool, cx: &mut Context<Self>) -> AnyElement {
        let there = self.extension == Some(true);
        let missing = self.extension == Some(false);
        let menu = if with_profile { self.profile_menu(cx) } else { None };
        let get: AnyElement = if there {
            div().text_color(cx.theme().muted_foreground).child("It's in this profile").into_any_element()
        } else {
            Button::new("get-extension")
                .icon(icon(IconName::ExternalLink, IconSize::Sm))
                .label("Get the extension")
                .small()
                .outline()
                .on_click(cx.listener(|this, _, _, cx| this.get_extension(cx)))
                .into_any_element()
        };
        let kept = if crate::mcp::kept() == crate::mcp::Kept::File {
            "Whoever has it can use this Chrome profile. It's kept in a file only you can read"
        } else {
            "Whoever has it can use this Chrome profile. It's kept in the system keyring"
        };
        let show = Button::new("show-token")
            .icon(icon(IconName::ExternalLink, IconSize::Sm))
            .label("Show the token in Chrome")
            .small()
            .outline()
            .disabled(missing)
            .when(missing, |button| button.tooltip("Add the extension first"))
            .on_click(cx.listener(|this, _, _, cx| this.show_token(cx)));
        v_flex()
            .gap_6()
            .child(step(
                "Add the extension",
                there,
                v_flex()
                    .gap_3()
                    .children(menu.map(|menu| h_flex().gap_3().child("Chrome profile").child(menu)))
                    // The check mark's line is as tall as the button it replaces.
                    .child(h_flex().h_7().child(get)),
                cx,
            ))
            .child(step(
                "Paste the token",
                false,
                v_flex()
                    .gap_3()
                    .child(h_flex().child(show))
                    .child(Input::new(&self.token).aria_label("Token").disabled(missing))
                    .child(div().text(Text::Xs, cx).text_color(cx.theme().muted_foreground).child(kept)),
                cx,
            ))
            .into_any_element()
    }

    /// What's there once it's set up.
    fn manage(&self, server: &McpServer, cx: &mut Context<Self>) -> AnyElement {
        let state = self.live.read(cx).get().1.get(&server.id).cloned();
        let names = self.profiles.clone().unwrap_or_default();
        let id = server.id.clone();
        let on = Switch::new("browser-on")
            .checked(server.enabled)
            .accessibility_label("Use Browser")
            .tooltip("For new sessions")
            .on_click(move |on: &bool, _, cx| {
                data::apply(Actor::Operator, McpAction::SetEnabled { id: id.clone(), enabled: *on }, cx);
            });
        let has_token = crate::mcp::valued(&server.id).iter().any(|name| name == browser::TOKEN);
        let token = match (has_token, crate::mcp::kept()) {
            (false, _) => "None: Chrome asks you at each connection",
            (true, crate::mcp::Kept::File) => "Kept in a file only you can read",
            (true, _) => "Kept in the system keyring",
        };
        let replace =
            Button::new("replace-token").label("Replace token").small().outline().disabled(self.asking(cx)).on_click(
                cx.listener(|this, _, window, cx| {
                    this.replacing = true;
                    this.pick(this.folder.clone(), window, cx);
                }),
            );
        let menu = self.profile_menu(cx);
        v_flex()
            .child(row("browser-row", "Browser", &status(server, state.as_ref(), &names), on.into_any_element(), cx))
            .children(
                menu.map(|menu| {
                    row("browser-profile", "Chrome profile", "Each has its own extension and token", menu, cx)
                }),
            )
            .child(row("browser-token", "Token", token, replace.into_any_element(), cx))
            .when(self.asking(cx), |this| this.child(div().pt_4().child(self.steps(false, cx))))
            .into_any_element()
    }

    fn footer(&self, saved: bool, cx: &mut Context<Self>) -> AnyElement {
        let remove = Button::new("browser-remove")
            .icon(icon(IconName::Trash, IconSize::Sm))
            .label("Remove")
            .accessibility_label("Remove Browser")
            .danger()
            .ghost()
            .small()
            .on_click(cx.listener(|this, _, window, cx| this.remove(window, cx)));
        let buttons = h_flex().gap_2().when(saved, |this| this.child(remove)).child(div().flex_1());
        if !self.asking(cx) {
            let done = Button::new("browser-done").label("Done").small().primary();
            return buttons.child(done.on_click(|_, window, cx| window.close_dialog(cx))).into_any_element();
        }
        buttons
            .child(
                Button::new("browser-cancel")
                    .label("Cancel")
                    .small()
                    .outline()
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("browser-connect")
                    .label(if saved { "Save" } else { "Connect" })
                    .small()
                    .primary()
                    .disabled(!self.ready(cx))
                    .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
            )
            .into_any_element()
    }
}

/// A step of setting it up, marked once it's done.
fn step(title: &'static str, done: bool, content: impl IntoElement, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let mark = if done {
        icon(IconName::CircleCheck, IconSize::Md).text_color(theme.success)
    } else {
        icon(IconName::Circle, IconSize::Md).text_color(theme.muted_foreground)
    };
    h_flex()
        .items_start()
        .gap_3()
        .child(div().flex_none().pt_1().child(mark))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_3()
                .child(div().font_weight(FontWeight::MEDIUM).child(SharedString::new_static(title)))
                .child(content),
        )
        .into_any_element()
}

impl Render for BrowserDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let saved = self.saved(cx).cloned();
        let body = match &saved {
            Some(server) => self.manage(server, cx),
            None => v_flex()
                .gap_6()
                .child(
                    div().text_color(cx.theme().muted_foreground).child("Agents use your own Chrome, signed in as you"),
                )
                .child(self.steps(true, cx))
                .into_any_element(),
        };
        v_flex().gap_6().text(Text::Sm, cx).child(body).child(self.footer(saved.is_some(), cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_tools::gateway::browser::Profile;

    fn args(server: &McpServer) -> (&[String], &[String]) {
        let Transport::Stdio { args, env, .. } = &server.transport else { panic!("a program") };
        (args, env)
    }

    #[test]
    fn a_new_browser_is_playwrights_in_the_picked_profile() {
        let server = server_for(None, "Profile 4", &[]);
        assert_eq!((server.name.as_str(), server.enabled, folder_of(&server)), ("browser", true, "Profile 4"));
        assert!(browser::is(args(&server).0));
        assert_eq!(args(&server).1, [browser::TOKEN]);
        // Its name may be another server's.
        assert_eq!(server_for(None, "Default", std::slice::from_ref(&server)).name, "browser-2");
    }

    #[test]
    fn another_profile_keeps_the_rest_of_the_browser() {
        let mut before = server_for(None, "Profile 4", &[]);
        before.name = "chrome".into();
        before.shared = true;
        if let Transport::Stdio { args, .. } = &mut before.transport {
            args.push("--mine".into());
        }
        let after = server_for(Some(&before), "Default", &[]);
        assert_eq!((&after.id, &after.name, after.shared), (&before.id, &before.name, true));
        assert_eq!(folder_of(&after), "Default");
        assert!(args(&after).0.contains(&"--mine".to_owned()));
        assert_eq!(args(&after).1, [browser::TOKEN]);
    }

    #[test]
    fn the_row_says_how_it_stands_and_never_that_its_connected() {
        let mut server = server_for(None, "Profile 4", &[]);
        let profiles =
            Profiles { all: vec![Profile { folder: "Profile 4".into(), name: "Acme work".into() }], last_used: None };
        let mut state = McpState {
            server: server.id.clone(),
            health: Health::Connected,
            tools: 2,
            error: None,
            checked: 0,
            answered: 0,
            sign_in: None,
            needs_sign_in: false,
        };
        assert_eq!(status(&server, None, &profiles), "On · Acme work");
        assert_eq!(status(&server, Some(&state), &profiles), "On · Acme work");
        assert_eq!(status(&server, None, &Profiles::default()), "On · Profile 4");
        (state.health, state.error) = (Health::Failed, Some("npx isn't installed".into()));
        assert_eq!(status(&server, Some(&state), &profiles), "npx isn't installed");
        server.enabled = false;
        assert_eq!(status(&server, Some(&state), &profiles), "Off");
    }
}
