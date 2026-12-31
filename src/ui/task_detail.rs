//! A task's page, in the main area as in Linear: its title and description
//! (edited in place), subtasks, threads and activity with a comment box, and
//! a column of its properties, each a chip that opens a picker, led by the way
//! to it on its host. Once it has work, the column is its work panel
//! (`ui::work_panel`), whose first tab they are. The title bar holds the path to it, the ticket's menu and
//! the properties pane toggle.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::{Confirm, DialogFooter};
use gpui_component::input::{Escape, Input, InputEvent, InputState, TextareaState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use jiff::tz::TimeZone;

use super::attachments;
use super::board::status_icon;
use super::host_mark::host_row;
use super::hover_card::{self, HoverCardExt as _, Target as Link};
use super::mentions::PickerBox;
use super::person_card::with_actors_card;
use super::places;
use super::privacy::{choice, kept, private_mark};
use super::sidebar::path_name;
use super::task_files::{self, Editor};
use super::task_picker::{Field, Target};
use super::ticket_activity::{self, Line};
use super::trail;
use super::workspace::WorkspaceView;
use crate::clock::now;
use crate::ui::assets::{app_mark, host_icon};
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{
    BoxState, PLACEHOLDER, message_box, message_text, property_column, property_row, send_button, send_keys,
};
use crate::ui::resize_handle::{Side, Split, pane_toggle, pane_visible, show_pane, workspace_width};
use crate::ui::sizes::{IconSize, SizeExt as _, Text, Type, space};
use crate::ui::work_panel::WorkPanel;
use ar_data::app_usage::How;
use ar_store::threads::{ThreadState, relative_time};
use ar_store::ui_state::{PageStep, Pane};
use ar_tasks::data::HistoryEntry;
use ar_tasks::history::Change;
use ar_tasks::hosted::linear_edits::{LinearEditAction, can_edit_comment};
use ar_tasks::hosted_keys::HostedKeys;
use ar_tasks::{
    Actor, Assignee, Edit, FileStore, NewTask, Op, PullRequest, PullRequestRef, Role, Status, Task, TaskId, Tasks,
    ThreadRef,
};

/// The page's text column, at most this wide.
const TEXT_WIDTH: f32 = 760.;

/// The panel of a ticket's work, and where the page has it.
struct TicketPanel {
    view: Entity<WorkPanel>,
    place: PanelPlace,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelPlace {
    Beside,
    /// Under the text, with its bar in the title bar.
    Below,
    /// Hidden, with its bar in the title bar.
    Away,
}

/// What the page goes to comment `n` of the ticket's history by.
pub(super) fn comment_anchor(n: u64) -> String {
    format!("comment:{n}")
}

impl WorkspaceView {
    /// Opens the operator's delete confirmation from any task surface.
    pub(super) fn confirm_task_delete(
        &mut self,
        id: TaskId,
        forever: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tasks = self.tasks.tasks();
        let Some(task) = tasks.get_including_deleted(id).filter(|task| task.deleted == forever) else { return };
        let (heading, title, action) = if forever {
            (format!("Delete {id} for good?").into(), "This can't be undone.".into(), "Delete forever")
        } else {
            (SharedString::from("Delete ticket?"), SharedString::from(task.title.clone()), "Delete")
        };
        let has_subtasks = !forever && tasks.children(id).next().is_some();
        // A ticket in Linear is archived there too, and restoring it unarchives it.
        let archived_on = task.remote.as_ref().filter(|_| !forever).map(|remote| remote.host.label());
        let include_subtasks = Rc::new(Cell::new(false));
        let error = Rc::new(RefCell::new(None::<SharedString>));
        let view = cx.weak_entity();
        let cancel_focus = cx.focus_handle();
        let first_render = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first_render.replace(false) {
                cancel_focus.focus(window, cx);
            }
            let choice = include_subtasks.clone();
            let confirmed_choice = include_subtasks.clone();
            let error = error.clone();
            let shown_error = error.borrow().clone();
            let view = view.clone();
            let theme = cx.theme();
            dialog
                .title(heading.clone())
                .centered()
                .close_button(false)
                .overlay_closable(false)
                .on_ok(move |_, window, cx| {
                    let result = view.update(cx, |this, cx| {
                        if forever {
                            this.tasks.delete_forever(id)?;
                            this.tasks_followed(cx);
                            Ok(())
                        } else {
                            this.apply_task(
                                &Role::Operator,
                                Op::Delete { id, with_subtasks: confirmed_choice.get() },
                                cx,
                            )
                            .map(|_| ())
                        }
                    });
                    if let Ok(Err(err)) = result {
                        *error.borrow_mut() = Some(err.to_string().into());
                        window.refresh();
                        return false;
                    }
                    true
                })
                .child(
                    v_flex()
                        .gap_3()
                        .text(Text::Sm, cx)
                        .child(
                            div()
                                .id("delete-task-message")
                                .role(gpui::Role::Label)
                                .aria_value(title.clone())
                                .text(Text::Base, cx)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.clone()),
                        )
                        .when(!forever, |body| {
                            body.child(div().text_color(theme.muted_foreground).child(match archived_on {
                                Some(host) => format!(
                                    "It will also be archived in {host}. You can restore it from Tasks › \
                                         Recently deleted, which unarchives it."
                                ),
                                None => "You can restore it from Tickets › Recently deleted.".to_owned(),
                            }))
                            .child(div().text_color(theme.muted_foreground).child(
                                "Linked chats are kept and unlinked from deleted tickets. Running chats continue.",
                            ))
                        })
                        .when(has_subtasks, |this| {
                            this.child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        Checkbox::new("include-subtasks")
                                            .label("Delete with subtasks")
                                            .checked(choice.get())
                                            .on_change(move |checked, window, _| {
                                                choice.set(*checked);
                                                window.refresh();
                                            }),
                                    )
                                    .child(div().text_color(theme.muted_foreground).child(if include_subtasks.get() {
                                        "All subtasks will also be deleted."
                                    } else {
                                        "Subtasks will stay on the board as separate tickets."
                                    })),
                            )
                        })
                        .when_some(shown_error, |this, message| {
                            this.child(
                                div()
                                    .id("delete-task-error")
                                    .role(gpui::Role::Alert)
                                    .aria_label(message.clone())
                                    .text_color(theme.danger)
                                    .child(message),
                            )
                        }),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-delete-task")
                                .label("Cancel")
                                .track_focus(&cancel_focus)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("confirm-delete-task").label(action).danger().on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(Confirm { secondary: false }), cx);
                        })),
                )
        });
    }

    /// Gives the keyboard to the Tasks side, for its shortcuts.
    pub(super) fn focus_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.board.focus_handle(cx).clone().focus(window, cx);
    }

    /// Turns the task's title into a field, in place.
    pub(super) fn start_editing(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.tasks().get(id).cloned() else { return };
        if self.hosted_edit_reason(&task, cx).is_some() {
            return;
        }
        let title = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Ticket title");
            input.set_value(task.title.clone(), window, cx);
            input
        });
        cx.subscribe_in(&title, window, move |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.save_title(id, window, cx),
            _ => {}
        })
        .detach();
        title.update(cx, |title, cx| title.focus(window, cx));
        if let Some(page) = self.page_mut(id) {
            page.title = Some(title);
        }
        cx.notify();
    }

    /// Turns the task's description into a field, in place.
    pub(super) fn start_editing_purpose(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.tasks().get(id).cloned() else { return };
        if self.hosted_edit_reason(&task, cx).is_some() {
            return;
        }
        let dirs = Editor::Purpose(id).dirs(&FileStore::app());
        let purpose = cx.new(|cx| {
            let mut input =
                TextareaState::new(window, cx).auto_grow(4, 30).placeholder("What to do and why, and when it's done");
            input.set_value(
                attachments::editor_content(&task.purpose, &dirs, &crate::tasks::hosted_files(cx)),
                window,
                cx,
            );
            attachments::cursor_to_end(&mut input, window, cx);
            input
        });
        cx.subscribe_in(&purpose, window, move |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { secondary: true, .. } | InputEvent::Blur => this.save_purpose(id, window, cx),
            InputEvent::Change => this.update_mention_picker(id, PickerBox::Purpose, input, cx),
            _ => {}
        })
        .detach();
        purpose.update(cx, |purpose, cx| purpose.focus(window, cx));
        if let Some(page) = self.page_mut(id) {
            page.purpose = Some(purpose);
        }
        cx.notify();
    }

    fn save_title(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.page_mut(id).and_then(|page| page.title.take()) else { return };
        let title = input.read(cx).value().trim().to_owned();
        let changed = self.tasks.tasks().get(id).is_some_and(|task| task.title != title);
        if !title.is_empty() && changed {
            let edit = Edit { title: Some(title), ..Edit::default() };
            if self.task_op(Op::Edit { id, edit }, cx).is_none() {
                // Keep what was typed when the change was refused.
                if let Some(page) = self.page_mut(id) {
                    page.title = Some(input);
                }
            }
        }
        self.keys_back_to_ticket(id, window, cx);
        cx.notify();
    }

    fn save_purpose(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.page_mut(id).and_then(|page| page.purpose.take()) else { return };
        self.close_mention_picker(id, PickerBox::Purpose, cx);
        let purpose = input.read(cx).value().trim_end().to_owned();
        let (editor, store) = (Editor::Purpose(id), FileStore::app());
        // The files added to it are kept with the ticket as it's saved.
        let files = editor.staged(&store, &purpose);
        let mut saved = true;
        if self.tasks.tasks().get(id).is_some_and(|task| task.purpose != purpose) {
            let edit = Edit { purpose: Some(purpose), ..Edit::default() };
            saved = self.task_op(Op::Edit { id, edit }, cx).is_some();
        }
        if saved && !files.is_empty() {
            saved = self.task_op(Op::AddFiles { id, files: files.clone(), comment: None }, cx).is_some();
        }
        if saved {
            editor.adopt(&store, id, &files);
        } else if let Some(page) = self.page_mut(id) {
            page.purpose = Some(input);
        }
        self.keys_back_to_ticket(id, window, cx);
        cx.notify();
    }

    /// Gives the page of ticket `id` the keys as one of its fields closes, unless the field was left
    /// for another page.
    fn keys_back_to_ticket(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        if self.ticket_on_top() == Some(id) {
            self.focus_board(window, cx);
        }
    }

    /// Drops the title or description being edited, unsaved.
    fn cancel_editing(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.page_mut(id) {
            page.title = None;
            if page.purpose.take().is_some() {
                Editor::Purpose(id).discard(&FileStore::app());
            }
        }
        self.close_mention_picker(id, PickerBox::Purpose, cx);
        self.focus_board(window, cx);
        cx.notify();
    }

    /// The comment box of task `id`, with its unsent draft.
    pub(super) fn comment_box(id: TaskId, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        let draft = places::store().read(|state| state.board_drafts.comments.get(&id.0).cloned()).unwrap_or_default();
        let dirs = Editor::Comment(id).dirs(&FileStore::app());
        let comment = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(1, 8).placeholder(PLACEHOLDER);
            input.set_value(attachments::editor_content(&draft, &dirs, &crate::tasks::hosted_files(cx)), window, cx);
            input
        });
        cx.subscribe_in(&comment, window, move |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { secondary: true, .. } => this.add_comment(id, window, cx),
            InputEvent::Change => {
                super::board::keep_comment(id, &input.read(cx).value());
                this.update_mention_picker(id, PickerBox::Comment, input, cx);
            }
            _ => {}
        })
        .detach();
        comment
    }

    pub(super) fn add_comment(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.page(id) else { return };
        let (Some(input), blocking) = (page.comment.clone(), page.blocking) else { return };
        let Some(task) = self.tasks.tasks().get(id) else { return };
        let private = super::board::comment_is_private(task);
        // What stays here needs no connection.
        if !private && self.hosted_edit_reason(task, cx).is_some() {
            return;
        }
        // Names typed without the picker count as mentions too.
        let text = ar_tasks::mentions::resolve(input.read(cx).value().trim(), &self.mentionable());
        if text.is_empty() && !blocking {
            return;
        }
        // The files it shows are kept with the ticket as it's posted.
        let (editor, store) = (Editor::Comment(id), FileStore::app());
        let files = editor.staged(&store, &text);
        let posted = if blocking {
            // The comment is what it asks; the files it shows are kept after.
            let block = Op::SetStatus { id, status: Status::Blocked, comment: Some(text) };
            let blocked = self.task_op(kept(block, private), cx);
            blocked.is_some()
                && (files.is_empty()
                    || self.task_op(Op::AddFiles { id, files: files.clone(), comment: None }, cx).is_some())
        } else if files.is_empty() {
            self.task_op(kept(Op::Comment { id, text }, private), cx).is_some()
        } else {
            self.task_op(kept(Op::AddFiles { id, files: files.clone(), comment: Some(text) }, private), cx).is_some()
        };
        if posted {
            if let Some(page) = self.page_mut(id) {
                page.blocking = false;
                page.mention_picker = None;
            }
            editor.adopt(&store, id, &files);
            input.update(cx, |input, cx| input.set_value("", window, cx));
            // Setting the box's text tells nobody, so its draft goes here.
            super::board::keep_comment(id, "");
            super::board::keep_comment_private(id, false);
        }
    }

    /// Opens the box for a subtask's title under the subtasks.
    fn open_subtask(&mut self, id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        if self.tasks.tasks().get(id).is_some_and(|task| !subtasks_allowed(task)) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Subtask title"));
        cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.add_subtask(id, window, cx),
            InputEvent::Blur
                if this
                    .page(id)
                    .and_then(|page| page.subtask.as_ref())
                    .is_some_and(|input| input.read(cx).value().trim().is_empty()) =>
            {
                if let Some(page) = this.page_mut(id) {
                    page.subtask = None;
                }
                cx.notify();
            }
            _ => {}
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        if let Some(page) = self.page_mut(id) {
            page.subtask = Some(input);
        }
        cx.notify();
    }

    /// Makes the subtask named in its box, and keeps the box for the next.
    fn add_subtask(&mut self, parent: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.page(parent).and_then(|page| page.subtask.clone()) else { return };
        let title = input.read(cx).value().trim().to_owned();
        if title.is_empty() {
            return;
        }
        let repo = self.tasks.tasks().get(parent).and_then(|task| task.repo.clone());
        let new = NewTask { title, repo, parent: Some(parent), ready: true, ..NewTask::default() };
        if self.task_op(Op::Create(new), cx).is_some() {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Opens a ticket's thread from its page: a bot's to read, over it.
    pub(super) fn open_task_thread(&mut self, thread: &ThreadRef, window: &mut Window, cx: &mut Context<Self>) {
        if self.threads_bot(thread, cx).is_some() {
            self.open_page(PageStep::Thread(trail::chat_ref(thread)), window, cx);
            return;
        }
        self.open_linked_thread(thread, window, cx);
    }

    /// The ticket page's keys open its pickers.
    fn task_page_key(&mut self, id: TaskId, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let field = match key {
            _ if self.tasks.tasks().get(id).is_none() => return false,
            "delete" => {
                self.confirm_task_delete(id, false, window, cx);
                return true;
            }
            "r" => Field::Run,
            "s" => Field::Status,
            "p" => Field::Priority,
            "a" => Field::Assignee,
            "l" => Field::Labels,
            "shift-p" => Field::Project,
            // Only a ticket in a project has a milestone.
            "shift-m" if self.tasks.tasks().get(id).is_some_and(|task| task.project.is_some()) => Field::Milestone,
            _ => return false,
        };
        // Run counts itself, once it does something.
        if let Some(command) = field.command().filter(|_| field != Field::Run) {
            crate::app_usage::ran(command, How::Shortcut);
        }
        if self.one_column(window, cx) {
            // They're under the description.
            if let Some(page) = self.page(id) {
                page.keep.jump_to("properties");
            }
        } else {
            show_pane(Pane::TaskProperties);
        }
        if let Some(panel) = self.page(id).and_then(|page| page.panel.clone()) {
            panel.update(cx, WorkPanel::show_details);
        }
        if field == Field::Run {
            self.press_run(id, How::Shortcut, window, cx);
        } else {
            self.open_picker(field, Target::Task(id), window, cx);
        }
        true
    }

    /// The panel of ticket `id`'s work, whose first tab is the ticket's properties.
    pub(super) fn new_ticket_panel(&mut self, id: TaskId, cx: &mut Context<Self>) -> Entity<WorkPanel> {
        let (view, reviews) = (cx.weak_entity(), self.reviews.clone());
        let details = move |_: &mut Window, cx: &mut App| {
            let drawn = view.update(cx, |this, cx| {
                let task = this.tasks.tasks().get(id).cloned()?;
                Some(this.render_properties(&task, cx).into_any_element())
            });
            drawn.ok().flatten().unwrap_or_else(|| gpui::Empty.into_any_element())
        };
        let page = self.board.focus_handle(cx).clone();
        cx.new(|cx| WorkPanel::on_ticket(reviews, page, details, cx))
    }

    /// The folder the agent of `task` works in, while the ticket is open.
    fn work_folder(&self, task: &Task, cx: &App) -> Option<PathBuf> {
        let thread = task.threads.executing.as_ref().filter(|_| task.is_open())?;
        if let Some(runner) = self.runners.get(&thread.id) {
            return Some(runner.read(cx).folder().read(cx).path().to_path_buf());
        }
        let meta = self.workspace.thread(&thread.repo, &thread.id)?;
        Some(meta.workspace.clone().unwrap_or_else(|| thread.repo.clone()))
    }

    /// Has the panel of ticket `id` follow the folder its agent works in now. A worktree that's gone has no work.
    pub(super) fn follow_work_folder(&mut self, id: TaskId, cx: &mut Context<Self>) {
        let at = self.tasks.tasks().get(id).and_then(|task| self.work_folder(task, cx));
        let Some(page) = self.page_mut(id).filter(|page| page.work_folder != at) else { return };
        page.work_folder.clone_from(&at);
        let Some(panel) = page.panel.clone() else { return };
        let folder = at.filter(|at| at.is_dir()).map(|at| self.folder(&at, cx));
        panel.update(cx, |panel, cx| panel.set_ticket_folder(folder, cx));
    }

    /// The panel of `task`'s work as it's about to be drawn: none while the ticket has no work.
    fn ticket_panel(&mut self, task: &Task, window: &Window, cx: &mut Context<Self>) -> Option<TicketPanel> {
        let id = task.id;
        let page = self.page(id)?;
        let view = page.panel.clone()?;
        if page.work_folder != self.work_folder(task, cx) {
            // Not in the middle of drawing.
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = this.update(cx, |this, cx| this.follow_work_folder(id, cx));
            });
        }
        let own = self.tasks.tasks().review_of(id).map(|review| review.id);
        let thread = task.threads.executing.clone().map(|thread| {
            let agent = self.agent_at_work(&thread, cx);
            (thread, agent)
        });
        let place = if self.one_column(window, cx) {
            PanelPlace::Below
        } else if pane_visible(Pane::TaskProperties) {
            PanelPlace::Beside
        } else {
            PanelPlace::Away
        };
        let menu = Self::task_menu(id, false, true, cx.weak_entity());
        let there = view.update(cx, |panel, cx| {
            panel.stacked = place == PanelPlace::Below;
            // In the title bar its menu is the ticket's too.
            panel.menu_end = (place != PanelPlace::Beside).then(|| Rc::new(menu) as _);
            panel.follow_ticket(task, own, thread, cx)
        });
        there.then_some(TicketPanel { view, place })
    }

    /// Whether the agent of `thread` is at work: none where the operator can't ask it for something, as it works for a
    /// bot or is done.
    fn agent_at_work(&self, thread: &ThreadRef, cx: &App) -> Option<bool> {
        let meta = self.workspace.thread(&thread.repo, &thread.id)?;
        if self.threads_bot(thread, cx).is_some() || meta.finished_at.is_some() {
            return None;
        }
        Some(match self.runners.get(&thread.id).map(|runner| runner.read(cx)) {
            Some(runner) => runner.is_busy() || runner.in_background(),
            None => matches!(meta.state, ThreadState::Running | ThreadState::Retrying) || meta.background,
        })
    }

    /// What the top bar has on the right for ticket `id`.
    pub(super) fn ticket_actions(&mut self, id: TaskId, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(task) = self.tasks.tasks().get_including_deleted(id).cloned() else { return Vec::new() };
        if task.deleted {
            let restore = Button::new("restore-deleted-task")
                .label("Restore")
                .icon(icon(IconName::ArchiveRestore, IconSize::Sm))
                .small()
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| this.restore_task(id, false, cx)));
            let forever = Button::new("delete-task-forever")
                .label("Delete forever")
                .icon(icon(IconName::Trash, IconSize::Sm))
                .small()
                .danger()
                .on_click(cx.listener(move |this, _, window, cx| this.confirm_task_delete(id, true, window, cx)));
            return vec![restore.into_any_element(), forever.into_any_element()];
        }
        let properties = (!self.one_column(window, cx))
            .then(|| pane_toggle(Pane::TaskProperties, Side::Right, "ticket properties").into_any_element());
        let panel = self.ticket_panel(&task, window, cx).filter(|panel| panel.place != PanelPlace::Beside);
        let work = panel.and_then(|panel| panel.view.update(cx, WorkPanel::compact));
        let first = work.unwrap_or_else(|| Self::task_menu_button(id, cx.weak_entity()).into_any_element());
        std::iter::once(first).chain(properties).collect()
    }

    /// Ticket `id`'s page, with its keys.
    pub(super) fn render_ticket(&mut self, id: TaskId, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let page = self.render_task_page(id, window, cx)?;
        let focus = self.board.focus_handle(cx).clone();
        Some(
            div()
                .id("ticket")
                .flex()
                .size_full()
                .min_w_0()
                .track_focus(&focus)
                .bg(cx.theme().background)
                .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    let shift = event.keystroke.modifiers == gpui::Modifiers::shift();
                    if !(shift || event.keystroke.modifiers == gpui::Modifiers::default())
                        || event.is_held
                        || window.has_focused_input(cx)
                        || window.has_active_dialog(cx)
                        || this.board.new_task.as_ref().is_some_and(|form| form.open)
                    {
                        return;
                    }
                    let key = event.keystroke.key.as_str();
                    let key = if shift { format!("shift-{key}") } else { key.to_owned() };
                    if this.task_page_key(id, &key, window, cx) {
                        cx.stop_propagation();
                    }
                }))
                .child(page)
                .into_any_element(),
        )
    }

    /// Task `id`'s page: its text and activity, and its properties beside them.
    fn render_task_page(&mut self, id: TaskId, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let task = self.tasks.tasks().get_including_deleted(id)?.clone();
        if task.deleted {
            return Some(self.render_deleted_task_page(&task, window, cx));
        }
        let theme = cx.theme().clone();
        let page = self.page(id)?;
        let (title_input, purpose_input) = (page.title.clone(), page.purpose.clone());
        let (subtask_input, scroll, keep) = (page.subtask.clone(), page.page_scroll.clone(), page.keep.clone());

        let read_only = self.hosted_edit_reason(&task, cx);
        let title = match title_input {
            Some(input) => div().child(Input::new(&input).large()).into_any_element(),
            None => div()
                .id("task-title")
                .role(gpui::Role::Button)
                .aria_label("Edit title")
                .typeset(Type::Title, cx)
                .cursor_text()
                .on_click(cx.listener(move |this, _, window, cx| this.start_editing(id, window, cx)))
                .child(SharedString::from(task.title.clone()))
                .when_some(read_only.clone(), |el, why| {
                    el.tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(why.clone()).build(window, cx))
                })
                .into_any_element(),
        };
        let purpose = match purpose_input {
            Some(input) => {
                let editor = Editor::Purpose(id);
                let purpose_editor = task_files::takes_files(
                    v_flex().id("task-purpose-editor").gap_1().rounded_md().border_1(),
                    editor,
                    cx.weak_entity(),
                );
                Self::takes_picker_keys(id, purpose_editor, cx)
                    .border_color(gpui::transparent_black())
                    .child(task_files::textarea(&input))
                    .children(self.render_mention_picker(id, PickerBox::Purpose, cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(task_files::attach_button(editor, "task-purpose-attach", cx.weak_entity()))
                            .child(
                                div()
                                    .text(Text::Xs, cx)
                                    .text_color(theme.muted_foreground)
                                    .child("Ctrl+Enter to save, Esc to cancel"),
                            ),
                    )
                    .into_any_element()
            }
            None if task.purpose.trim().is_empty() => div()
                .id("task-purpose")
                .cursor_text()
                .text_color(theme.muted_foreground)
                .on_click(cx.listener(move |this, _, window, cx| this.start_editing_purpose(id, window, cx)))
                .child("Add description…")
                .when_some(read_only.clone(), |el, why| {
                    el.tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(why.clone()).build(window, cx))
                })
                .into_any_element(),
            None => div()
                .id("task-purpose")
                .cursor_text()
                .on_click(cx.listener(move |this, _, window, cx| this.start_editing_purpose(id, window, cx)))
                .child(attachments::task_text(
                    "task-purpose-text",
                    &task.purpose,
                    &task_files::ticket_dir(id),
                    &task.files,
                    cx,
                ))
                .when_some(read_only.clone(), |el, why| {
                    el.tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(why.clone()).build(window, cx))
                })
                .into_any_element(),
        };

        let parent = task.parent.and_then(|parent| self.tasks.tasks().get(parent).cloned());
        let children: Vec<Task> = self.tasks.tasks().children(id).cloned().collect();
        let (done, total) = self.tasks.tasks().progress(id);
        let subtasks: Vec<AnyElement> = children
            .iter()
            .map(|child| div().mx(-space::S).child(Self::task_row(child, "sub", cx)).into_any_element())
            .collect();
        let subtask_box = subtask_input.as_ref().map(|input| {
            h_flex()
                .gap_2()
                .child(icon(IconName::Circle, IconSize::Sm).text_color(theme.muted_foreground))
                .child(div().flex_1().child(Input::new(input).small()))
        });
        let activity = self.render_activity(&task, window, cx);
        let one_column = self.one_column(window, cx);
        let panel = self.ticket_panel(&task, window, cx).map(|panel| panel.view);
        let files = self.render_attachments(&task, cx);
        // Without files, Attach files sits beside Add subtask.
        let attach = files.is_none().then(|| Self::attach_files_button(task.id, cx));
        let new_plan = self.new_plan_button(task.id, cx);

        let text = page_part(cx)
            .pt(space::XXL)
            .children(parent.map(|parent| {
                let other = parent.id;
                h_flex()
                    .id("task-parent")
                    .hover_card(Link::Ticket(other))
                    .gap_1p5()
                    .text(Text::Sm, cx)
                    .text_color(theme.muted_foreground)
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme.foreground))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_page(trail::ticket(other), window, cx)))
                    .child("Subtask of")
                    .child(SharedString::from(format!("{other} {}", parent.title)))
            }))
            .child(v_flex().gap_3().child(title).children(self.waiting_mark(&task, cx)).child(purpose))
            .children(files)
            .children(self.documents_section(&task, cx))
            .child(
                v_flex()
                    .gap_1()
                    .text(Text::Sm, cx)
                    .when(total > 0, |this| {
                        this.child(section_heading(format!("Subtasks {done}/{total}"), cx)).children(subtasks)
                    })
                    .children(subtask_box)
                    .when(subtask_input.is_none() || attach.is_some() || new_plan.is_some(), |this| {
                        this.child(
                            h_flex()
                                .ml(-space::S)
                                .gap(space::XS)
                                .when(subtask_input.is_none(), |row| {
                                    row.child(
                                        Button::new("add-subtask")
                                            .icon(icon(IconName::Plus, IconSize::Sm))
                                            .label("Add subtask")
                                            .ghost()
                                            .small()
                                            .disabled(!subtasks_allowed(&task))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_subtask(id, window, cx);
                                            })),
                                    )
                                })
                                .children(new_plan)
                                .children(attach),
                        )
                    }),
            );
        let activity =
            page_part(cx).pt(space::XL).pb(space::XXXL).child(div().h(px(1.)).bg(theme.border)).child(activity);
        let left = cx.listener(move |this, _: &Escape, window, cx| {
            // An open picker takes it first, a property's or the one in the box it's under.
            let picking = this.board.picker.is_some();
            let Some(page) = this.page_mut(id).filter(|page| !picking && page.mention_picker.is_none()) else { return };
            if page.title.is_some() || page.purpose.is_some() {
                cx.stop_propagation();
                this.cancel_editing(id, window, cx);
            } else if page.comment_edit.take().is_some() || page.subtask.take().is_some() {
                cx.stop_propagation();
                this.focus_board(window, cx);
                cx.notify();
            } else if window.has_focused_input(cx) {
                // A text box takes it first: it's left, and the next Escape goes back.
                cx.stop_propagation();
                this.focus_board(window, cx);
                cx.notify();
            }
        });

        let column = |content: AnyElement| {
            let column = div()
                .id("task-page")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .vertical_scrollbar(&scroll)
                .capture_action(left)
                .child(content);
            keep.column(&scroll, column)
        };
        if one_column {
            let properties = match panel {
                // Its rows start where the text does.
                Some(panel) => div().px(space::S).child(panel),
                None => self.render_properties(&task, cx).px(space::L).pb(space::S),
            };
            let properties = keep.anchor("properties", properties.w_full().max_w(px(TEXT_WIDTH)).mx_auto());
            let content = v_flex().w_full().child(text).child(properties).child(activity);
            return Some(column(content.into_any_element()).into_any_element());
        }
        let text = v_flex().w_full().child(text).child(activity);
        let split = Split::panel(Pane::TaskProperties, px(280.), workspace_width(window, cx), window, cx);
        Some(
            h_flex()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_start()
                .child(div().flex_1().min_w_0().h_full().child(column(text.into_any_element())))
                .when(pane_visible(Pane::TaskProperties), |row| {
                    let column = property_column("task-properties", split.width, cx);
                    row.child(match panel {
                        Some(panel) => column.child(panel).into_any_element(),
                        None => column
                            .child(self.render_properties(&task, cx).min_h_full())
                            .overflow_y_scrollbar()
                            .into_any_element(),
                    })
                    .child(split.handle(window, cx, None))
                })
                .into_any_element(),
        )
    }

    fn render_deleted_task_page(&self, task: &Task, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let host = task.remote.as_ref().map(|remote| host_row("task-host", remote, Some(&task.key()), cx));
        div()
            .id("deleted-task-page")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(TEXT_WIDTH))
                    .mx_auto()
                    .px(space::XL)
                    .pt(space::XXL)
                    .pb(space::XXXL)
                    .gap(space::XL)
                    .typeset(Type::Prose, cx)
                    .child(div().typeset(Type::Title, cx).child(SharedString::from(task.title.clone())))
                    .children(host.map(|host| div().mx(-space::S).child(host)))
                    .when(!task.purpose.trim().is_empty(), |page| {
                        page.child(attachments::task_text(
                            "deleted-task-purpose",
                            &task.purpose,
                            &task_files::ticket_dir(task.id),
                            &task.files,
                            cx,
                        ))
                    })
                    .children(self.render_attachments(task, cx))
                    .child(self.render_activity(task, window, cx)),
            )
            .into_any_element()
    }

    /// A task as a row that opens it, led by its status.
    pub(super) fn task_row(task: &Task, prefix: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let (glyph, color) = status_icon(task.status, cx);
        let other = task.id;
        property_row(icon(glyph, IconSize::Md).text_color(color), cx)
            .id(SharedString::from(format!("{prefix}-{other}")))
            .role(gpui::Role::Link)
            .aria_label(SharedString::from(format!("{} {}", task.key(), task.title)))
            .hover_card(Link::Ticket(other))
            .cursor_pointer()
            .hover(|style| style.bg(theme.secondary))
            .on_click(cx.listener(move |this, _, window, cx| this.open_page(trail::ticket(other), window, cx)))
            .child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).child(SharedString::from(task.key())))
            .child(div().flex_1().min_w_0().truncate().child(SharedString::from(task.title.clone())))
            .child(Self::assignee_avatar(&task.assignee, IconSize::Md, cx))
            .into_any_element()
    }

    /// Who did something, as a mark: your avatar, the agent's logo, a bot or the app.
    pub(super) fn actor_avatar(&self, actor: &Actor, size: IconSize, cx: &App) -> AnyElement {
        let theme = cx.theme();
        match actor {
            Actor::Agent { thread } => self.workspace.thread(&thread.repo, &thread.id).map_or_else(
                || icon(IconName::Bot, size).text_color(theme.muted_foreground).into_any_element(),
                |meta| {
                    let (mark, _) = self.thread_face(&thread.id, meta.agent, meta.model.as_deref(), cx);
                    mark.size(size.px()).into_any_element()
                },
            ),
            Actor::App => app_mark().size(size.px()).text_color(theme.muted_foreground).into_any_element(),
            Actor::Operator | Actor::Bot { .. } | Actor::Person { .. } => {
                crate::ui::avatar::actor_mark(actor, size, cx)
            }
            Actor::Host { host } => {
                host_icon(*host).size(size.px()).text_color(theme.muted_foreground).into_any_element()
            }
        }
    }

    /// Who did something, their face and name, with a person's card on hover.
    pub(super) fn actor_named(&self, id: String, by: &Actor, weight: FontWeight, cx: &App) -> AnyElement {
        let mark = match by.party() {
            Some(party) => crate::ui::avatar::face_on_card(&party, IconSize::Md, cx),
            None => self.actor_avatar(by, IconSize::Md, cx),
        };
        let name = SharedString::from(self.actor_name(by));
        let named = h_flex()
            .flex_none()
            .gap(space::S)
            .child(mark)
            .child(div().flex_none().font_weight(weight).text_color(cx.theme().foreground).child(name));
        with_actors_card(SharedString::from(id), by, named)
    }

    /// Who did something, in words.
    pub(super) fn actor_name(&self, actor: &Actor) -> String {
        match actor {
            Actor::Operator => self.party_name(&ar_tasks::Party::operator()),
            Actor::Bot { id } => self.bot_name(id),
            Actor::Agent { thread } => self
                .workspace
                .thread(&thread.repo, &thread.id)
                .map_or_else(|| "The agent".to_owned(), |meta| meta.agent.name().to_owned()),
            Actor::App => "Agent Hub".into(),
            Actor::Person { id } => self.party_name(&ar_tasks::Party::Person { id: id.clone() }),
            Actor::Host { host } => host.label().into(),
        }
    }

    /// The task's history in words and its comments, oldest first, then the comment box.
    fn render_activity(&self, task: &Task, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let history = self.tasks.history_rows(task.id);
        let id = task.id;
        let page = self.page(id);
        let keep = page.map_or_default(|page| page.keep.clone());
        let tasks = self.tasks.tasks();
        let reviews: Vec<&PullRequest> =
            tasks.earlier_reviews_of(id).into_iter().rev().chain(tasks.review_of(id)).collect();
        let entries: Vec<AnyElement> = ticket_activity::lines(task, &history, &reviews)
            .into_iter()
            .map(|line| {
                let anchor = match &line {
                    Line::Entry(row) | Line::Started { start: row, .. } => comment_anchor(row.n),
                    Line::Outcome { entry, .. } => {
                        entry.map_or_else(|| "outcome".to_owned(), |row| comment_anchor(row.n))
                    }
                    Line::PullRequest { review, .. } => format!("review:{}", review.id),
                };
                keep.anchor(anchor, self.render_line(task, line, cx)).into_any_element()
            })
            .collect();
        let (comment, blocking) = page.map_or((None, false), |page| (page.comment.clone(), page.blocking));
        let editor = Editor::Comment(id);
        let private = super::board::comment_is_private(task);
        let read_only = self.hosted_edit_reason(task, cx).filter(|_| !private);
        let host = task.remote.as_ref().map(|remote| remote.host);
        v_flex()
            .gap_3()
            .text(Text::Sm, cx)
            .child(section_heading("Activity".into(), cx))
            .child(v_flex().gap_3().children(entries))
            .children(comment.map(|comment| {
                let focused = comment.focus_handle(cx).is_focused(window);
                let state = if blocking { BoxState::Blocks } else { BoxState::Ready { focused } };
                let empty = comment.read(cx).value().trim().is_empty();
                let comment_box =
                    task_files::takes_files(message_box("comment-box", state, cx), editor, cx.weak_entity());
                Self::takes_picker_keys(id, comment_box, cx)
                    .mt(space::S)
                    .when(blocking, |this| {
                        this.child(
                            h_flex()
                                .gap_1p5()
                                .text(Text::Sm, cx)
                                .text_color(theme.danger)
                                .child(icon(IconName::CircleSlash, IconSize::Sm))
                                .child(div().flex_1().child("Block: ask whom it waits on"))
                                .child(
                                    Button::new("cancel-blocking")
                                        .icon(icon(IconName::X, IconSize::Sm))
                                        .ghost()
                                        .small()
                                        .tooltip("Don't block")
                                        .on_click(cx.listener(move |this, _, _, cx| this.cancel_blocking(id, cx))),
                                ),
                        )
                    })
                    .child(message_text(task_files::textarea(&comment).disabled(read_only.is_some())))
                    .children(self.render_mention_picker(id, PickerBox::Comment, cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(task_files::attach_button(editor, "comment-attach", cx.weak_entity()))
                            .children(host.map(|host| {
                                let view = cx.weak_entity();
                                choice(
                                    "comment-privacy".into(),
                                    "Comment",
                                    host,
                                    private,
                                    false,
                                    move |private, _, cx| {
                                        super::board::keep_comment_private(id, private);
                                        let _ = view.update(cx, |_, cx| cx.notify());
                                    },
                                )
                            }))
                            .child(div().flex_1())
                            .child(if blocking {
                                Button::new("send-comment")
                                    .disabled(read_only.is_some())
                                    .icon(icon(IconName::CircleSlash, IconSize::Sm))
                                    .label("Block")
                                    .danger()
                                    .tooltip(format!("Block ({})", send_keys()))
                                    .accessibility_label("Block")
                                    .on_click(cx.listener(move |this, _, window, cx| this.add_comment(id, window, cx)))
                            } else {
                                send_button("send-comment", "Comment", send_keys())
                                    .disabled(empty || read_only.is_some())
                                    .when_some(read_only.clone(), Button::tooltip)
                                    .on_click(cx.listener(move |this, _, window, cx| this.add_comment(id, window, cx)))
                            }),
                    )
            }))
            .into_any_element()
    }

    fn render_line(&self, task: &Task, line: Line<'_>, cx: &mut Context<Self>) -> AnyElement {
        match line {
            Line::Entry(row) => self.render_entry(task, row, cx),
            Line::Started { by, start, entries } => self.render_started(task.id, by, start, entries, cx),
            Line::Outcome { text, entry } => self.render_outcome(task, text, entry, cx),
            Line::PullRequest { review, by, at, how, moved } => {
                let moved = moved.map(|row| format!("and {}", self.describe_change(&row.entry.change, cx)));
                self.render_pull_request(review, (by, at), how, moved, cx)
            }
        }
    }

    /// The row of a line of the activity: who, what they did, and when.
    fn activity_row(&self, id: &str, by: &Actor, at: i64, did: impl IntoElement, cx: &App) -> gpui::Div {
        h_flex()
            .gap(space::S)
            .text_color(cx.theme().muted_foreground)
            .child(self.actor_named(format!("{id}-by"), by, FontWeight::NORMAL, cx))
            .child(did)
            .child(h_flex().flex_none().gap(space::XS).text(Text::Xs, cx).child("·").child(moment(id, at, cx)))
    }

    /// That work started, which opens onto all that starting it wrote.
    fn render_started(
        &self,
        ticket: TaskId,
        by: &Actor,
        start: &HistoryEntry,
        entries: &[HistoryEntry],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let n = start.n;
        let shown = self.page(ticket).is_some_and(|page| page.shown_starts.contains(&n));
        let name = SharedString::from(format!("{} started it", self.actor_name(by)));
        let caret = icon(if shown { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm);
        let row = self
            .activity_row(&format!("start-{n}"), by, start.entry.at, "started it", cx)
            .id(SharedString::from(format!("task-start-{n}")))
            .role(gpui::Role::Button)
            .aria_label(name)
            .aria_expanded(shown)
            .tab_index(0)
            .rounded(theme.radius)
            .cursor_pointer()
            .hover(|style| style.text_color(theme.foreground))
            .focus_visible(|style| style.text_color(theme.foreground))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(page) = this.page_mut(ticket)
                    && !page.shown_starts.remove(&n)
                {
                    page.shown_starts.insert(n);
                }
                cx.notify();
            }))
            .child(caret.flex_none());
        let entries = entries.iter().filter(|_| shown).map(|entry| self.change_row(entry, cx));
        v_flex()
            .gap(space::S)
            .child(h_flex().child(row))
            .when(shown, |this| {
                // Under the words, past the face.
                this.child(v_flex().pl(space::XL).gap(space::S).children(entries))
            })
            .into_any_element()
    }

    /// What the work ended with, as a comment of whoever recorded it; at the end, without a name or a
    /// time, when nothing says.
    fn render_outcome(&self, task: &Task, text: &str, entry: Option<&HistoryEntry>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let header = h_flex().id("outcome-header").role(gpui::Role::Label).gap(space::S);
        let header = match entry {
            Some(row) => {
                let by = &row.entry.actor;
                let name = self.actor_name(by);
                header
                    .aria_value(SharedString::from(format!("Outcome recorded by {name}")))
                    .child(self.actor_named("outcome-by".into(), by, FontWeight::SEMIBOLD, cx))
                    .child(div().text_color(theme.muted_foreground).child("recorded the outcome"))
                    .child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).child(moment(
                        "outcome",
                        row.entry.at,
                        cx,
                    )))
            }
            None => header
                .aria_value("Outcome")
                .child(icon(IconName::CircleCheck, IconSize::Md).text_color(theme.muted_foreground))
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Outcome")),
        };
        let body = attachments::task_text("task-outcome", text, &task_files::ticket_dir(task.id), &task.files, cx);
        comment_card(cx).child(header).child(body).into_any_element()
    }

    /// That `review` was opened, or linked, with what that did to the ticket; its title opens it.
    fn render_pull_request(
        &self,
        review: &PullRequest,
        (by, at): (&Actor, i64),
        how: ticket_activity::How,
        moved: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = review.id;
        let (glyph, color) = crate::ui::pull_request::state_icon(review, cx);
        let (verb, foreground) = (how.verb(), cx.theme().foreground);
        let link = h_flex()
            .id(SharedString::from(format!("activity-review-{id}")))
            .role(gpui::Role::Link)
            .aria_label(SharedString::from(format!("{verb} {}: {}", review.key(), review.title)))
            .hover_card(Link::Review(id.into()))
            .min_w_0()
            .gap(space::XS)
            .text_color(foreground)
            .cursor_pointer()
            .hover(gpui::Styled::underline)
            .on_click(cx.listener(move |this, _, window, cx| this.open_page(trail::pull_request(id), window, cx)))
            .child(icon(glyph, IconSize::Sm).flex_none().text_color(color))
            .child(div().min_w_0().truncate().child(SharedString::from(review.title.clone())));
        let did = h_flex()
            .min_w_0()
            .gap(space::XS)
            .child(div().flex_none().child(verb))
            .child(link)
            .children(moved.map(|moved| div().flex_none().child(moved)));
        self.activity_row(&format!("review-{id}"), by, at, did, cx).into_any_element()
    }

    /// An entry in words.
    fn change_row(&self, row: &HistoryEntry, cx: &App) -> AnyElement {
        let index = usize::try_from(row.n).unwrap_or_default();
        let did = self.linked_ids(index, self.describe_change(&row.entry.change, cx), cx);
        let did = div().min_w_0().truncate().child(did);
        self.activity_row(&format!("entry-{}", row.n), &row.entry.actor, row.entry.at, did, cx).into_any_element()
    }

    fn render_entry(&self, task: &Task, row: &HistoryEntry, cx: &mut Context<Self>) -> AnyElement {
        let entry = &row.entry;
        let theme = cx.theme();
        match &entry.change {
            Change::Comment { text, for_operator, remote, private } => {
                let (id, n) = (task.id, row.n);
                let for_you = *for_operator && remote.is_some();
                let private = *private && task.remote.is_some();
                let editing = self.page(id).and_then(|page| page.comment_edit.as_ref()).filter(|(of, _)| *of == n);
                let editable = can_edit_comment(task, entry) && self.hosted_edit_reason(task, cx).is_none();
                let body = if let Some((_, input)) = editing {
                    v_flex()
                        .gap_2()
                        .child(task_files::textarea(input))
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(Button::new("cancel-comment-edit").label("Cancel").small().ghost().on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        if let Some(page) = this.page_mut(id) {
                                            page.comment_edit = None;
                                        }
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    Button::new("save-comment-edit")
                                        .label("Save comment")
                                        .small()
                                        .primary()
                                        .on_click(cx.listener(move |this, _, _, cx| this.save_linear_comment(id, cx))),
                                ),
                        )
                        .into_any_element()
                } else {
                    attachments::task_text(
                        &format!("task-comment-{n}"),
                        text,
                        &task_files::ticket_dir(task.id),
                        &task.files,
                        cx,
                    )
                    .into_any_element()
                };
                let by = self.actor_named(format!("comment-{n}-by"), &entry.actor, FontWeight::SEMIBOLD, cx);
                let when = format!("comment-{n}");
                comment_card(cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(by)
                            .child(
                                h_flex()
                                    .flex_none()
                                    .gap(space::XS)
                                    .text(Text::Xs, cx)
                                    .text_color(theme.muted_foreground)
                                    .child(moment(&when, entry.at, cx))
                                    .when(private, |time| time.child("·").child(private_mark(&when, cx))),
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
                            }),
                    )
                    .child(body)
                    .into_any_element()
            }
            _ => self.change_row(row, cx),
        }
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

    /// A change's `text` with the tickets and reviews it names made links to them.
    fn linked_ids(&self, index: usize, text: String, cx: &App) -> gpui::InteractiveText {
        let links = history_links(&text, self.tasks.tasks(), &crate::tasks::hosted_keys(cx));
        hover_card::linked_text(("task-history", index), text, links, cx)
    }

    /// A ticket as history keeps it (`t42`, `h42`), as it shows: its key on its host if it's hosted.
    fn shown_key(&self, kept: &str) -> String {
        kept.parse::<TaskId>().map_or_else(|_| kept.to_owned(), |id| self.tasks.tasks().key_of(id))
    }

    /// What a history entry did, in words, naming who it was assigned to.
    fn describe_change(&self, change: &Change, cx: &App) -> String {
        use ar_tasks::history::Cause;
        match change {
            Change::Status { to: Status::Blocked, cause: Some(Cause::WaitingOn { parties }), .. } => {
                return format!(
                    "blocked it: waiting on {}",
                    super::mentions::names(parties, |party| self.party_name(party))
                );
            }
            Change::Status { to, cause: Some(Cause::Responded { .. }), .. } => {
                return format!("responded; back to {}", to.label());
            }
            _ => {}
        }
        if let Change::Set { field: ar_tasks::history::Field::Agent, to, .. } = change
            && let Ok(spec) = serde_json::from_value::<ar_tasks::AgentSpec>(to.clone())
        {
            return format!("set the model to {}", self.agent_spec_name(&spec, cx));
        }
        if let Change::Set { field: ar_tasks::history::Field::Assignee, to, .. } = change
            && let Ok(assignee) = serde_json::from_value::<Assignee>(to.clone())
        {
            return match assignee {
                Assignee::Unassigned => "removed the assignee".into(),
                Assignee::Person { .. } if assignee.is_operator() => "assigned it to you".into(),
                assignee => format!("assigned it to {}", self.assignee_name(&assignee)),
            };
        }
        if let Change::Watching { watch, party: Some(party) } = change {
            let name = if party.is_operator() { "you".to_owned() } else { self.party_name(party) };
            return if *watch { format!("added {name} as a watcher") } else { format!("removed {name} as a watcher") };
        }
        if let Change::Set { field: ar_tasks::history::Field::Project, to, .. } = change {
            return match to.as_str().and_then(|key| key.parse::<ar_tasks::ProjectId>().ok()) {
                Some(id) => {
                    let name = self.tasks.project(id).map_or_else(|| id.to_string(), |project| project.name.clone());
                    format!("put it in project {name}")
                }
                None => "took it out of its project".into(),
            };
        }
        if let Change::Set { field: ar_tasks::history::Field::Milestone, to, .. } = change {
            return match to.as_str().and_then(|key| key.parse::<ar_tasks::MilestoneId>().ok()) {
                Some(id) => {
                    let name = self.tasks.milestone(id).map_or_else(|| id.to_string(), |found| found.name.clone());
                    format!("put it in milestone {name}")
                }
                None => "took it out of its milestone".into(),
            };
        }
        if let Change::Set { field: ar_tasks::history::Field::Labels, from, to } = change {
            return ar_tasks::labels::changed(self.tasks.tasks().labels(), from, to);
        }
        describe_with(change, &|kept| self.shown_key(kept))
    }
}

impl WorkspaceView {
    /// A test hook for screenshots (debug builds): `AR_TEST_TASK_PAGE=page`
    /// opens a task's page with subtasks, blockers and comments; `assignee`
    /// opens its assignee picker too; `new` opens the new task dialog.
    #[cfg(debug_assertions)]
    pub(super) fn test_task_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(scene) = std::env::var("AR_TEST_TASK_PAGE") else { return };
        let repo = self.workspace.active().map(std::path::Path::to_path_buf);
        let agent = ar_agents::AgentKind::Hub;
        let mut make = |this: &mut Self, title: &str, purpose: &str, assignee: Assignee, worker, parent| {
            let new = NewTask {
                title: title.into(),
                purpose: purpose.into(),
                repo: repo.clone(),
                assignee,
                agent: worker,
                parent,
                ready: true,
                ..NewTask::default()
            };
            this.task_op(Op::Create(new), cx).and_then(|applied| applied.created)
        };
        let Some(schema) = make(self, "Agree on the export schema", "", Assignee::operator(), None, None) else {
            return;
        };
        let Some(id) = make(
            self,
            "Export the board as CSV",
            "Teams paste the board into spreadsheets by hand. Add **Export** to the board's menu that writes \
             the tasks shown, with their status, assignee and repo, as CSV.\n\n- One row per task, \
             subtasks after their parent\n- Dates in ISO 8601\n\nDone when the file opens in a spreadsheet \
             with the same tasks as the board.",
            Assignee::operator(),
            Some(ar_tasks::AgentSpec { kind: agent, model: None, effort: Some("high".into()) }),
            None,
        ) else {
            return;
        };
        make(
            self,
            "Write the CSV writer",
            "",
            Assignee::operator(),
            Some(ar_tasks::AgentSpec { kind: agent, model: None, effort: None }),
            Some(id),
        );
        make(self, "Add Export to the board's menu", "", Assignee::operator(), None, Some(id));
        let docs = make(self, "Document the export", "", Assignee::Unassigned, None, None);
        self.task_op(Op::Block { id, by: schema }, cx);
        if let Some(docs) = docs {
            self.task_op(Op::Block { id: docs, by: id }, cx);
        }
        let edit = Edit { priority: Some(ar_tasks::Priority::High), ..Edit::default() };
        self.task_op(Op::Edit { id, edit }, cx);
        self.task_op(Op::Comment { id, text: "Keep the columns in the board's order.".into() }, cx);
        self.show_ticket_board(cx);
        if scene == "new" {
            self.open_new_task(None, window, cx);
            if let Some(form) = &mut self.board.new_task {
                form.title.update(cx, |input, cx| input.set_value("Import tasks from a CSV file", window, cx));
                form.props.assignee = Assignee::operator();
            }
            return;
        }
        self.open_fresh(trail::ticket(id), window, cx);
        if scene == "assignee" {
            let timer = cx.background_executor().timer(std::time::Duration::from_millis(500));
            cx.spawn_in(window, async move |this, cx| {
                timer.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.open_picker(Field::Assignee, Target::Task(id), window, cx);
                });
            })
            .detach();
        }
    }
}

/// Whether a subtask can be added here: on any ticket but one hosted elsewhere than Linear (a local
/// subtask of a Linear ticket stays here, under it).
fn subtasks_allowed(task: &Task) -> bool {
    task.remote.as_ref().is_none_or(|remote| remote.host == ar_tasks::Host::Linear)
}

pub(super) fn section_heading(title: String, cx: &App) -> impl IntoElement + use<> {
    div()
        .pb(space::XS)
        .typeset(Type::ProseSection, cx)
        .text_color(cx.theme().foreground)
        .child(SharedString::from(title))
}

/// A part of the page's text column, all of them on one left edge. Rows in it reach past that edge on
/// both sides, for their fill under the pointer.
fn page_part(cx: &App) -> gpui::Div {
    v_flex().w_full().max_w(px(TEXT_WIDTH)).mx_auto().px(space::XL).gap(space::XL).typeset(Type::Prose, cx)
}

/// A comment's frame in the activity.
fn comment_card(cx: &App) -> gpui::Div {
    let theme = cx.theme();
    v_flex()
        .gap(space::S)
        .p(space::M)
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary.opacity(0.55))
}

/// How long ago `at` was, with the day and time on hover.
pub(super) fn moment(id: &str, at: i64, cx: &App) -> impl IntoElement + use<> {
    let exact = jiff::Timestamp::from_second(at)
        .map_or_default(|at| at.to_zoned_datetime(TimeZone::system()).strftime("%b %-d, %Y, %H:%M").to_string());
    let exact = SharedString::from(exact);
    div()
        .id(SharedString::from(format!("moment-{id}")))
        .flex_none()
        .line_height(Text::Xs.line(cx))
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(exact.clone()).build(window, cx))
        .child(relative_time(now(), at))
}

/// What a history entry did, in words.
#[cfg(test)]
pub fn describe(change: &Change) -> String {
    describe_with(change, &shown_id)
}

/// What a history entry did, in words, with each ticket it names (as history keeps it) shown by `shown`.
fn describe_with(change: &Change, shown: &dyn Fn(&str) -> String) -> String {
    use ar_tasks::history::Field;
    use serde_json::Value;
    match change {
        Change::Created => "created the ticket".into(),
        Change::Deleted => "deleted it".into(),
        Change::Restored => "restored it".into(),
        Change::Accepted => "accepted it to Backlog".into(),
        Change::Set { field, from, to } => match (field, to) {
            (Field::Title, Value::String(title)) if title.len() < 60 => format!("renamed it to {title}"),
            (Field::Title, _) => "renamed it".into(),
            (Field::Purpose, _) => "changed the description".into(),
            (Field::Repo, Value::String(repo)) => {
                format!("moved it to {}", path_name(std::path::Path::new(repo)))
            }
            (Field::Repo, _) => "removed the repo".into(),
            (Field::Project, Value::String(project)) => format!("put it in project {}", shown_project(project)),
            (Field::Project, _) => "took it out of its project".into(),
            (Field::Milestone, Value::String(milestone)) => format!(
                "put it in milestone {}",
                milestone.parse::<ar_tasks::MilestoneId>().map_or_else(|_| milestone.clone(), |id| id.to_string())
            ),
            (Field::Milestone, _) => "took it out of its milestone".into(),
            (Field::Estimate, Value::Number(estimate)) => format!("set the estimate to {estimate}"),
            (Field::Estimate, _) => "cleared the estimate".into(),
            // Named where the labels are known ([`WorkspaceView::describe_change`]).
            (Field::Labels, _) => "changed the labels".into(),
            (Field::Priority, Value::String(priority)) => format!("set the priority to {priority}"),
            (Field::Priority, _) => "changed the priority".into(),
            (Field::Parent, Value::String(parent)) => format!("made it a subtask of {}", shown(parent)),
            (Field::Parent, _) => "made it a ticket of its own".into(),
            (Field::BlockedBy, _) => {
                let ids = |value: &Value| -> Vec<String> {
                    value.as_array().map_or_default(|ids| ids.iter().filter_map(Value::as_str).map(shown).collect())
                };
                let (before, after) = (ids(from), ids(to));
                let added: Vec<_> = after.iter().filter(|id| !before.contains(id)).cloned().collect();
                let removed: Vec<_> = before.iter().filter(|id| !after.contains(id)).cloned().collect();
                match (added.is_empty(), removed.is_empty()) {
                    (false, true) => format!("marked it blocked by {}", added.join(", ")),
                    (true, false) => format!("removed the blocker {}", removed.join(", ")),
                    _ => "changed its blockers".into(),
                }
            }
            (Field::Documents, _) => "changed the linked documents".into(),
            (Field::Agent, Value::Null) => "set the model to the default".into(),
            (Field::Agent, _) => "changed the model".into(),
            // Older tickets could name their planner.
            (Field::Planner, _) => "changed the planner".into(),
            (Field::Review, _) => "changed who it goes to when finished".into(),
            (Field::StartWhenUnblocked, _) => "changed when it starts".into(),
            (Field::Outcome, Value::Null) => "removed the outcome".into(),
            (Field::Outcome, _) => "recorded the outcome".into(),
            (Field::BlockedReason, _) => "said why it's blocked".into(),
            (Field::AnyAgent, Value::Bool(true)) => "left the agent to Agent Hub".into(),
            (Field::AnyAgent, _) => "stopped leaving the agent to Agent Hub".into(),
            (Field::Strongest, Value::Bool(true)) => "set it to run the strongest model".into(),
            (Field::Strongest, _) => "stopped running the strongest model".into(),
            (Field::Assignee, Value::Object(map)) => match map.get("type").and_then(Value::as_str) {
                Some("operator") => "assigned it to you".into(),
                Some("person") if map.get("id").and_then(Value::as_str) == Some(ar_tasks::OPERATOR) => {
                    "assigned it to you".into()
                }
                Some("person") => {
                    format!("assigned it to {}", map.get("id").and_then(Value::as_str).unwrap_or("someone"))
                }
                Some("agent") => {
                    format!("assigned it to {}", map.get("kind").and_then(Value::as_str).unwrap_or("an agent"))
                }
                Some("bot") => format!("assigned it to {}", map.get("id").and_then(Value::as_str).unwrap_or("a bot")),
                _ => "removed the assignee".into(),
            },
            (Field::Assignee, _) => "changed the assignee".into(),
            (Field::Delegate, Value::Object(map)) => {
                format!("delegated it to {}", map.get("id").and_then(Value::as_str).unwrap_or("a bot"))
            }
            (Field::Delegate, _) => "took back the delegation".into(),
        },
        Change::Status { to, .. } => format!("moved it to {}", to.label()),
        Change::LegacyBlocked { .. } => "marked it blocked".into(),
        Change::Comment { .. } => "commented".into(),
        Change::Watching { watch: true, party: None } => "started watching it".into(),
        Change::Watching { watch: false, party: None } => "stopped watching it".into(),
        Change::Watching { watch: true, party: Some(_) } => "added a watcher".into(),
        Change::Watching { watch: false, party: Some(_) } => "removed a watcher".into(),
        Change::Linked { executing: true, .. } => "gave it a chat".into(),
        Change::Linked { .. } => "attached a chat".into(),
        Change::Unlinked { .. } => "detached a chat".into(),
        Change::Started { .. } => "started it".into(),
        Change::FileAdded { name, .. } => format!("attached {name}"),
        Change::FileRemoved { name, .. } => format!("removed the attachment {name}"),
        Change::Continued { with, reason: Some(reason) } => format!("continued with {with}: {reason}"),
        Change::Continued { with, reason: None } => format!("continued with {with}"),
        Change::Plan { version, event } => {
            use ar_tasks::history::PlanEvent;
            match event {
                PlanEvent::Proposed => format!("proposed version {version} of the plan"),
                PlanEvent::Written => format!("wrote version {version} of the plan"),
                PlanEvent::Approved => format!("approved version {version} of the plan"),
                PlanEvent::Rejected { note: Some(note) } => format!("sent back version {version} of the plan: {note}"),
                PlanEvent::Rejected { note: None } => format!("sent back version {version} of the plan"),
            }
        }
    }
}

/// A project's key as stored (`p3`) as it's shown (`P-3`).
fn shown_project(kept: &str) -> String {
    kept.parse::<ar_tasks::ProjectId>().map_or_else(|_| kept.to_owned(), |id| id.to_string())
}

/// A ticket's id as history keeps it (`t42`), as it's shown: `AH-42`.
#[cfg(test)]
fn shown_id(kept: &str) -> String {
    kept.parse::<TaskId>().map_or_else(|_| kept.to_owned(), |id| id.to_string())
}

/// The tickets and reviews `text` names by a key, here or on their host, that are among `tasks`
/// (a review also by the id it had when it was a task).
fn history_links(text: &str, tasks: &Tasks, keys: &HostedKeys) -> Vec<(Range<usize>, Link)> {
    let known = |target| match target {
        Link::Ticket(id) if tasks.get(id).is_some() => Some(Link::Ticket(id)),
        Link::Ticket(id) => Some(Link::Review(tasks.review_named(PullRequestRef::Task(id))?.id.into())),
        Link::Review(name) => Some(Link::Review(tasks.review_named(name)?.id.into())),
        _ => None,
    };
    let found = crate::ui::chat::find_references(text, keys);
    found.into_iter().filter_map(|(range, target)| Some((range, known(target)?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_links_the_tickets_there_are_by_their_key_here_or_on_their_host() {
        let task = |id: &str, remote: serde_json::Value| -> Task {
            serde_json::from_value(serde_json::json!({
                "id": id, "title": "Ticket", "created_by": {"type": "app"}, "created": 1, "updated": 1,
                "remote": remote,
            }))
            .unwrap()
        };
        let hosted = serde_json::json!({"host": "linear", "connection": "work", "key": "WW-9514"});
        let tasks = Tasks::new([task("t1", serde_json::Value::Null), task("h1", hosted)], 2);
        let text = "marked it blocked by AH-1, WW-9514, WW-1, AH-9";
        let links = history_links(text, &tasks, &HostedKeys::from_tasks(&tasks));
        let links: Vec<_> = links.into_iter().map(|(range, target)| (&text[range], target)).collect();
        assert_eq!(links, [("AH-1", Link::Ticket(TaskId(1))), ("WW-9514", Link::Ticket(TaskId::hosted(1)))]);
    }

    #[test]
    fn history_reads_as_words() {
        assert_eq!(
            describe(&Change::Status { from: Status::ToDo, to: Status::InDevelopment, cause: None }),
            "moved it to In development"
        );
        let assigned = Change::Set {
            field: ar_tasks::history::Field::Assignee,
            from: serde_json::Value::Null,
            to: serde_json::json!({"type": "agent", "kind": "claude"}),
        };
        assert_eq!(describe(&assigned), "assigned it to claude");
        let blocked = Change::Set {
            field: ar_tasks::history::Field::BlockedBy,
            from: serde_json::json!([]),
            to: serde_json::json!(["t1"]),
        };
        assert_eq!(describe(&blocked), "marked it blocked by AH-1");
        assert_eq!(describe(&Change::Created), "created the ticket");
    }
}
