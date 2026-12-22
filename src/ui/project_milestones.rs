//! The milestones in a project's properties column, each with how much of it is done. A local
//! project's are added, renamed and removed here; a hosted project's are managed on its host.
//!
//! Changed only through [`MilestoneAction`](ar_tasks::MilestoneAction)s; a refusal is a toast.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Escape, Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::notification::Notification;
use gpui_component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use super::task_detail::{property_heading, property_row};
use super::workspace::WorkspaceView;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_tasks::milestones::Op;
use ar_tasks::projects::{Project, ProjectId};
use ar_tasks::{MilestoneId, ProjectMilestone, Status};

/// The name of a milestone being typed.
pub(super) struct MilestoneName {
    /// The one renamed; none for a new one.
    id: Option<MilestoneId>,
    input: Entity<InputState>,
    _events: Subscription,
}

/// How much of `tickets` is done, of those not cancelled, in percent; nothing of none.
fn percent_done(tickets: impl Iterator<Item = Status>) -> usize {
    let (all, done) = tickets
        .filter(|status| *status != Status::Cancelled)
        .fold((0, 0), |(all, done), status| (all + 1, done + usize::from(status == Status::Done)));
    (done * 100).checked_div(all).unwrap_or(0)
}

impl WorkspaceView {
    /// Applies a milestone change; a refusal is a toast. Whether it was made.
    fn milestone_op(&mut self, op: Op, cx: &mut Context<Self>) -> bool {
        match self.tasks.apply_milestone(op) {
            Ok(()) => {
                cx.notify();
                true
            }
            Err(err) => {
                super::notifications::toast(Notification::error(err.to_string()), cx);
                false
            }
        }
    }

    /// Opens the box for a new milestone's name, or for `editing`'s.
    fn name_milestone(&mut self, editing: Option<MilestoneId>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.open_project().map(|project| project.id) else { return };
        let name = editing.and_then(|id| self.tasks.milestone(id)).map_or_default(|found| found.name.clone());
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Milestone name");
            input.set_value(name, window, cx);
            input
        });
        let events = cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, _, cx| {
            let left = matches!(event, InputEvent::Blur);
            if left || matches!(event, InputEvent::PressEnter { .. }) {
                let name = input.read(cx).value().trim().to_owned();
                this.commit_milestone(project, editing, &name, left, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.projects_page.milestone = Some(MilestoneName { id: editing, input, _events: events });
        cx.notify();
    }

    /// Makes or renames the milestone typed. An empty name changes nothing; a refused one stays
    /// in its box, unless the box was `left`.
    fn commit_milestone(
        &mut self,
        project: ProjectId,
        editing: Option<MilestoneId>,
        name: &str,
        left: bool,
        cx: &mut Context<Self>,
    ) {
        let made = name.is_empty()
            || match editing {
                Some(id) => self.milestone_op(Op::Rename { id, name: name.to_owned() }, cx),
                None => self.milestone_op(Op::Create { project, name: name.to_owned(), target: None }, cx),
            };
        if made || left {
            self.projects_page.milestone = None;
        }
        cx.notify();
    }

    fn confirm_milestone_remove(&mut self, id: MilestoneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.tasks.milestone(id).map(|found| found.name.clone()) else { return };
        let tickets = self.tasks.tasks().all().filter(|task| task.milestone == Some(id)).count();
        let detail = SharedString::from(match tickets {
            0 => name.clone(),
            1 => format!("{name} · 1 ticket leaves it"),
            many => format!("{name} · {many} tickets leave it"),
        });
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (view, name) = (view.clone(), name.clone());
            dialog
                .confirm()
                .title("Remove milestone?")
                .icon(icon(IconName::Trash, IconSize::Md))
                .description(detail.clone())
                .ok_text("Remove")
                .on_ok(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.milestone_op(Op::Remove(id), cx) {
                            super::notifications::toast(Notification::success(format!("Removed {name}")), cx);
                        }
                    });
                    true
                })
        });
    }

    /// The box a milestone's name is typed in, in the place of its row.
    fn milestone_input(input: &Entity<InputState>, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .h_8()
            .px_2()
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                cx.stop_propagation();
                this.projects_page.milestone = None;
                cx.notify();
            }))
            .child(Input::new(input).small())
            .into_any_element()
    }

    /// One milestone: its name and how much is done. A local project's is renamed by a click and
    /// has a menu.
    fn milestone_row(&self, milestone: &ProjectMilestone, local: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = milestone.id;
        let done =
            percent_done(self.tasks.tasks().all().filter(|task| task.milestone == Some(id)).map(|task| task.status));
        let view = cx.weak_entity();
        let mark = icon(IconName::Milestone, IconSize::Md).text_color(theme.muted_foreground);
        property_row(mark, cx)
            .id(SharedString::from(format!("milestone-{}", id.key())))
            .role(gpui::Role::ListItem)
            .aria_label(SharedString::from(format!("Milestone {} {done}%", milestone.name)))
            .child(div().flex_1().min_w_0().truncate().child(SharedString::from(milestone.name.clone())))
            .child(
                div()
                    .flex_none()
                    .text(Text::Xs, cx)
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(format!("{done}%"))),
            )
            .when(local, |row| {
                row.cursor_pointer()
                    .hover(|style| style.bg(theme.secondary))
                    .on_click(cx.listener(move |this, _, window, cx| this.name_milestone(Some(id), window, cx)))
                    .child(
                        // Its click is the menu's, not the row's.
                        div().id("milestone-options").on_click(|_, _, cx| cx.stop_propagation()).child(
                            Button::new(SharedString::from(format!("milestone-menu-{}", id.key())))
                                .icon(icon(IconName::Ellipsis, IconSize::Sm))
                                .ghost()
                                .small()
                                .accessibility_label(SharedString::from(format!("Options for {}", milestone.name)))
                                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                                    let (rename, remove) = (view.clone(), view.clone());
                                    menu.item(
                                        PopupMenuItem::new("Rename")
                                            .icon(icon(IconName::Pencil, IconSize::Sm))
                                            .on_click(move |_, window, cx| {
                                                let _ = rename.update(cx, |this, cx| {
                                                    this.name_milestone(Some(id), window, cx);
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("Remove…")
                                            .icon(icon(IconName::Trash, IconSize::Sm))
                                            .on_click(move |_, window, cx| {
                                                // Let the menu dismiss before the dialog opens.
                                                let remove = remove.clone();
                                                window.defer(cx, move |window, cx| {
                                                    let _ = remove.update(cx, |this, cx| {
                                                        this.confirm_milestone_remove(id, window, cx);
                                                    });
                                                });
                                            }),
                                    )
                                }),
                        ),
                    )
            })
            .into_any_element()
    }

    /// The Milestones section of a project's properties.
    pub(super) fn render_milestones(&self, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let local = project.remote.is_none();
        let typing = self.projects_page.milestone.as_ref();
        let rows: Vec<AnyElement> = self
            .tasks
            .milestones(project.id)
            .map(|milestone| match typing {
                Some(typing) if typing.id == Some(milestone.id) => Self::milestone_input(&typing.input, cx),
                _ => self.milestone_row(milestone, local, cx),
            })
            .collect();
        let none = rows.is_empty();
        let new = typing.filter(|typing| typing.id.is_none()).map(|typing| Self::milestone_input(&typing.input, cx));
        v_flex()
            .child(property_heading("Milestones", cx))
            .children(rows)
            .when(!local && none, |section| {
                section.child(div().px_2().text_color(theme.muted_foreground).child("No milestones"))
            })
            .when(local, |section| {
                section.child(new.unwrap_or_else(|| {
                    h_flex()
                        .h_8()
                        .child(
                            Button::new("milestone-add")
                                .icon(icon(IconName::Plus, IconSize::Sm))
                                .label("Add milestone")
                                .ghost()
                                .small()
                                .text_color(theme.muted_foreground)
                                .on_click(cx.listener(|this, _, window, cx| this.name_milestone(None, window, cx))),
                        )
                        .into_any_element()
                }))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_tickets_dont_count_toward_a_milestone() {
        assert_eq!(percent_done([].into_iter()), 0);
        assert_eq!(percent_done([Status::Cancelled].into_iter()), 0);
        assert_eq!(percent_done([Status::Done, Status::ToDo, Status::Cancelled].into_iter()), 50);
        assert_eq!(percent_done([Status::Done, Status::Done, Status::ToDo].into_iter()), 66);
    }
}
