//! A document's page: the editor, and beside it where it's hosted, its history and the tickets
//! that link it.

use gpui::{
    AnyElement, AppContext as _, Context, ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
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
use crate::ui::sizes::{SizeExt as _, Text};
use crate::ui::trail;
use ar_store::threads::relative_time;
use ar_tasks::documents::DocVersion;

/// How wide the pane of history and links is.
const SIDE: f32 = 272.;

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
        let hint = "Pick one in the sidebar, or make one with +.";
        main.child(empty_state(IconName::FileText, "No document open", hint, None, cx)).into_any_element()
    }
}

impl DocPage {
    fn render_side(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let heading = |label: &'static str| {
            div().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted_foreground).child(label)
        };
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
                    .min_h_8()
                    .px_2()
                    .gap_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.secondary))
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
        v_flex()
            .id("document-side")
            .w(px(SIDE))
            .h_full()
            .flex_none()
            .overflow_y_scroll()
            .px_3()
            .py_4()
            .gap_5()
            .border_l_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .text(Text::Sm, cx)
            .children(
                detail
                    .doc
                    .remote
                    .as_ref()
                    .map(|remote| host_row("document-host", remote, Some(&detail.doc.id.key()), cx)),
            )
            .child(v_flex().gap_1().child(heading("History")).children(versions))
            .child(v_flex().gap_1().child(heading("Referenced by")).child(if links.is_empty() {
                div().px_2().text_color(theme.muted_foreground).child("No ticket links it").into_any_element()
            } else {
                v_flex().gap_0p5().children(links).into_any_element()
            }))
            .into_any_element()
    }

    fn render_version(&self, version: &DocVersion, latest: u32, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let n = version.n;
        let shown = self.pane.read(cx).viewing.unwrap_or(latest) == n;
        v_flex()
            .id(ElementId::from(("document-version", n as usize)))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(format!("Version {n}")))
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .when(shown, |row| row.bg(theme.sidebar_accent).text_color(theme.sidebar_accent_foreground))
            .hover(|style| style.bg(theme.sidebar_accent))
            .on_click(cx.listener(move |this, _, _, cx| this.pane.update(cx, |pane, cx| pane.view_version(n, cx))))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().font_weight(FontWeight::MEDIUM).child(SharedString::from(format!("Version {n}"))))
                    .when(n == latest, |row| {
                        row.child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).child("current"))
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .text(Text::Xs, cx)
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(relative_time(now(), version.written))),
                    ),
            )
            .child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).truncate().child(SharedString::from(
                match &version.note {
                    Some(note) => format!("{} · {note}", author(&version.author, cx)),
                    None => author(&version.author, cx),
                },
            )))
            .into_any_element()
    }
}
