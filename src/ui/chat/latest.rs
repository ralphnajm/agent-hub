//! In a bot's own chat, the updates the user hasn't answered replace each
//! other: only the newest shows, and the earlier ones fold into one row
//! ("3 earlier updates") that opens to them. The first reply after the user's
//! message answers it, so it isn't an update and never folds.

use std::ops::Range;

use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, accesskit::Role, div,
};
use gpui_component::{ActiveTheme as _, h_flex};

use super::ChatView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_agents::transcript::{Item, unanswered_run, updates_in};

/// The earlier replies of a run, which fold.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Earlier {
    /// Everything from the run's first item to the end of its second-last reply.
    pub range: Range<usize>,
    /// How many replies that is.
    pub replies: usize,
}

/// The folded replies the item at `index` is among, if it is among some:
/// every update of its run (from the operator's message to the next, after the
/// reply that answers it) but the newest. `busy` is whether a turn is running, whose words aren't a reply yet.
pub(super) fn earlier_at(items: &[Item], index: usize, busy: bool) -> Option<Earlier> {
    let run = unanswered_run(items, index)?;
    let live = busy && run.end == items.len();
    let segments = updates_in(items, run, live);
    let (_, earlier) = segments.split_last()?;
    let (first, last) = (earlier.first()?, earlier.last()?);
    let range = first.start..last.end;
    range.contains(&index).then_some(Earlier { range, replies: earlier.len() })
}

/// "3 earlier updates".
fn label(replies: usize) -> String {
    if replies == 1 { "1 earlier update".to_owned() } else { format!("{replies} earlier updates") }
}

impl ChatView {
    /// The folded replies at `index`, in a bot's own chat.
    pub(super) fn earlier_at(&self, index: usize, cx: &App) -> Option<Earlier> {
        if !self.thread(cx).is_bot_home() {
            return None;
        }
        let transcript = self.transcript(cx);
        earlier_at(&transcript.items, index, transcript.busy)
    }

    /// Whether the user opened the folded replies, or find has a match in them.
    pub(super) fn earlier_is_open(&self, earlier: &Earlier) -> bool {
        self.earlier_open.contains(&earlier.range.start)
            || self.find_item().is_some_and(|item| earlier.range.contains(&item))
    }

    /// Where the folded replies start that a change at `index` changes: the
    /// ones it is among, or those a reply ends the turn of.
    pub(super) fn earlier_start(&self, index: usize, cx: &App) -> Option<usize> {
        let before = index.checked_sub(1).and_then(|before| self.earlier_at(before, cx));
        self.earlier_at(index, cx).into_iter().chain(before).map(|earlier| earlier.range.start).min()
    }

    fn toggle_earlier(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        if !self.earlier_open.remove(&range.start) {
            self.earlier_open.insert(range.start);
        }
        self.scroller.update(cx, |scroller, cx| scroller.remeasure_items(range, cx));
        cx.notify();
    }
}

/// The row the earlier replies fold into; the whole row opens or closes them.
pub(super) fn render_header(
    earlier: &Earlier,
    open: bool,
    view: &Entity<ChatView>,
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let view = view.clone();
    let range = earlier.range.clone();
    h_flex()
        .id(("earlier", range.start))
        .role(Role::Button)
        .aria_label(SharedString::from(label(earlier.replies)))
        .gap_2()
        .min_h(gpui::px(28.))
        .cursor_pointer()
        .text(Text::Sm, cx)
        .text_color(theme.muted_foreground)
        .hover(|style| style.text_color(theme.foreground))
        .child(icon(IconName::MessagesSquare, IconSize::Sm))
        .child(SharedString::from(label(earlier.replies)))
        .child(div().flex_1())
        .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm))
        .on_click(move |_, _, cx| view.update(cx, |this, cx| this.toggle_earlier(range.clone(), cx)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ar_agents::delivery::Origin;

    fn user(origin: Origin) -> Item {
        Item::User {
            text: String::new(),
            attachments: Vec::new(),
            images: Vec::new(),
            rewind: None,
            origin,
            cards: Vec::new(),
            at: None,
        }
    }

    fn agent() -> Item {
        Item::Agent { text: "ok".into(), at: None, ends_turn: false }
    }

    #[test]
    fn all_but_the_newest_reply_of_a_run_fold() {
        let items = vec![
            user(Origin::User), // 0
            agent(),            // 1
            user(Origin::App),  // 2
            agent(),            // 3
            user(Origin::App),  // 4
            agent(),            // 5
            user(Origin::App),  // 6
            agent(),            // 7
            user(Origin::User), // 8
            agent(),            // 9
        ];
        assert_eq!(earlier_at(&items, 2, false), Some(Earlier { range: 2..6, replies: 2 }));
        assert_eq!(earlier_at(&items, 5, false), Some(Earlier { range: 2..6, replies: 2 }));
        // The answer to the operator's message stays.
        assert_eq!(earlier_at(&items, 1, false), None);
        // The newest reply and the operator's messages show; a run of one has nothing earlier.
        assert_eq!(earlier_at(&items, 6, false), None);
        assert_eq!(earlier_at(&items, 7, false), None);
        assert_eq!(earlier_at(&items, 8, false), None);
        assert_eq!(earlier_at(&items, 9, false), None);
        // While a turn runs, the last reply stays whole and the turn shows below it.
        let mut running = items[..8].to_vec();
        running.push(user(Origin::App));
        running.push(agent());
        assert_eq!(earlier_at(&running, 2, true), Some(Earlier { range: 2..6, replies: 2 }));
        assert_eq!(earlier_at(&running, 6, true), None);
        assert_eq!(earlier_at(&running, 9, true), None);
        assert_eq!(label(1), "1 earlier update");
        assert_eq!(label(3), "3 earlier updates");
    }
}
