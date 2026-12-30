//! The column beside a ticket, and under its description where the page is one column: its pull
//! request, its properties by name, and its labels, watchers and relations. What isn't set isn't
//! there: Add property has it.

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex};

use super::board::status_icon;
use super::host_mark::host_row;
use super::hover_card::{HoverCardExt as _, Target as Link};
use super::person_card::with_card;
use super::sidebar::path_name;
use super::task_picker::{Field, Target, mark_slot, priority_label, priority_mark};
use super::trail;
use super::workspace::WorkspaceView;
use crate::clock::now;
use crate::ui::avatar::face_on_card;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{fact, fact_name, facts, named, property_list, property_row, property_row_of, property_section};
use crate::ui::sizes::{IconSize, SizeExt as _, Type, space};
use ar_store::threads::relative_time;
use ar_tasks::{Assignee, PullRequest, Task, TaskId, ThreadRef};

impl WorkspaceView {
    /// The column's sections, all on one left edge.
    pub(super) fn render_properties(&mut self, task: &Task, cx: &mut Context<Self>) -> gpui::Div {
        facts(cx)
            .children(self.pull_requests_section(task, cx))
            .child(self.properties_section(task, cx))
            .children(self.labels_section(task, cx))
            .children(self.watchers_section(task, cx))
            .children(self.relations_sections(task, cx))
    }

    /// The ticket's pull request, a line that opens it. Those it had before are folded under it.
    fn pull_requests_section(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tasks = self.tasks.tasks();
        let current = Self::pull_request_row(tasks.review_of(task.id)?, now(), cx);
        let earlier = tasks.earlier_reviews_of(task.id);
        let title = if earlier.is_empty() { "Pull request" } else { "Pull requests" };
        let section = property_section(title, cx).child(current);
        if earlier.is_empty() {
            return Some(section.into_any_element());
        }
        let theme = cx.theme().clone();
        let ticket = task.id;
        let shown = self.page(ticket).is_some_and(|page| page.earlier_reviews);
        let name = SharedString::from(format!("Earlier pull requests · {}", earlier.len()));
        let caret = icon(if shown { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm);
        let fold = property_row(caret, cx)
            .id("earlier-reviews")
            .role(gpui::Role::Button)
            .aria_label(name.clone())
            .aria_expanded(shown)
            .cursor_pointer()
            .text_color(theme.muted_foreground)
            .hover(|style| style.bg(theme.secondary))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(page) = this.page_mut(ticket) {
                    page.earlier_reviews = !shown;
                }
                cx.notify();
            }))
            .child(div().min_w_0().truncate().child(name));
        let earlier: Vec<AnyElement> = if shown {
            earlier.into_iter().map(|review| Self::pull_request_row(review, now(), cx)).collect()
        } else {
            Vec::new()
        };
        Some(section.child(fold).children(earlier).into_any_element())
    }

    /// The ticket's pull request in a line under its title, for a page whose column is hidden.
    pub(super) fn pull_request_line(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let review = self.tasks.tasks().review_of(task.id)?;
        let row = Self::pull_request_row(review, now(), cx);
        Some(div().mx(-space::S).typeset(Type::Body, cx).child(row).into_any_element())
    }

    /// A pull request as a line that opens it: its state in its icon, its title, and when something
    /// last happened to it. The rest, and the whole title, is in its hover card.
    fn pull_request_row(review: &PullRequest, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = review.id;
        let (glyph, color) = crate::ui::pull_request::state_icon(review, cx);
        let state = crate::ui::pull_request::state_words(review);
        let facts = crate::ui::pull_request::facts(review, now);
        let updated = review.request.last_activity().unwrap_or(review.created);
        let mark = div()
            .id(SharedString::from(format!("review-state-{id}")))
            .role(gpui::accesskit::Role::Status)
            .aria_label(SharedString::from(state.clone()))
            .child(icon(glyph, IconSize::Md).text_color(color));
        property_row(mark, cx)
            .id(SharedString::from(format!("review-{id}")))
            .role(gpui::accesskit::Role::Link)
            .aria_label("Open pull request")
            .aria_description(SharedString::from(format!("{} {} · {state} · {facts}", review.key(), review.title)))
            .hover_card(Link::Review(id.into()))
            .cursor_pointer()
            .hover(|style| style.bg(theme.secondary))
            .on_click(cx.listener(move |this, _, window, cx| this.open_page(trail::pull_request(id), window, cx)))
            .child(div().flex_1().min_w_0().truncate().child(SharedString::from(review.title.clone())))
            .child(
                div()
                    .flex_none()
                    .typeset(Type::Meta, cx)
                    .text_color(theme.muted_foreground)
                    .child(relative_time(now, updated)),
            )
            .into_any_element()
    }

    /// Where the ticket stands, with Run, then its facts by name, how its work is going among them.
    fn properties_section(&self, task: &Task, cx: &mut Context<Self>) -> gpui::Div {
        let theme = cx.theme().clone();
        let id = task.id;
        let muted = |glyph| icon(glyph, IconSize::Md).text_color(theme.muted_foreground).into_any_element();
        let host = task.remote.as_ref().map(|remote| host_row("task-host", remote, Some(&task.key()), cx));
        let (glyph, color) = if task.in_triage() {
            (super::task_filters::TRIAGE_ICON, theme.muted_foreground)
        } else {
            status_icon(task.status, cx)
        };
        // The one property without its name: its icon and words say it.
        let status = Self::chip_content(
            icon(glyph, IconSize::Md).text_color(color).into_any_element(),
            task.status_label(),
            false,
            cx,
        );
        let name = Some(format!("Status: {}", task.status_label()));
        let status = self.chip(Field::Status, Target::Task(id), status, name, true, cx);
        let run = self.run_button(task, cx);
        let (glyph, color) = priority_mark(task.priority, cx);
        let mark = icon(glyph, IconSize::Md).text_color(color).into_any_element();
        let value = (mark, priority_label(task.priority).to_owned(), false);
        let priority = self.property_fact(Field::Priority, id, "Priority", value, cx);
        let handler = task.handler();
        let assignee = self.assignee_fact(id, &handler, cx);
        // Work can't start without a repo, so it shows without one too.
        let repo = task.repo.as_deref().map_or_else(|| "No repo".to_owned(), path_name);
        let value = (muted(IconName::Repo), repo, task.repo.is_none());
        let repo = self.property_fact(Field::Repo, id, "Repo", value, cx);
        let project = task.project.and_then(|key| self.tasks.project(key)).map(|project| project.name.clone());
        let project = project
            .map(|name| self.property_fact(Field::Project, id, "Project", (muted(IconName::Cube), name, false), cx));
        let milestone = task.milestone.and_then(|key| self.tasks.milestone(key)).map(|found| found.name.clone());
        let milestone = milestone.map(|name| {
            self.property_fact(Field::Milestone, id, "Milestone", (muted(IconName::Milestone), name, false), cx)
        });
        // A t-shirt size is shown as Linear shows it: `S`; the picker has its number too.
        let estimate = task.estimate.map(|value| self.estimate_scale_of(task, cx).label(value));
        let estimate = estimate.map(|label| {
            self.property_fact(Field::Estimate, id, "Estimate", (muted(IconName::Gauge), label, false), cx)
        });
        property_section("Properties", cx)
            .children(host)
            .child(h_flex().gap(space::XS).child(div().flex_1().min_w_0().child(status)).children(run))
            .children(self.render_work_row(task, cx))
            .children(self.ran_row(task, cx))
            .child(priority)
            .child(assignee)
            .child(repo)
            .children(project)
            .children(milestone)
            .children(estimate)
            .children(self.chat_rows(task, cx))
            .children(self.add_property(id, cx))
    }

    /// Whom ticket `id` is assigned to; a person has their card.
    fn assignee_fact(&self, id: TaskId, handler: &Assignee, cx: &mut Context<Self>) -> AnyElement {
        let name = self.assignee_name(handler);
        let said = format!("Assignee: {name}");
        let value = match handler.party() {
            Some(party) => {
                let named = Self::chip_content(face_on_card(&party, IconSize::Md, cx), name, false, cx);
                with_card("ticket-assignee", &party, div().min_w_0().child(named))
            }
            None => Self::chip_content(Self::assignee_avatar(handler, IconSize::Md, cx), name, true, cx),
        };
        let row = h_flex().w_full().min_w_0().gap(space::S).child(fact_name("Assignee", cx)).child(value);
        self.chip(Field::Assignee, Target::Task(id), row.into_any_element(), Some(said), true, cx)
    }

    /// The models and effort the agent reported, under what it's at: nothing before it has run.
    fn ran_row(&self, task: &Task, cx: &Context<Self>) -> Option<AnyElement> {
        let ran = task.ran.as_ref()?;
        let catalog = self.catalog.read(cx);
        let models: Vec<String> = ran.models.iter().map(|model| catalog.model_name(ran.agent, model)).collect();
        // Until it says, it's the model it was started on.
        let named = task.agent.as_ref().filter(|spec| spec.kind == ran.agent).and_then(|spec| spec.model.as_deref());
        let model = ran.models.first().map(String::as_str).or(named);
        let (mark, started) = catalog.face(ran.agent, model);
        let mut text = if models.is_empty() { started } else { models.join(", ") };
        if let Some(effort) = ran.effort.as_deref() {
            text = format!("{text} · {}", crate::ui::chat::effort_label(effort));
        }
        let text = SharedString::from(text);
        Some(
            fact("Ran on", cx)
                .child(mark_slot(mark.size(IconSize::Md.px())))
                .id("ran-line")
                .role(gpui::accesskit::Role::Status)
                .aria_label(SharedString::from(format!("Ran {text}")))
                .tooltip({
                    let text = text.clone();
                    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
                })
                .child(div().min_w_0().truncate().child(text))
                .into_any_element(),
        )
    }

    /// The chats of `task`, a row each, by what they are to it; a bot's aren't there, only in its menu.
    fn chat_rows(&self, task: &Task, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let chats = &task.threads;
        let chats: Vec<(ThreadRef, &'static str)> = chats
            .executing
            .iter()
            .map(|thread| (thread.clone(), "Chat"))
            .chain(chats.planner.iter().map(|thread| (thread.clone(), "Planner chat")))
            .chain(chats.attached.iter().map(|thread| (thread.clone(), "Other chat")))
            .filter(|(thread, _)| self.threads_bot(thread, cx).is_none())
            .collect();
        chats
            .into_iter()
            .enumerate()
            .map(|(index, (thread, name))| {
                let meta = self.workspace.thread(&thread.repo, &thread.id);
                let title = SharedString::from(meta.map_or("New chat", |meta| meta.title.as_str()).to_owned());
                let opened = thread.clone();
                fact(name, cx)
                    .child(mark_slot(icon(IconName::Chats, IconSize::Md).text_color(theme.muted_foreground)))
                    .id(("task-thread", index))
                    .role(gpui::Role::Link)
                    .aria_label(SharedString::from(format!("Open chat {title}")))
                    .hover_card(Link::Thread(thread))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.secondary))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_task_thread(&opened, window, cx)))
                    .child(div().min_w_0().truncate().child(title))
                    .into_any_element()
            })
            .collect()
    }

    fn labels_section(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.shows_property(Field::Labels, task.id) {
            return None;
        }
        let labels = ar_tasks::labels::of(self.tasks.tasks().labels(), &task.labels);
        let chips: Vec<AnyElement> = labels.iter().map(|label| crate::ui::labels::full_chip(label, cx)).collect();
        let add = self.add_button(Field::Labels, task.id, "Add labels", cx);
        let chips = h_flex().flex_wrap().gap(space::XS).px(space::S).pt(space::XS).children(chips);
        Some(property_list("Labels", add, cx).child(chips).into_any_element())
    }

    /// Who watches `task`, a row each, which opens the watchers' picker.
    fn watchers_section(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = task.id;
        if !self.shows_property(Field::Watchers, id) {
            return None;
        }
        let theme = cx.theme().clone();
        let rows: Vec<AnyElement> = task
            .watchers
            .iter()
            .enumerate()
            .map(|(index, party)| {
                let name = SharedString::from(self.party_name(party));
                let named = named(face_on_card(party, IconSize::Md, cx), name.clone());
                property_row_of(cx)
                    .id(("task-watcher", index))
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(format!("Watched by {name}")))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.secondary))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_picker(Field::Watchers, Target::Task(id), window, cx);
                    }))
                    .child(with_card(("task-watcher-card", index), party, named))
                    .into_any_element()
            })
            .collect();
        let add = self.add_button(Field::Watchers, id, "Add watchers", cx);
        Some(property_list("Watching", add, cx).children(rows).into_any_element())
    }

    /// The tickets that block `task`, then those it blocks, each led by its status.
    fn relations_sections(&self, task: &Task, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let id = task.id;
        let tasks = self.tasks.tasks();
        let blockers: Vec<Task> = task.blocked_by.iter().filter_map(|by| tasks.get(*by).cloned()).collect();
        let blocking: Vec<Task> = tasks.all().filter(|other| other.blocked_by.contains(&id)).cloned().collect();
        [
            (Field::BlockedBy, "Blocked by", "Add a blocker", "blocker", blockers),
            (Field::Blocking, "Blocking", "Add a blocked ticket", "blocking", blocking),
        ]
        .into_iter()
        .filter(|(field, ..)| self.shows_property(*field, id))
        .map(|(field, title, tip, prefix, others)| {
            let rows: Vec<AnyElement> = others.iter().map(|other| Self::task_row(other, prefix, cx)).collect();
            let add = self.add_button(field, id, tip, cx);
            property_list(title, add, cx).children(rows).into_any_element()
        })
        .collect()
    }
}
