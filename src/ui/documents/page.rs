//! A document's page: the editor, and beside it where it's hosted, its history and the tickets
//! that link it.

use gpui::{
    AnyElement, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::Documents;
use super::pane::{Detail, DocPane, author};
use crate::clock::now;
use crate::ui::empty::empty_state;
use crate::ui::host_mark::host_row;
use crate::ui::icons::IconName;
use crate::ui::pages::open_page;
use crate::ui::parts::{Selectable as _, facts, muted_ink, property_column, property_section};
use crate::ui::sizes::{RowHeight, SizeExt as _, Type, space};
use crate::ui::trail;
use ar_store::threads::relative_time;
use ar_tasks::documents::DocVersion;

/// How wide the pane of history and links is.
const SIDE: f32 = 280.;

/// A document's page. The Documents screen has one for the document picked, and each document
/// opened from elsewhere its own.
pub struct DocPage {
    pub pane: Entity<DocPane>,
    /// Shown where there's room for the editor alone.
    pub one_column: bool,
    _pane_events: Subscription,
}

impl DocPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let pane = cx.new(DocPane::new);
        let events = cx.observe(&pane, |_, _, cx| cx.notify());
        Self { pane, one_column: false, _pane_events: events }
    }
}

impl Render for DocPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let detail = self.pane.read(cx).detail.clone().filter(|_| !self.one_column);
        h_flex()
            .size_full()
            .min_w_0()
            .child(self.pane.clone())
            .children(detail.map(|detail| self.render_side(&detail, cx)))
    }
}

impl Documents {
    /// The main area: the open document, or what to do to open one.
    pub fn render_main(&self, cx: &gpui::App) -> AnyElement {
        let main = div().flex_1().min_w_0().h_full();
        if self.open(cx).is_some() {
            return main.child(self.page.clone()).into_any_element();
        }
        main.child(empty_state(IconName::FileText, "Select a document", None, None, cx)).into_any_element()
    }
}

impl DocPage {
    fn render_side(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let latest = detail.doc.latest;
        let versions: Vec<AnyElement> =
            detail.versions.iter().rev().map(|version| self.render_version(version, latest, cx)).collect();
        let links: Vec<AnyElement> = detail
            .backlinks
            .iter()
            .map(|link| {
                let id = link.id;
                h_flex()
                    .id(ElementId::from(("document-link", usize::try_from(id.0).unwrap_or_default())))
                    .role(gpui::Role::Link)
                    .aria_label(SharedString::from(format!("{id} {}", link.title)))
                    .h(RowHeight::Heading.px(cx))
                    .px(space::S)
                    .gap(space::S)
                    .rounded(theme.radius)
                    .cursor_pointer()
                    .selectable(false, cx)
                    .on_click(move |_, window, cx| open_page(trail::ticket(id), window, cx))
                    .child(
                        div().flex_none().text_color(theme.muted_foreground).child(SharedString::from(id.to_string())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(link.deleted, |title| title.line_through().text_color(theme.muted_foreground))
                            .child(SharedString::from(link.title.clone())),
                    )
                    .into_any_element()
            })
            .collect();
        let content = facts(cx)
            .children(
                detail
                    .doc
                    .remote
                    .as_ref()
                    .map(|remote| host_row("document-host", remote, Some(&detail.doc.id.key()), cx)),
            )
            .child(property_section("History", cx).children(versions))
            .when(!links.is_empty(), |facts| facts.child(property_section("Referenced by", cx).children(links)));
        property_column("document-side", px(SIDE), cx).overflow_y_scroll().child(content).into_any_element()
    }

    fn render_version(&self, version: &DocVersion, latest: u32, cx: &mut Context<Self>) -> AnyElement {
        let n = version.n;
        let shown = self.pane.read(cx).viewing.unwrap_or(latest) == n;
        v_flex()
            .id(ElementId::from(("document-version", n as usize)))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(format!("Version {n}")))
            .h(RowHeight::Detail.px(cx))
            .px(space::S)
            .justify_center()
            .gap(space::XS)
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .selectable(shown, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.pane.update(cx, |pane, cx| pane.view_version(n, cx))))
            .child(
                h_flex()
                    .gap(space::S)
                    .child(div().child(SharedString::from(format!("Version {n}"))))
                    .when(n == latest, |row| {
                        row.child(div().typeset(Type::Meta, cx).text_color(muted_ink(shown, cx)).child("current"))
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .typeset(Type::Meta, cx)
                            .text_color(muted_ink(shown, cx))
                            .child(SharedString::from(relative_time(now(), version.written))),
                    ),
            )
            .child(div().typeset(Type::Meta, cx).text_color(muted_ink(shown, cx)).truncate().child(SharedString::from(
                match &version.note {
                    Some(note) => format!("{} · {note}", author(&version.author, cx)),
                    None => author(&version.author, cx),
                },
            )))
            .into_any_element()
    }
}
