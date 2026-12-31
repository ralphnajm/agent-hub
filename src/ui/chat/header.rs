//! What a chat has in the title bar: its panel's toggle, and where its work stands while that's hidden.

use super::ChatView;

use gpui::{Context, IntoElement as _, ParentElement as _, Styled as _};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Selectable as _, Sizable as _};

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, TITLE_BAR_CONTROL_SIZE};

impl ChatView {
    /// What the title bar has on the right for the chat, or for the file open from it.
    pub fn header_actions(&mut self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let panel = self.panel.clone();
        let work = (!self.show_panel).then(|| panel.update(cx, |panel, cx| panel.compact_work(cx))).flatten();
        work.into_iter().chain([self.files_toggle(cx)]).collect()
    }

    /// The button of the files beside the chat, or beside the file open.
    fn files_toggle(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let changed = self.folder.read(cx).changes.work_files().len();
        let files_tip = if self.show_panel {
            "Hide files".to_owned()
        } else if changed > 0 {
            format!("Show files and changes ({changed})")
        } else {
            "Show files and changes".to_owned()
        };
        Button::new("toggle-files")
            .ghost()
            .with_size(TITLE_BAR_CONTROL_SIZE)
            .size(TITLE_BAR_CONTROL_SIZE)
            .p_0()
            .flex_none()
            .child(icon(IconName::PanelRight, IconSize::Md))
            .accessibility_label(files_tip.clone())
            .tooltip(files_tip)
            .selected(self.show_panel)
            .toggled(self.show_panel)
            .on_click(cx.listener(|this, _, _, cx| this.set_panel_open(!this.show_panel, cx)))
            .into_any_element()
    }
}
