//! The bar under the title, the same on Overview and Files: the tabs, what the work adds up to and where it lands. Where
//! it stands and what's next is the work panel's. What only one tab uses is in that tab. As the page narrows the
//! branches go to the properties.

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    StatefulInteractiveElement as _, Styled as _, Window, px,
};
use gpui_component::{ActiveTheme as _, h_flex};

use super::{PanelPlace, PullRequestScreen, ScreenTab};
use crate::ui::copy_button::CopyFeedback;
use crate::ui::files::line_counts;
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

    /// The lines added and removed in all, once they're read.
    fn render_totals(&self, cx: &gpui::App) -> Option<AnyElement> {
        let (additions, deletions) =
            self.files().iter().fold((0, 0), |(a, d), file| (a + file.additions, d + file.deletions));
        (additions + deletions > 0).then(|| line_counts(additions, deletions, cx).into_any_element())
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
            .children(self.render_totals(cx))
            .child(h_flex().flex_1().min_w_0().children(branches))
    }

    /// Shows what the work changed, where it's answered.
    pub fn show_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(ScreenTab::Files, window, cx);
    }

    fn show_tab(&mut self, tab: ScreenTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab != ScreenTab::Files {
            self.close_find(window, cx);
        }
        // Out of a box the other tab doesn't show.
        self.focus.focus(window, cx);
        cx.notify();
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
