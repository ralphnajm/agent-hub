//! A comment in a ticket's activity: what it says, the replies under it on the same card, and the box to reply in.
//! The box is a line at the card's end until it's clicked, and opens in place: the text starts where the line's words
//! were. Each comment has a draft of its own, kept until it's sent or emptied.

use std::collections::BTreeMap;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, TextareaState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use super::attachments;
use super::mentions::PickerBox;
use super::places;
use super::privacy::{choice, kept, private_mark};
use super::task_detail::{comment_anchor, comment_card, moment};
use super::task_files::{self, Editor};
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{REPLY_PLACEHOLDER, reply_text, send_button, send_keys};
use crate::ui::sizes::{IconSize, SizeExt as _, Text, space};
use ar_store::ui_state::ReplyDraft;
use ar_tasks::data::HistoryEntry;
use ar_tasks::history::Change;
use ar_tasks::hosted::linear_edits::{LinearEditAction, can_edit_comment};
use ar_tasks::{FileStore, Op, Task, TaskId};

/// The reply being written to comment `to` of task `id`.
fn draft(id: TaskId, to: u64) -> ReplyDraft {
    let kept = places::store().read(|state| state.board_drafts.replies.get(&id.0)?.get(&to).cloned());
    kept.unwrap_or_default()
}

/// Keeps what `change` makes of it, or nothing once it's as it was before anything was written.
fn keep(id: TaskId, to: u64, change: impl FnOnce(&mut ReplyDraft)) {
    places::store().update(|state| {
        let replies = state.board_drafts.replies.entry(id.0).or_default();
        let mut draft = replies.remove(&to).unwrap_or_default();
        change(&mut draft);
        if draft.text.trim().is_empty() {
            draft.text.clear();
        }
        if draft != ReplyDraft::default() {
            replies.insert(to, draft);
        }
        if replies.is_empty() {
            state.board_drafts.replies.remove(&id.0);
        }
    });
}

impl WorkspaceView {
    // ---- writing a reply ----

    /// The open boxes of task `id`: those of the replies being written.
    pub(super) fn drafted_replies(
        id: TaskId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> BTreeMap<u64, Entity<TextareaState>> {
        let drafts = places::store().read(|state| state.board_drafts.replies.get(&id.0).cloned()).unwrap_or_default();
        let written = drafts.into_iter().filter(|(_, draft)| !draft.text.is_empty());
        written.map(|(to, _)| (to, Self::reply_input(id, to, window, cx))).collect()
    }

    /// The text of the reply to comment `to` of task `id`, with its unsent draft.
    fn reply_input(id: TaskId, to: u64, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        let which = PickerBox::Reply(to);
        let dirs = Editor::Reply(id, to).dirs(&FileStore::app());
        let text = attachments::editor_content(&draft(id, to).text, &dirs, &crate::tasks::hosted_files(cx));
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(1, 8).placeholder(REPLY_PLACEHOLDER);
            input.set_value(text, window, cx);
            input
        });
        cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { secondary: true, .. } => this.send_reply(id, to, window, cx),
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                keep(id, to, |draft| draft.text = text);
                this.update_mention_picker(id, which, input, cx);
            }
            InputEvent::Blur => {
                if let Some(page) = this.page_mut(id).filter(|page| page.pressed) {
                    page.left_reply = Some(to);
                } else {
                    this.close_empty_reply(id, to, cx);
                }
            }
            _ => {}
        })
        .detach();
        input
    }

    /// Opens the box for a reply to comment `to` of task `id`, and gives it the keyboard.
    pub(super) fn open_reply(&mut self, id: TaskId, to: u64, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.page(id).and_then(|page| page.replies.get(&to).cloned());
        let input = open.unwrap_or_else(|| Self::reply_input(id, to, window, cx));
        input.update(cx, |input, cx| input.focus(window, cx));
        if let Some(page) = self.page_mut(id) {
            page.replies.insert(to, input);
        }
        cx.notify();
    }

    /// A mouse button went down on the page of task `id`.
    pub(super) fn press_page(&mut self, id: TaskId) {
        if let Some(page) = self.page_mut(id) {
            page.pressed = true;
        }
    }

    /// It came up: the empty reply the press left closes now, as what's under the pointer has its click.
    pub(super) fn release_page(&mut self, id: TaskId, cx: &mut Context<Self>) {
        let Some(page) = self.page_mut(id) else { return };
        page.pressed = false;
        if let Some(to) = page.left_reply.take() {
            self.close_empty_reply(id, to, cx);
        }
    }

    fn close_empty_reply(&mut self, id: TaskId, to: u64, cx: &mut Context<Self>) {
        let Some(input) = self.page(id).and_then(|page| page.replies.get(&to)) else { return };
        if input.read(cx).value().trim().is_empty() {
            self.close_reply(id, to, cx);
        }
    }

    /// Closes the box of the reply to comment `to`, and forgets its draft.
    fn close_reply(&mut self, id: TaskId, to: u64, cx: &mut Context<Self>) {
        keep(id, to, |draft| *draft = ReplyDraft::default());
        self.close_mention_picker(id, PickerBox::Reply(to), cx);
        if let Some(page) = self.page_mut(id) {
            page.replies.remove(&to);
        }
        cx.notify();
    }

    fn send_reply(&mut self, id: TaskId, to: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.page(id).and_then(|page| page.replies.get(&to).cloned()) else { return };
        let Some(task) = self.tasks.tasks().get(id) else { return };
        let in_private = self.tasks.history_rows(id).iter().any(|row| row.n == to && is_private(task, row));
        let private = in_private || task.remote.is_some() && draft(id, to).private;
        // What stays here needs no connection.
        if !private && self.hosted_edit_reason(task, cx).is_some() {
            return;
        }
        let text = ar_tasks::mentions::resolve(input.read(cx).value().trim(), &self.mentionable());
        if text.is_empty() {
            return;
        }
        // The files it shows are kept with the ticket as it's posted.
        let (editor, store) = (Editor::Reply(id, to), FileStore::app());
        let files = editor.staged(&store, &text);
        let said = if files.is_empty() {
            Op::Comment { id, text }
        } else {
            Op::AddFiles { id, files: files.clone(), comment: Some(text) }
        };
        if self.task_op(Op::Reply { to, op: Box::new(kept(said, private)) }, cx).is_some() {
            editor.adopt(&store, id, &files);
            self.close_reply(id, to, cx);
            self.focus_board(window, cx);
        }
    }

    // ---- the card ----

    /// Comment `first` with its `replies`, and the line or box to reply in.
    pub(super) fn render_thread(
        &self,
        task: &Task,
        first: &HistoryEntry,
        replies: &[HistoryEntry],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let page = self.page(task.id);
        let keep = page.map_or_default(|page| page.keep.clone());
        let written = page.and_then(|page| page.replies.get(&first.n));
        let writing = written.is_some_and(|input| input.focus_handle(cx).is_focused(window));
        let under: Vec<AnyElement> = replies
            .iter()
            .map(|row| {
                let name = SharedString::from(format!("Reply by {}", self.actor_name(&row.entry.actor)));
                let said = self
                    .render_said(task, row, cx)
                    .id(SharedString::from(format!("reply-said-{}", row.n)))
                    .role(gpui::Role::Comment)
                    .aria_label(name)
                    .border_t_1()
                    .border_color(theme.border);
                keep.anchor(comment_anchor(row.n), said).into_any_element()
            })
            .collect();
        // A deleted ticket takes no comment, nor a reply.
        let reply = page.filter(|page| page.comment.is_some()).map(|_| match written {
            Some(input) => self.render_open_reply(task, first, input, cx),
            None => self.render_reply_line(task.id, first, cx),
        });
        comment_card(cx)
            // The box in it is the card's end, so the card says that it has the keyboard.
            .when(writing, |card| card.border_color(theme.ring))
            .child(self.render_said(task, first, cx))
            .children(under)
            .children(reply)
            .into_any_element()
    }

    /// What opens the box of a reply to comment `first`.
    fn render_reply_line(&self, id: TaskId, first: &HistoryEntry, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let to = first.n;
        div()
            .id(SharedString::from(format!("reply-{to}")))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(format!("Reply to {}", self.actor_name(&first.entry.actor))))
            .tab_index(0)
            .px(space::M)
            .py(space::S)
            .border_t_1()
            .border_color(theme.border)
            .rounded_b(theme.radius_lg - px(1.))
            .line_height(Text::Sm.line(cx))
            .text_color(theme.muted_foreground)
            .cursor_text()
            .hover(|style| style.bg(theme.secondary))
            .focus_visible(|style| style.text_color(theme.foreground))
            .on_click(cx.listener(move |this, _, window, cx| this.open_reply(id, to, window, cx)))
            .child(REPLY_PLACEHOLDER)
            .into_any_element()
    }

    /// The box of the reply to comment `first`, its text where the line's was.
    fn render_open_reply(
        &self,
        task: &Task,
        first: &HistoryEntry,
        input: &Entity<TextareaState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, to) = (task.id, first.n);
        let editor = Editor::Reply(id, to);
        let fixed = is_private(task, first);
        let private = fixed || task.remote.is_some() && draft(id, to).private;
        let read_only = self.hosted_edit_reason(task, cx).filter(|_| !private);
        let empty = input.read(cx).value().trim().is_empty();
        let host = task.remote.as_ref().map(|remote| remote.host);
        let name = |what: &str| SharedString::from(format!("reply-{what}-{to}"));
        let reply = task_files::takes_files(v_flex().id(name("box")), editor, cx.weak_entity());
        Self::takes_picker_keys(id, reply, cx)
            .px(space::M)
            .py(space::S)
            .gap(space::S)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(reply_text(task_files::textarea(input).disabled(read_only.is_some())))
            .children(self.render_mention_picker(id, PickerBox::Reply(to), cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(task_files::attach_button(editor, name("attach"), cx.weak_entity()))
                    .children(host.map(|host| {
                        let view = cx.weak_entity();
                        choice(name("privacy"), "Reply", host, private, fixed, move |private, _, cx| {
                            keep(id, to, |draft| draft.private = private);
                            let _ = view.update(cx, |_, cx| cx.notify());
                        })
                    }))
                    .child(div().flex_1())
                    .child(
                        send_button(name("send"), "Reply", send_keys())
                            .disabled(empty || read_only.is_some())
                            .when_some(read_only, Button::tooltip)
                            .on_click(cx.listener(move |this, _, window, cx| this.send_reply(id, to, window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// What comment `row` says: who, when, and where it stands, then its words, or their editor.
    fn render_said(&self, task: &Task, row: &HistoryEntry, cx: &mut Context<Self>) -> gpui::Div {
        let entry = &row.entry;
        let said = v_flex().gap(space::S).p(space::M);
        let Change::Comment { text, for_operator, remote, .. } = &entry.change else { return said };
        let theme = cx.theme();
        let (id, n) = (task.id, row.n);
        let for_you = *for_operator && remote.is_some();
        let editing = self.page(id).and_then(|page| page.comment_edit.as_ref()).filter(|(of, _)| *of == n);
        let editable = can_edit_comment(task, entry) && self.hosted_edit_reason(task, cx).is_none();
        let by = self.actor_named(format!("comment-{n}-by"), &entry.actor, FontWeight::SEMIBOLD, cx);
        let when = format!("comment-{n}");
        let header = h_flex()
            .gap_2()
            .child(by)
            .child(
                h_flex()
                    .flex_none()
                    .gap(space::XS)
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(moment(&when, entry.at, cx))
                    .when(is_private(task, row), |time| time.child("·").child(private_mark(&when, cx))),
            )
            .when(for_you, |header| {
                header.child(
                    div()
                        .id(SharedString::from(format!("comment-posted-{n}")))
                        .role(gpui::Role::Label)
                        .aria_value("Posted to Linear for you")
                        .text(Text::Xs, cx)
                        .text_color(theme.muted_foreground)
                        .child("· Posted to Linear for you"),
                )
            })
            .when(editable, |header| {
                let text = text.clone();
                header.child(div().flex_1()).child(
                    Button::new(SharedString::from(format!("edit-comment-{n}")))
                        .icon(icon(IconName::Pencil, IconSize::Sm))
                        .tooltip("Edit comment")
                        .accessibility_label("Edit comment")
                        .small()
                        .ghost()
                        .disabled(editing.is_some())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_linear_comment(id, n, &text, window, cx);
                        })),
                )
            });
        let body = match editing {
            Some((_, input)) => Self::render_comment_editor(id, input, cx),
            None => {
                attachments::task_text(&format!("task-comment-{n}"), text, &task_files::ticket_dir(id), &task.files, cx)
            }
        };
        said.child(header).child(body)
    }

    // ---- rewriting a comment ----

    fn render_comment_editor(id: TaskId, input: &Entity<TextareaState>, cx: &mut Context<Self>) -> AnyElement {
        let cancel = cx.listener(move |this, _, _, cx| {
            if let Some(page) = this.page_mut(id) {
                page.comment_edit = None;
            }
            cx.notify();
        });
        let save = cx.listener(move |this, _, _, cx| this.save_linear_comment(id, cx));
        v_flex()
            .gap_2()
            .child(task_files::textarea(input))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel-comment-edit").label("Cancel").small().ghost().on_click(cancel))
                    .child(Button::new("save-comment-edit").label("Save comment").small().primary().on_click(save)),
            )
            .into_any_element()
    }

    fn edit_linear_comment(&mut self, id: TaskId, n: u64, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(2, 12).placeholder("Edit comment");
            input.set_value(text, window, cx);
            input.focus(window, cx);
            input
        });
        cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { secondary: true, .. }) {
                this.save_linear_comment(id, cx);
            }
        })
        .detach();
        if let Some(page) = self.page_mut(id) {
            page.comment_edit = Some((n, input));
        }
        cx.notify();
    }

    fn save_linear_comment(&mut self, id: TaskId, cx: &mut Context<Self>) {
        let Some((n, input)) = self.page(id).and_then(|page| page.comment_edit.as_ref()) else { return };
        let body = input.read(cx).value().trim().to_owned();
        if body.is_empty() {
            return;
        }
        let action = LinearEditAction::EditComment { task: id, n: *n, body };
        if let Some(page) = self.page_mut(id) {
            page.comment_edit = None;
        }
        super::linear_sync::apply(action, cx);
        cx.notify();
    }
}

/// Whether comment `row` of `task` is one that stays in Agent Hub: only on a host's ticket does that mean something.
fn is_private(task: &Task, row: &HistoryEntry) -> bool {
    task.remote.is_some() && matches!(row.entry.change, Change::Comment { private: true, .. })
}
