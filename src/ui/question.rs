//! What's asked before something that can't be taken back: what would happen, Cancel and the word that does it.

use std::rc::Rc;

use gpui::{App, InteractiveElement as _, ParentElement as _, SharedString, Window, div};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dialog::{Confirm, DialogFooter};

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::IconSize;

pub(super) struct Question {
    /// Tells its buttons from another's.
    pub id: &'static str,
    pub glyph: IconName,
    pub title: SharedString,
    pub text: SharedString,
    /// What the button that does it says.
    pub yes: &'static str,
}

impl Question {
    pub fn ask(self, window: &mut Window, cx: &mut App, run: impl Fn(&mut App) + 'static) {
        let run = Rc::new(run);
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (by_click, by_key) = (run.clone(), run.clone());
            // Enter is the dialog's OK wherever the keyboard is in it. It starts on Cancel, where it
            // has to cancel: a second Enter on Merge would merge otherwise.
            let cancel = Button::new(SharedString::from(format!("cancel-{}", self.id))).label("Cancel");
            let cancel = div()
                .on_action(|_: &Confirm, window, cx| window.close_dialog(cx))
                .child(cancel.on_click(|_, window, cx| window.close_dialog(cx)));
            let ok = Button::new(SharedString::from(format!("confirm-{}", self.id))).label(self.yes).primary();
            let ok = ok.on_click(move |_, window, cx| {
                window.close_dialog(cx);
                by_click(cx);
            });
            dialog
                .title(self.title.clone())
                .icon(icon(self.glyph, IconSize::Md))
                .description(self.text.clone())
                .footer(DialogFooter::new().child(cancel).child(ok))
                .on_ok(move |_, _, cx| {
                    by_key(cx);
                    true
                })
        });
    }
}
