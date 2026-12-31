//! The bar under the title, the same on Overview and Files: the tabs and where the work lands. Where it stands, what's
//! next and what it adds up to is the work panel's. At its end is what only Files uses: how many are viewed and how the
//! diff is laid out. As the page narrows the branches go to the properties.

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::diff::DiffMode;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex};

use super::{PanelPlace, PullRequestScreen, ScreenTab};
use crate::ui::copy_button::CopyFeedback;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Tab, Tabs};
use crate::ui::resize_handle::workspace_width;
use crate::ui::sizes::{IconSize, space};

/// The least width of the bar that has the branches beside the tabs.
const BRANCHES_FROM: f32 = 600.;
/// The bar's height, whatever is in it.
const HEIGHT: Pixels = px(44.);
/// The base branch is cut short only past this: the work's own branch gives way first.
const BASE_WIDTH: f32 = 160.;

impl PullRequestScreen {
    /// Whether the bar has room for the branches; the properties name them otherwise.
    pub(super) fn branches_in_bar(&self, window: &Window, cx: &gpui::App) -> bool {
        let panel = if self.place(window, cx) == PanelPlace::Beside { Self::split(window, cx).width } else { px(0.) };
        workspace_width(window, cx) - panel >= px(BRANCHES_FROM)
    }

    pub(super) fn render_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        const TABS: [ScreenTab; 2] = [ScreenTab::Overview, ScreenTab::Files];
        let tabs = vec![
            Tab::label("review-tab-overview", "Overview", "Overview"),
            Tab::label("review-tab-files", "Files", "Files"),
        ];
        let view = cx.weak_entity();
        let selected = TABS.iter().position(|tab| *tab == self.tab).unwrap_or_default();
        let tabs = Tabs::new("review-tabs", self.tabs.clone(), tabs, selected, move |index, window, cx| {
            let _ = view.update(cx, |this, cx| this.show_tab(TABS[index], window, cx));
        });
        let branches = self.branches_in_bar(window, cx).then(|| self.render_lands(cx)).flatten();
        let reading = (self.tab == ScreenTab::Files).then(|| self.render_reading(cx));
        h_flex()
            .id("review-toolbar")
            .flex_none()
            .min_h(HEIGHT)
            // A tab's label is on the title's edge.
            .pl(space::L)
            .pr(space::M)
            .gap(space::S)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(tabs)
            .child(h_flex().flex_1().min_w_0().children(branches))
            .children(reading)
    }

    /// Shows what the work changed, where it's answered.
    pub fn show_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(ScreenTab::Files, window, cx);
    }

    fn show_tab(&mut self, tab: ScreenTab, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to(tab, cx);
        if tab != ScreenTab::Files {
            self.close_find(window, cx);
        }
        // Out of a box the other tab doesn't show.
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Goes to `tab`, and has the panel list the files beside them.
    pub(super) fn go_to(&mut self, tab: ScreenTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.panel.update(cx, |panel, cx| panel.follow_page(tab == ScreenTab::Files, cx));
        }
    }

    /// How many files are viewed, and how the diff is laid out.
    fn render_reading(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mode = |id: &'static str, glyph: IconName, tip: &'static str, mode: DiffMode, cx: &mut Context<Self>| {
            Button::new(id)
                .icon(icon(glyph, IconSize::Md))
                .ghost()
                .small()
                .selected(self.mode == mode)
                .accessibility_label(tip)
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
        };
        let (seen, all) = (self.viewed.len(), self.files().len());
        let words = SharedString::from(format!("{seen} / {all} viewed"));
        let viewed = (all > 0).then(|| {
            h_flex()
                .id("review-viewed-count")
                .role(gpui::Role::Status)
                .aria_label(words.clone())
                .flex_none()
                .gap(space::XS)
                .text_color(cx.theme().muted_foreground)
                .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
                .child(icon(IconName::Eye, IconSize::Md))
                .child(SharedString::from(format!("{seen}/{all}")))
        });
        h_flex().flex_none().gap(space::S).children(viewed).child(
            h_flex()
                .flex_none()
                .gap(space::XS)
                .child(mode("review-split", IconName::Columns2, "Side by side", DiffMode::Split, cx))
                .child(mode("review-unified", IconName::Rows2, "Unified", DiffMode::Unified, cx)),
        )
    }

    /// Where the work lands, as a pull request shows it: `main ← work`, each
    /// branch copied by a click. Nothing for a review without branches.
    fn render_lands(&self, cx: &gpui::App) -> Option<impl IntoElement + use<>> {
        let lands = self.lands.as_ref()?;
        Some(
            h_flex()
                .id("review-lands")
                .role(gpui::Role::Group)
                .aria_label(format!("{} ← {}", lands.base, lands.head))
                .min_w_0()
                .gap(space::XS)
                .overflow_hidden()
                .child(
                    CopyFeedback::chip(&self.copy, "review-base-branch".into(), lands.base.clone(), cx)
                        .flex_shrink_0()
                        .max_w(px(BASE_WIDTH)),
                )
                .child(icon(IconName::ArrowLeft, IconSize::Sm).flex_none().text_color(cx.theme().muted_foreground))
                .child(CopyFeedback::chip(&self.copy, "review-head-branch".into(), lands.head.clone(), cx)),
        )
    }
}
