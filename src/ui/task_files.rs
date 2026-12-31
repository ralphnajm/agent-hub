//! A ticket's files at work: what's pasted, dropped or picked into the new
//! task dialog, a ticket's description or its comment box waits in the
//! text's draft until the text is saved, then is kept with the ticket; and
//! the ticket page's Attachments section, which lists them all.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, ElementId, Entity, ExternalPaths, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _, WeakEntity,
    Window, div, img, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Paste, Textarea, TextareaState};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::attachments::{self, Clipped, Pasted};
use super::outcomes::{Outcome, say};
use super::workspace::WorkspaceView;
use crate::clock::now;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text, space};
use ar_store::threads::relative_time;
use ar_tasks::files::{self, Staged};
use ar_tasks::hosted::files::refusal;
use ar_tasks::{Actor, Edit, FileStore, Host, Op, ProjectId, Task, TaskFile, TaskId};

/// A text of a ticket being written, which files go into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Editor {
    /// The new task dialog's description.
    NewTask,
    /// Ticket `id`'s description, being edited.
    Purpose(TaskId),
    /// Ticket `id`'s comment box.
    Comment(TaskId),
    /// The box of ticket `id` for a reply to a comment, by that comment's number in its history.
    Reply(TaskId, u64),
    /// The box an update of project `id` is written in.
    ProjectUpdate(ProjectId),
}

impl Editor {
    /// The draft its files wait in until its text is saved.
    pub fn draft(self) -> String {
        match self {
            Self::NewTask => "new".into(),
            Self::Purpose(id) => format!("{}-description", id.key()),
            Self::Comment(id) => format!("{}-comment", id.key()),
            Self::Reply(id, to) => files::reply_draft(id, to),
            Self::ProjectUpdate(id) => format!("{}-update", id.key()),
        }
    }

    /// Where the files its text embeds are: its draft's folder, then its ticket's.
    pub fn dirs(self, store: &FileStore) -> Vec<PathBuf> {
        let mut dirs = vec![store.draft_dir(&self.draft())];
        match self {
            Self::Purpose(id) | Self::Comment(id) | Self::Reply(id, _) => dirs.push(store.task_dir(id)),
            Self::ProjectUpdate(id) => dirs.push(store.project_dir(id)),
            Self::NewTask => {}
        }
        dirs
    }

    /// The files waiting in its draft that `text` embeds, as the operator's.
    pub fn staged(self, store: &FileStore, text: &str) -> Vec<TaskFile> {
        store.staged(&self.draft(), text, &Actor::Operator, now())
    }

    /// Moves `files` to ticket `id` once its text is saved there, and drops
    /// the rest of the draft's.
    pub fn adopt(self, store: &FileStore, id: TaskId, files: &[TaskFile]) {
        if let Err(err) = store.adopt(&self.draft(), id, files) {
            tracing::error!("Could not keep the files of {id}: {err}");
        }
    }

    /// Drops what waits in its draft, when its text is thrown away.
    pub fn discard(self, store: &FileStore) {
        if let Err(err) = store.discard(&self.draft()) {
            tracing::warn!("Could not drop the files of a draft: {err}");
        }
    }
}

/// The text box of `input`, its files as chips that open them.
pub fn textarea(input: &Entity<TextareaState>) -> Textarea {
    Textarea::new(input)
        .token(|token, window, cx| {
            if super::mentions::is_token(token.token().id()) {
                super::mentions::render_token(token, cx).into_any_element()
            } else {
                attachments::render_file_token(token, window, cx).into_any_element()
            }
        })
        .on_token_click(|click, window, cx| attachments::open_file_token(click.token().id(), window, cx))
}

/// A view with text boxes that take files: pasted, dropped or picked.
pub trait TakesFiles: Sized + 'static {
    /// Which of its texts.
    type Text: Copy + 'static;

    /// Adds `clipped` to `text`, at its cursor.
    fn add_files(&mut self, text: Self::Text, clipped: Vec<Clipped>, window: &mut Window, cx: &mut Context<Self>);
}

/// `clipped` without what a host won't take, each said as it's added.
pub fn without_refused(
    clipped: Vec<Clipped>,
    refused: impl Fn(&str, u64) -> Option<String>,
    cx: &mut App,
) -> Vec<Clipped> {
    let mut taken = Vec::new();
    for item in clipped {
        let why = match &item {
            Clipped::Image(image) => refused(&files::pasted_name(image.media_type, now()), image.data.len() as u64),
            Clipped::Path(path) => std::fs::metadata(path)
                .ok()
                .filter(std::fs::Metadata::is_file)
                .and_then(|meta| refused(&path.file_name().unwrap_or_default().to_string_lossy(), meta.len())),
        };
        match why {
            Some(why) => say(Outcome::warning(why), cx),
            None => taken.push(item),
        }
    }
    taken
}

/// Copies each of `clipped` into the draft `draft`, and puts a chip for it
/// into `input` at its cursor.
pub fn stage_into(
    draft: &str,
    input: &Entity<TextareaState>,
    clipped: Vec<Clipped>,
    window: &mut Window,
    cx: &mut App,
) {
    let store = FileStore::app();
    let mut staged: Vec<Staged> = Vec::new();
    for item in clipped {
        let kept = match &item {
            Clipped::Image(image) => {
                store.stage_bytes(draft, &files::pasted_name(image.media_type, now()), &image.data)
            }
            Clipped::Path(path) => store.stage_copy(draft, path),
        };
        match kept {
            Ok(file) => staged.push(file),
            Err(err) => {
                let what = match item {
                    Clipped::Image(..) => "the image".to_owned(),
                    Clipped::Path(path) => path.display().to_string(),
                };
                say(Outcome::error(format!("Could not attach {what}: {err}")), cx);
            }
        }
    }
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        attachments::insert_files(input, &staged, window, cx);
    });
}

/// `element`, taking files pasted into or dropped on `text` of `view`. Other
/// pastes go to the text as they are.
pub fn takes_files<T: TakesFiles, E: gpui::InteractiveElement>(element: E, text: T::Text, view: WeakEntity<T>) -> E {
    let dropped = view.clone();
    element
        .capture_action(move |_: &Paste, window, cx| {
            let clipped = match attachments::clipboard(cx) {
                Pasted::Files(clipped) => clipped,
                Pasted::Text => return,
                Pasted::Nothing => return cx.stop_propagation(),
            };
            cx.stop_propagation();
            let _ = view.update(cx, |this, cx| this.add_files(text, clipped, window, cx));
        })
        .drag_over::<ExternalPaths>(|style, _, _, cx| style.border_color(cx.theme().ring))
        .on_drop(move |paths: &ExternalPaths, window, cx| {
            let clipped = paths.paths().iter().cloned().map(Clipped::Path).collect();
            let _ = dropped.update(cx, |this, cx| this.add_files(text, clipped, window, cx));
        })
}

/// The + button that picks files for `text` of `view`.
pub fn attach_button<T: TakesFiles>(text: T::Text, id: impl Into<ElementId>, view: WeakEntity<T>) -> Button {
    Button::new(id).icon(icon(IconName::Plus, IconSize::Sm)).ghost().small().tooltip("Attach files").on_click(
        move |_, window, cx| {
            let _ = view.update(cx, |_, cx| {
                attachments::pick(window, cx, move |this: &mut T, paths, window, cx| {
                    this.add_files(text, paths.into_iter().map(Clipped::Path).collect(), window, cx);
                });
            });
        },
    )
}

impl TakesFiles for WorkspaceView {
    type Text = Editor;

    /// Each file is copied into the text's draft, with a chip for it.
    fn add_files(&mut self, editor: Editor, clipped: Vec<Clipped>, window: &mut Window, cx: &mut Context<Self>) {
        if let Editor::Purpose(id) = editor
            && self.editor_input(editor).is_none()
        {
            // Picking files took the focus, which saved the description: it opens again for them.
            self.start_editing_purpose(id, window, cx);
        }
        if let Editor::Reply(id, to) = editor {
            // So may an empty reply's box have closed.
            self.open_reply(id, to, window, cx);
        }
        let Some(input) = self.editor_input(editor) else { return };
        let remote = match editor {
            Editor::NewTask => None,
            Editor::Purpose(id) | Editor::Comment(id) | Editor::Reply(id, _) => {
                self.tasks.tasks().get(id).and_then(|task| task.remote.as_ref())
            }
            Editor::ProjectUpdate(id) => self
                .tasks
                .projects()
                .iter()
                .find(|project| project.id == id)
                .and_then(|project| project.remote.as_ref()),
        };
        let linear = remote.is_some_and(|remote| remote.host == Host::Linear);
        let clipped = if linear {
            without_refused(clipped, |name, size| refusal(Host::Linear, "", None, name, size), cx)
        } else {
            clipped
        };
        stage_into(&editor.draft(), &input, clipped, window, cx);
        cx.notify();
    }
}

impl WorkspaceView {
    fn editor_input(&self, editor: Editor) -> Option<Entity<TextareaState>> {
        match editor {
            Editor::NewTask => self.board.new_task.as_ref().map(|form| form.description.clone()),
            Editor::Purpose(id) => self.page(id)?.purpose.clone(),
            Editor::Comment(id) => self.page(id)?.comment.clone(),
            Editor::Reply(id, to) => self.page(id)?.replies.get(&to).cloned(),
            Editor::ProjectUpdate(id) => self.update_input(id),
        }
    }

    /// Keeps the files at `paths` with ticket `id`, listed in its Attachments.
    fn attach_to_ticket(&mut self, id: TaskId, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let store = FileStore::app();
        let mut added = Vec::new();
        for path in paths {
            match store.add(id, &path, &Actor::Operator, now()) {
                Ok(file) => added.push(file),
                Err(err) => say(Outcome::error(format!("Could not attach {}: {err}", path.display())), cx),
            }
        }
        if added.is_empty() {
            cx.notify();
            return;
        }
        if self.task_op(Op::AddFiles { id, files: added.clone(), comment: None }, cx).is_none() {
            for file in added {
                let _ = store.remove(id, &file.id);
            }
        }
        cx.notify();
    }

    /// Takes `file` off ticket `id`: out of its list, out of its description, and off the disk.
    fn remove_attachment(&mut self, id: TaskId, file: &TaskFile, cx: &mut Context<Self>) {
        if self.task_op(Op::RemoveFile { id, file: file.id.clone() }, cx).is_none() {
            return;
        }
        if let Some(task) = self.tasks.tasks().get(id) {
            let purpose = self.tasks.tasks().hosted_files().without(&task.purpose, &file.id);
            if purpose != task.purpose {
                self.task_op(Op::Edit { id, edit: Edit { purpose: Some(purpose), ..Edit::default() } }, cx);
            }
        }
        if let Err(err) = FileStore::app().remove(id, &file.id) {
            tracing::warn!("Could not delete {} of {id}: {err}", file.name);
        }
        cx.notify();
    }

    /// The ticket's files, from its description and comments and added on
    /// their own: each opens on a click, shows in its folder or comes off;
    /// Attach files (or a drop) adds more. None without files: Attach files
    /// sits beside Add subtask then.
    pub(super) fn render_attachments(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        if task.files.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let id = task.id;
        let store = FileStore::app();
        let now = now();
        let gallery = attachments::ticket_images(&store.task_dir(id), &task.files);
        let rows: Vec<AnyElement> = task
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let path = store.path(id, file);
                let mark = if file.is_image() && path.is_file() {
                    img(path.clone())
                        .size(IconSize::Xl.px())
                        .flex_none()
                        .rounded_sm()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element()
                } else {
                    div()
                        .size(IconSize::Xl.px())
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(attachments::file_icon(&path), IconSize::Md).text_color(theme.muted_foreground))
                        .into_any_element()
                };
                let details = format!(
                    "{} · {} · {}",
                    files::size_label(file.size),
                    self.actor_name(&file.added_by),
                    relative_time(now, file.added)
                );
                let open = path.clone();
                let gallery = gallery.clone();
                let reveal = path.clone();
                let removed = file.clone();
                h_flex()
                    .id(("attachment", index))
                    .group("attachment")
                    .gap_2()
                    .mx(-space::S)
                    .px(space::S)
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.secondary))
                    .on_click(move |_, window, cx| super::lightbox::open_attachment(&open, &gallery, window, cx))
                    .child(mark)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(SharedString::from(file.name.clone())))
                            .child(
                                div()
                                    .truncate()
                                    .text(Text::Xs, cx)
                                    .text_color(theme.muted_foreground)
                                    .child(SharedString::from(details)),
                            ),
                    )
                    .child(
                        Button::new(("reveal-attachment", index))
                            .icon(icon(IconName::FolderOpen, IconSize::Sm))
                            .ghost()
                            .small()
                            .tooltip("Show in folder")
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                cx.reveal_path(&reveal);
                            }),
                    )
                    .when(!task.deleted, |row| {
                        row.child(
                            Button::new(("remove-attachment", index))
                                .icon(icon(IconName::Trash, IconSize::Sm))
                                .ghost()
                                .small()
                                .tooltip("Remove")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.remove_attachment(id, &removed, cx);
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let count = task.files.len();
        Some(
            v_flex()
                .id("attachments")
                .gap_1()
                .text(Text::Sm, cx)
                .rounded_md()
                .border_1()
                .border_color(gpui::transparent_black())
                .when(!task.deleted, |section| {
                    section.drag_over::<ExternalPaths>(|style, _, _, cx| style.border_color(cx.theme().ring)).on_drop(
                        cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                            this.attach_to_ticket(id, paths.paths().to_vec(), cx);
                        }),
                    )
                })
                .child(super::task_detail::section_heading(format!("Attachments {count}"), cx))
                .children(rows)
                .when(!task.deleted, |section| {
                    section.child(h_flex().ml(-space::S).child(Self::attach_files_button(id, cx)))
                })
                .into_any_element(),
        )
    }

    /// Attach files: picks files to add to ticket `id`; files dropped on it
    /// are added too.
    pub(super) fn attach_files_button(id: TaskId, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .id("attach-files-target")
            .rounded_md()
            .border_1()
            .border_color(gpui::transparent_black())
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.border_color(cx.theme().ring))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                this.attach_to_ticket(id, paths.paths().to_vec(), cx);
            }))
            .child(
                Button::new("attach-files")
                    .icon(icon(IconName::Paperclip, IconSize::Sm))
                    .label("Attach files")
                    .ghost()
                    .small()
                    .on_click(cx.listener(move |_, _, window, cx| {
                        attachments::pick(window, cx, move |this: &mut Self, paths, _, cx| {
                            this.attach_to_ticket(id, paths, cx);
                        });
                    })),
            )
    }
}

/// Where a ticket's text finds its files: the ticket's folder.
pub fn ticket_dir(id: TaskId) -> PathBuf {
    FileStore::app().task_dir(id)
}
