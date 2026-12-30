//! How a hosted item shows where it lives: its host's logo before its key on
//! rows, and a row of its page's properties, which opens it on the host. A
//! local item has neither, but where it can be put on one, a row that does.

use gpui::{
    App, Div, InteractiveElement as _, IntoElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_component::ActiveTheme as _;
use gpui_component::tooltip::Tooltip;

use super::parts::{Selectable as _, property_row};
use crate::ui::assets::host_icon;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_tasks::{Host, Remote};

/// The host's logo at row size, muted, to put before a key.
pub fn host_mark(host: Host, cx: &App) -> gpui_component::Icon {
    host_icon(host).size(IconSize::Sm.px()).text_color(cx.theme().muted_foreground)
}

/// The property row of a hosted item: its host's mark and its `key` there (or the host's name), which
/// opens it on the host. An item whose creation hasn't reached the host has no page yet, and the row says so.
pub fn host_row(
    id: &'static str,
    remote: &Remote,
    key: Option<&str>,
    cx: &App,
) -> impl IntoElement + ParentElement + use<> {
    let theme = cx.theme().clone();
    let host = remote.host;
    let row = property_row(host_icon(host).size(IconSize::Md.px()).text_color(theme.muted_foreground), cx)
        .id(id)
        .text(Text::Sm, cx);
    let Some(url) = remote.url.clone() else {
        let label = SharedString::from(format!("Not in {} yet", host.label()));
        return row
            .role(gpui::Role::ListItem)
            .aria_label(label.clone())
            .text_color(theme.muted_foreground)
            .child(div().min_w_0().truncate().child(label));
    };
    let open = key.map_or_else(|| format!("Open in {}", host.label()), |key| format!("Open {key} in {}", host.label()));
    let (open, label) = (SharedString::from(open), SharedString::from(key.unwrap_or(host.label()).to_owned()));
    row.role(gpui::Role::Link)
        .aria_label(open.clone())
        .cursor_pointer()
        .hover(|style| style.bg(theme.secondary))
        .tooltip(move |window, cx| Tooltip::new(open.clone()).build(window, cx))
        .on_click(move |_, _, cx| cx.open_url(&url))
        .child(div().min_w_0().truncate().child(label))
        .child(icon(IconName::ExternalLink, IconSize::Sm).flex_none().text_color(theme.muted_foreground))
}

/// The row in that one's place, as tall, of a local item that can be put on `host`: `label`, for the caller to add
/// what a click does to when it's `ready`, and `tip` when there's more to say.
pub fn publish_row(
    id: &'static str,
    host: Host,
    label: &'static str,
    ready: bool,
    tip: Option<SharedString>,
    cx: &App,
) -> Stateful<Div> {
    let muted = cx.theme().muted_foreground;
    property_row(host_icon(host).size(IconSize::Md.px()).text_color(muted), cx)
        .id(id)
        .text(Text::Sm, cx)
        .text_color(muted)
        .aria_label(label)
        .map(|row| {
            if ready {
                row.role(gpui::Role::Button).tab_index(0).cursor_pointer().selectable(false, cx)
            } else {
                row.role(gpui::Role::Status)
            }
        })
        .when_some(tip, |row, tip| row.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
        .child(div().min_w_0().truncate().child(label))
}

/// A ticket's key as rows show it: its host's mark when it's hosted, then its key there (or `AH-N`).
/// It takes the text style of where it's put.
pub fn ticket_key(task: &ar_tasks::Task, cx: &App) -> impl IntoElement + use<> {
    gpui_component::h_flex()
        .flex_none()
        .gap_1()
        .children(task.remote.as_ref().map(|remote| host_mark(remote.host, cx)))
        .child(SharedString::from(task.key()))
}
