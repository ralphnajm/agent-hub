//! The parts of the settings tabs the app draws itself, after the tab's
//! declared settings: each repo's reviewed marks, the deleted bots to restore, and who the
//! user is. The MCP servers are a declared row it draws whole.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, Context, IntoElement, ParentElement as _, SharedString, Styled as _, div,
    prelude::FluentBuilder as _,
};
use gpui_component::button::Button;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::page::{PageEvent, SettingsPage};
use super::store;
use crate::ui::avatar::BotAvatar;
use crate::ui::icons::{IconName, icon};
use crate::ui::mcp_servers::McpServersView;
use crate::ui::parts::{SettingRow, settings_group, settings_line};
use crate::ui::sizes::{IconSize, SizeExt as _, Text, space};
use ar_data::Entity as _;
use ar_data::sync::{ConnectorState, ConnectorStatus, Unsent};
use ar_profiles::{Avatar, GithubStatus, Profile};
use ar_store::bots::BotStore;
use ar_store::settings::schema::Tab;
use ar_store::settings::{bots_dir, bots_trash_dir};
use ar_store::storage_sweep::{self, CleanUp, StorageSummary};
use ar_store::threads::{ago, relative_time};
use ar_tasks::connection::connections;
use ar_tasks::{Connection, Host};

impl SettingsPage {
    /// What the app draws in `tab` after its settings.
    pub(super) fn render_sections(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match self.tab {
            Tab::Tasks => Self::render_reviewed(cx),
            Tab::Storage => Self::render_deleted_bots(cx),
            _ => Vec::new(),
        }
    }

    /// The MCP servers every session gets.
    pub(super) fn render_servers(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let view = self.servers_view.get_or_insert_with(|| cx.new(McpServersView::new));
        settings_line(view.clone()).into_any_element()
    }

    /// The deleted bots, kept for a while to restore. Nothing when there are none.
    fn render_deleted_bots(cx: &mut Context<Self>) -> Vec<AnyElement> {
        let now = crate::clock::now();
        let deleted = BotStore::new(crate::data::hub(cx), bots_dir(), bots_trash_dir()).deleted(now);
        let mut rows = Vec::new();
        for bot in deleted {
            let days_left = bot.purged_at().map_or(0, |at| u64::try_from(at - now).unwrap_or(0).div_ceil(24 * 60 * 60));
            let description = format!(
                "Deleted {} · removed in {days_left} {}",
                ago(now, bot.deleted.unwrap_or(now)),
                if days_left == 1 { "day" } else { "days" },
            );
            let id = bot.id.clone();
            let restore = Button::new(SharedString::from(format!("restore-bot-{}", bot.id)))
                .icon(icon(IconName::RotateCcw, IconSize::Sm))
                .label("Restore")
                .small()
                .outline()
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PageEvent::RestoreBot(id.clone()));
                    cx.notify();
                }));
            let row = SettingRow::new(format!("deleted-bot-{}", bot.id), bot.name)
                .mark(BotAvatar::new(bot.id.clone(), IconSize::Xl.px()))
                .hint(description)
                .control(restore);
            rows.push(row.build(cx).into_any_element());
        }
        group("Deleted bots", rows, cx)
    }

    fn render_reviewed(cx: &mut Context<Self>) -> Vec<AnyElement> {
        let hub = crate::data::hub(cx);
        let repos = store().read(|settings| settings.repos.clone());
        let mut rows = Vec::new();
        for repo in repos {
            let count = hub.read(|read| ar_tasks::reviews::marks(read, &repo)).map_or(0, |marks| marks.files());
            if count == 0 {
                continue;
            }
            let name = path_name(&repo);
            let detail = if count == 1 { "1 file".to_owned() } else { format!("{count} files") };
            let repo_id = repo.display().to_string();
            let clear = Button::new(SharedString::from(format!("reviewed-clear-{repo_id}")))
                .label("Clear")
                .small()
                .outline()
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PageEvent::ClearReviewed(repo.clone()));
                    cx.notify();
                }));
            let row = SettingRow::new(format!("reviewed-{repo_id}"), name).detail(detail).control(clear);
            rows.push(row.build(cx).into_any_element());
        }
        group("Reviewed files", rows, cx)
    }

    /// Who the user is, under the profile's settings in General: one
    /// element, so a search's jump counts it as one.
    pub(super) fn render_profile(&mut self, cx: &mut Context<Self>) -> AnyElement {
        v_flex().w_full().children(self.render_profiles(cx)).into_any_element()
    }

    fn render_profiles(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let repos = store().read(|settings| settings.repos.clone());
        self.look_up_profiles(&repos, false, cx);
        let mut rows = Vec::new();
        for repo in repos {
            let id = format!("identity-{}", repo.display());
            let row = SettingRow::new(id, path_name(&repo)).control(match seen(&repo, cx).as_ref() {
                Some(profile) => person(profile, cx),
                None => div().text_color(cx.theme().muted_foreground).child("Reading…").into_any_element(),
            });
            rows.push(row.build(cx).into_any_element());
        }
        group("Git identity, by repo", rows, cx)
    }

    /// Whether the user is signed in to GitHub, and as whom.
    pub(super) fn github_line(cx: &App) -> String {
        let repos = store().read(|settings| settings.repos.clone());
        let Some(profile) = seen(repos.first().map_or(Path::new("."), PathBuf::as_path), cx) else {
            return "Checking…".to_owned();
        };
        match profile.github_status {
            GithubStatus::SignedIn => {
                format!("Signed in as {}", profile.github_login.as_deref().unwrap_or(&profile.name))
            }
            GithubStatus::CliNotFound => "GitHub CLI not found. Install gh or run Agent Hub from the host".to_owned(),
            GithubStatus::NotSignedIn => "Not signed in (run gh auth login)".to_owned(),
            GithubStatus::Unavailable => "Couldn’t check GitHub sign-in".to_owned(),
            GithubStatus::Checking => "Checking…".to_owned(),
        }
    }

    /// Asks who the user is in each of `repos`, once, or again when
    /// `refresh` (the GitHub account looked up again now, for the first);
    /// the answers come through the people the workspace follows.
    pub(super) fn look_up_profiles(&mut self, repos: &[PathBuf], refresh: bool, cx: &mut Context<Self>) {
        let fallback = [PathBuf::from(".")];
        let repos = if repos.is_empty() { &fallback } else { repos };
        for (index, repo) in repos.iter().enumerate() {
            if !refresh && !self.profiles_asked.insert(repo.clone()) {
                continue;
            }
            let refresh_account = refresh && index == 0;
            if refresh_account && let Some(Profile { avatar: Avatar::Image(path), .. }) = seen(repo, cx) {
                // The picture at the same path may change: it's read again.
                gpui::ImageSource::from(path).remove_asset(cx);
            }
            crate::ui::avatar::ask_operator(repo, refresh_account, cx);
        }
    }
}

/// A menu item's label, whether it's checked, and what it does.
pub(super) type Action = Box<dyn Fn(&mut App)>;

/// A button naming the current choice, opening the choices.
pub(super) fn menu<I: Into<gpui::ElementId>>(
    id: I,
    current: String,
    items: Vec<(String, bool, Action)>,
) -> impl IntoElement + use<I> {
    picker_menu(id, current, items, None)
}

pub(super) fn picker_menu<I: Into<gpui::ElementId>>(
    id: I,
    current: String,
    items: Vec<(String, bool, Action)>,
    label: Option<String>,
) -> impl IntoElement + use<I> {
    let items = std::rc::Rc::new(items);
    Button::new(id)
        .label(SharedString::from(current))
        .when_some(label, Button::accessibility_label)
        .icon(icon(IconName::ChevronDown, IconSize::Sm))
        .small()
        .outline()
        .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
            items.iter().enumerate().fold(menu, |menu, (index, (label, checked, _))| {
                let items = items.clone();
                menu.item(
                    PopupMenuItem::new(SharedString::from(label.clone()))
                        .checked(*checked)
                        .on_click(move |_, _, cx| (items[index].2)(cx)),
                )
            })
        })
}

/// A setting of a dialog, as those of a page.
pub(super) fn row(id: impl Into<SharedString>, label: &str, hint: &str, control: AnyElement, cx: &App) -> AnyElement {
    SettingRow::new(id, label.to_owned()).hint(hint.to_owned()).control(control).build(cx).into_any_element()
}

/// A group of `rows` a tab draws after its settings; nothing without any.
fn group(title: &'static str, rows: Vec<AnyElement>, cx: &App) -> Vec<AnyElement> {
    settings_group(title, None, rows, cx).map(|group| settings_line(group).into_any_element()).into_iter().collect()
}

/// A person: their avatar or initials, name and address.
fn person(profile: &Profile, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let avatar = match &profile.avatar {
        Avatar::Image(path) => gpui::img(path.clone()).size(IconSize::Lg.px()).rounded_full().into_any_element(),
        Avatar::Initials { text, .. } => div()
            .size(IconSize::Lg.px())
            .rounded_full()
            .bg(theme.secondary)
            .flex()
            .items_center()
            .justify_center()
            .text(Text::Xs, cx)
            .child(SharedString::from(text.clone()))
            .into_any_element(),
    };
    let email = profile.email.as_deref().unwrap_or("No email set").to_owned();
    h_flex()
        .min_w_0()
        .gap(space::S)
        .child(avatar)
        .child(SharedString::from(profile.name.clone()))
        .child(div().min_w_0().truncate().text_color(theme.muted_foreground).child(SharedString::from(email)))
        .into_any_element()
}

fn path_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// Who the user is in `repo`, as resolved so far.
fn seen(repo: &Path, cx: &App) -> Option<Profile> {
    cx.try_global::<crate::ui::avatar::People>()?.operator_in(repo).cloned()
}

/// The connections to Linear and GitHub, and how their connectors are doing.
pub(super) type Integrations = (Vec<Connection>, Vec<ConnectorState>, Vec<(Unsent, String)>);

/// Follows the connections and their connectors' states.
pub(super) fn watch_connections(cx: &mut App) -> gpui::Entity<crate::data::Live<Integrations>> {
    crate::data::Live::new(
        &[Connection::KIND, ConnectorState::KIND, Unsent::KIND],
        |read| {
            let linear = read.unsent("linear")?.into_iter().map(|row| {
                let name = crate::ui::linear_sync::change_label(read, &row.effect)?;
                Ok((row, name))
            });
            let github = ar_tasks::hosted::github_edits::unsent(read)?.into_iter().map(|row| {
                let name = crate::ui::github_sync::change_label(&row.effect);
                Ok((row, name))
            });
            let unsent = linear.chain(github).collect::<Result<Vec<_>, ar_data::Error>>()?;
            Ok((connections(read)?, read.connector_states()?, unsent))
        },
        cx,
    )
}

/// What the last sweep of the scratch pads found, and the user's go-ahead to clean them.
pub(super) type ScratchPads = (Option<StorageSummary>, Option<CleanUp>);

/// Follows the sweeps of the scratch pads.
pub(super) fn watch_scratch_pads(cx: &mut App) -> gpui::Entity<crate::data::Live<ScratchPads>> {
    crate::data::Live::new(
        &[StorageSummary::KIND, CleanUp::KIND],
        |read| Ok((storage_sweep::summary(read)?, storage_sweep::asked(read)?)),
        cx,
    )
}

/// How the clean-up of the scratch pads stands, in words, and whether there's something to clean now.
pub(super) fn scratch_pads_text((summary, asked): &ScratchPads, now: i64) -> (String, bool) {
    // The first sweep, just after the start, hasn't ended.
    let Some(summary) = summary else { return ("Looking…".to_owned(), false) };
    let size = super::size_label;
    if summary.cleaning > 0 || asked.as_ref().is_some_and(|asked| asked.at > summary.at) {
        return (format!("Cleaning up… {} left", size(summary.bytes)), false);
    }
    if summary.bytes > 0 {
        return (format!("{} can go", size(summary.bytes)), true);
    }
    let text = summary.freed.map_or_else(
        || "Nothing to clean up".to_owned(),
        |freed| match relative_time(now, freed.at).as_str() {
            "now" => format!("Freed {} just now", size(freed.bytes)),
            ago => format!("Freed {} · {ago} ago", size(freed.bytes)),
        },
    );
    (text, false)
}

/// What Clean up asks first: from the first time on, it's done daily.
pub(super) fn scratch_pads_question((summary, asked): &ScratchPads) -> String {
    let bytes = super::size_label(summary.as_ref().map_or(0, |summary| summary.bytes));
    if asked.is_some() { format!("Remove {bytes}?") } else { format!("Remove {bytes}, then daily?") }
}

/// How a connection is doing, in words: the status row's text.
pub(super) fn status_text(connection: Option<&Connection>, state: Option<&ConnectorState>, now: i64) -> String {
    let Some(connection) = connection.filter(|connection| connection.on) else { return "Not connected".to_owned() };
    if let Some(error) = &connection.token_error {
        return error.clone();
    }
    let mut text = match state.map(|state| &state.status) {
        None | Some(ConnectorStatus::Syncing | ConnectorStatus::Synced { at: 0 }) => "Checking…".to_owned(),
        Some(ConnectorStatus::Synced { at }) => format!("Synced {}", ago(now, *at)),
        Some(ConnectorStatus::Offline) => "Offline".to_owned(),
        Some(ConnectorStatus::NeedsSignIn) => return "Needs sign-in".to_owned(),
        Some(ConnectorStatus::Error { message }) => format!("Error: {message}"),
    };
    if let Some(login) = connection.viewer.as_ref().and_then(|viewer| viewer.login.as_deref()) {
        text.push_str(" · ");
        text.push_str(login);
        if connection.from_cli {
            text.push_str(" · GitHub CLI");
        }
    }
    text
}

impl SettingsPage {
    /// The connection to `host`, as last read.
    pub(super) fn connection(&self, host: Host, cx: &App) -> Option<Connection> {
        self.connections.read(cx).get().0.iter().find(|connection| connection.host == host).cloned()
    }
}

#[cfg(test)]
mod tests {
    use ar_tasks::Account;

    use super::*;

    fn state(status: ConnectorStatus) -> ConnectorState {
        ConnectorState { name: "linear".into(), status, cursor: None, last_synced_at: None, last_error: None }
    }

    #[test]
    fn the_status_row_says_how_the_connection_is_doing() {
        let mut connection = Connection::new(Host::Linear);
        let said = |connection: Option<&Connection>, status| status_text(connection, Some(&state(status)), 1_000);
        assert_eq!(said(None, ConnectorStatus::Syncing), "Not connected");
        assert_eq!(said(Some(&connection), ConnectorStatus::Syncing), "Checking…");
        assert_eq!(said(Some(&connection), ConnectorStatus::Synced { at: 700 }), "Synced 5m ago");
        assert_eq!(said(Some(&connection), ConnectorStatus::Synced { at: 1_000 }), "Synced just now");
        connection.viewer = Some(Account { id: "1".into(), login: Some("ada".into()), url: None });
        connection.from_cli = true;
        assert_eq!(said(Some(&connection), ConnectorStatus::Synced { at: 700 }), "Synced 5m ago · ada · GitHub CLI");
        assert_eq!(said(Some(&connection), ConnectorStatus::NeedsSignIn), "Needs sign-in");
        assert_eq!(said(Some(&connection), ConnectorStatus::Offline), "Offline · ada · GitHub CLI");
        connection.token_error = Some("Linear didn't accept this key".into());
        assert_eq!(said(Some(&connection), ConnectorStatus::Syncing), "Linear didn't accept this key");
        connection.token_error = None;
        connection.on = false;
        assert_eq!(said(Some(&connection), ConnectorStatus::Offline), "Not connected");
    }

    #[test]
    fn the_scratch_pads_row_says_what_can_go_and_what_went() {
        let summary = |bytes, cleaning, freed: Option<u64>| {
            Some(StorageSummary {
                at: 1_000,
                pads: 3,
                bytes,
                cleaning,
                freed: freed.map(|bytes| storage_sweep::Freed { at: 1_000, bytes }),
            })
        };
        let says = |summary, asked: Option<i64>| scratch_pads_text(&(summary, asked.map(|at| CleanUp { at })), 1_300);
        assert_eq!(says(None, None), ("Looking…".into(), false));
        assert_eq!(says(summary(0, 0, None), None), ("Nothing to clean up".into(), false));
        assert_eq!(says(summary(24_700_000_000, 0, None), None), ("25 GB can go".into(), true));
        assert_eq!(says(summary(5_000, 0, None), Some(1_100)), ("Cleaning up… 5.0 KB left".into(), false));
        assert_eq!(says(summary(5_000, 2, Some(0)), Some(900)), ("Cleaning up… 5.0 KB left".into(), false));
        assert_eq!(says(summary(0, 0, Some(5_000)), Some(900)), ("Freed 5.0 KB · 5m ago".into(), false));
        let asks =
            |asked: Option<i64>| scratch_pads_question(&(summary(5_000, 0, None), asked.map(|at| CleanUp { at })));
        assert_eq!(asks(None), "Remove 5.0 KB, then daily?");
        assert_eq!(asks(Some(900)), "Remove 5.0 KB?");
    }
}
