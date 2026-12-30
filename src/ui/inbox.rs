//! The Inbox section: what's new for the operator ([`ar_tasks::inbox`]) in the sidebar, and the
//! ticket, plan or pull request of the entry picked beside it, on its own page (`pages.rs`), which
//! starts the section's path.
//!
//! An entry is read as it's opened, as its subject is opened anywhere else, and as news comes about
//! what's on screen. It also makes the desktop notifications of tickets and pull requests: one each
//! time an entry's `n` goes up, unless its subject is on screen.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};

use super::board::{Rail, status_icon};
use super::empty::empty_state;
use super::keep_place::KeepPlace;
use super::notifications::{Opens, unread_dot};
use super::outcomes::{Outcome, say};
use super::privacy::private_lock;
use super::trail;
use super::workspace::WorkspaceView;
use crate::app_usage::ran;
use crate::clock::now;
use crate::data::{self, Live};
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::Actor as DataActor;
use ar_data::app_usage::{Command, How};
use ar_store::threads::relative_time;
use ar_store::ui_state::{PageStep, SectionPage};
use ar_tasks::inbox::{self, Inbox, InboxAction, InboxEntry, Place, Subject, What};
use ar_tasks::model::Verdict;
use ar_tasks::{Actor, TaskId};

/// An entry's height: two lines, with more room between entries than inside one.
const ROW_HEIGHT: f32 = 60.;

/// The section's live state; the entry open is in the sidebar's saved state.
pub struct InboxPage {
    entries: Entity<Live<Inbox>>,
    /// What the list's keys go to: the list itself, never a row, which may go as it's deleted.
    focus: FocusHandle,
    keep: KeepPlace,
    /// Each entry's `n` as last seen: another is news to tell.
    told: BTreeMap<Subject, u64>,
    /// What was on screen as the window last drew.
    on_screen: Vec<Subject>,
    /// The entry on screen the operator marked unread, which stays so until they leave it.
    kept_unread: Option<Subject>,
    /// The key that did something once, until it's let go: what it repeats while held does nothing.
    spent: Option<Spent>,
}

/// A key held is let go and pressed again to X11, which GPUI mostly makes one: a press this soon after
/// a release is the same.
const SAME_PRESS: Duration = Duration::from_millis(30);

struct Spent {
    key: String,
    released: Option<Instant>,
}

impl Spent {
    /// Whether pressing `key` at `now` is what it does while it's held.
    fn repeats(&self, key: &str, now: Instant) -> bool {
        self.key == key && self.released.is_none_or(|at| now.duration_since(at) < SAME_PRESS)
    }
}

impl InboxPage {
    pub fn new(cx: &mut Context<WorkspaceView>) -> Self {
        let entries = Live::new(inbox::KINDS, inbox::load, cx);
        cx.observe(&entries, |this: &mut WorkspaceView, _, cx| this.inbox_changed(cx)).detach();
        // Those there as the app starts were told before.
        let told = numbers(entries.read(cx).get());
        Self {
            entries,
            focus: cx.focus_handle().tab_stop(true),
            keep: KeepPlace::default(),
            told,
            on_screen: Vec::new(),
            kept_unread: None,
            spent: None,
        }
    }

    /// A key was let go.
    pub fn key_up(&mut self) {
        if let Some(spent) = &mut self.spent {
            spent.released = Some(Instant::now());
        }
    }
}

fn numbers(inbox: &Inbox) -> BTreeMap<Subject, u64> {
    inbox.entries.iter().map(|entry| (entry.subject.clone(), entry.n)).collect()
}

/// What to tell of `inbox`, given the numbers `told` already, which it adds to. An entry not listed
/// keeps its number, so one that's restored isn't told again.
fn news(told: &mut BTreeMap<Subject, u64>, inbox: &Inbox) -> Vec<InboxEntry> {
    inbox
        .entries
        .iter()
        .filter(|entry| told.insert(entry.subject.clone(), entry.n) != Some(entry.n) && entry.unread)
        .cloned()
        .collect()
}

/// The entry to open once `deleted` is gone from `entries`: the one after it, else the one before.
fn after_delete(entries: &[InboxEntry], deleted: &Subject) -> Option<Subject> {
    let at = entries.iter().position(|entry| entry.subject == *deleted)?;
    let next = entries.get(at + 1).or_else(|| entries.get(at.checked_sub(1)?))?;
    Some(next.subject.clone())
}

/// What happened, in words, as the list and the notifications say it. `who` did it, if that's known.
fn words(entry: &InboxEntry, who: Option<&str>) -> String {
    let someone = who.unwrap_or("Someone");
    let (happened, said) = match &entry.what {
        What::Assigned => (who.map_or_else(|| "Assigned to you".into(), |who| format!("{who} assigned it to you")), ""),
        What::Question => (format!("{someone} asks you"), entry.excerpt.as_str()),
        What::Mentioned => (format!("{someone} mentioned you"), entry.excerpt.as_str()),
        What::PlanReady => ("Plan ready to approve".into(), ""),
        What::ToReview => ("Waiting for your review".into(), entry.excerpt.as_str()),
        What::Answered => (format!("{someone} answered"), entry.excerpt.as_str()),
        What::Moved { to } => (to.label().to_owned(), entry.excerpt.as_str()),
        // What someone said is its own news.
        What::Commented if entry.excerpt.is_empty() => (format!("{someone} commented"), ""),
        What::Commented => (someone.to_owned(), entry.excerpt.as_str()),
        What::ReviewRequested => (
            who.map_or_else(|| "Review requested".into(), |who| format!("{who} asks you to review")),
            entry.excerpt.as_str(),
        ),
        What::Reviewed { verdict } => {
            let did = match verdict {
                Verdict::Approved => "approved".to_owned(),
                Verdict::ChangesRequested => "requested changes".to_owned(),
                Verdict::Chose(choice) => format!("chose {choice}"),
                Verdict::Commented => "commented".to_owned(),
                Verdict::Merge => "asked to merge it".to_owned(),
                Verdict::Closed => "closed it".to_owned(),
            };
            (format!("{someone} {did}"), entry.excerpt.as_str())
        }
    };
    if said.is_empty() { happened } else { format!("{happened}: {said}") }
}

/// What a row says of its subject.
struct Of {
    mark: AnyElement,
    key: String,
    title: String,
}

impl WorkspaceView {
    fn inbox_entries<'a>(&self, cx: &'a App) -> &'a [InboxEntry] {
        &self.inbox.entries.read(cx).get().entries
    }

    fn inbox_entry(&self, subject: &Subject, cx: &App) -> Option<InboxEntry> {
        self.inbox_entries(cx).iter().find(|entry| entry.subject == *subject).cloned()
    }

    pub(super) fn inbox_unread(&self, cx: &App) -> usize {
        self.inbox.entries.read(cx).get().unread
    }

    /// The entry open in the section.
    fn open_entry_subject(&self) -> Option<Subject> {
        self.sidebar.inbox.as_ref()?.parse().ok()
    }

    /// Whether the page on screen is the open entry's own, which its list goes with.
    pub(super) fn on_entry(&self) -> bool {
        self.rail() == Rail::Inbox && self.trails.steps(Rail::Inbox, &SectionPage::Plain).len() == 1
    }

    /// Who did what `entry` says, unless only a host is known to have.
    fn entry_actor(&self, entry: &InboxEntry) -> Option<String> {
        let by = entry.by.as_ref().filter(|by| !matches!(by, Actor::Host { .. }))?;
        Some(self.actor_name(by))
    }

    // ---- reading ----

    /// Whether `entry` is about what's on screen: a ticket, a pull request, or a plan on its document.
    fn shows_entry(&self, entry: &InboxEntry, cx: &App) -> bool {
        // Behind another app's window, it isn't seen.
        cx.active_window() == Some(self.window)
            && match (self.page_on_top(), &entry.subject) {
                (Some(PageStep::Document { key }), Subject::Ticket(id)) => {
                    entry.what == What::PlanReady && self.plan_key(*id).as_ref() == Some(key)
                }
                (None, Subject::Ticket(id)) if self.rail() == Rail::Documents => {
                    entry.what == What::PlanReady
                        && self.sidebar.document.is_some()
                        && self.plan_key(*id) == self.sidebar.document
                }
                (_, Subject::Ticket(id)) => self.ticket_on_top() == Some(*id),
                (_, Subject::PullRequest(id)) => self.review_on_screen() == Some(*id),
            }
    }

    /// The document of ticket `id`'s plan.
    fn plan_key(&self, id: TaskId) -> Option<String> {
        self.tasks.tasks().plan(id)?.document.map(ar_tasks::documents::DocId::key)
    }

    /// Marks read what came on screen since the window last drew, however it was opened.
    pub(super) fn read_on_screen(&mut self, cx: &mut Context<Self>) {
        if self.sidebar.inbox.is_some() && self.trails.steps(Rail::Inbox, &SectionPage::Plain).is_empty() {
            // What it was about is gone.
            self.sidebar.inbox = None;
        }
        let shown: Vec<InboxEntry> =
            self.inbox_entries(cx).iter().filter(|entry| self.shows_entry(entry, cx)).cloned().collect();
        let on_screen: Vec<Subject> = shown.iter().map(|entry| entry.subject.clone()).collect();
        if on_screen == self.inbox.on_screen {
            return;
        }
        let away = cx.active_window().is_none();
        if !away {
            self.inbox.kept_unread = self.inbox.kept_unread.take().filter(|kept| on_screen.contains(kept));
        }
        for entry in
            shown.iter().filter(|entry| entry.unread && self.inbox.kept_unread.as_ref() != Some(&entry.subject))
        {
            self.inbox_action(&InboxAction::Read(entry.subject.clone()), cx);
        }
        self.inbox.on_screen = on_screen;
    }

    /// The entries changed: news about what's on screen is read at once, other news is told.
    pub(super) fn inbox_changed(&mut self, cx: &mut Context<Self>) {
        let inbox = self.inbox.entries.read(cx).get().clone();
        for entry in news(&mut self.inbox.told, &inbox) {
            if self.shows_entry(&entry, cx) {
                self.inbox.kept_unread = None;
                self.inbox_action(&InboxAction::Read(entry.subject), cx);
                continue;
            }
            let Some(of) = self.entry_title(&entry.subject) else {
                // The tickets aren't read again yet: told once they are.
                self.inbox.told.remove(&entry.subject);
                continue;
            };
            let mut reason = words(&entry, self.entry_actor(&entry).as_deref());
            if entry.private {
                reason.push_str(" · Private");
            }
            self.desktop_notify(of, reason, Opens::Entry(entry.subject), cx);
        }
        cx.notify();
    }

    fn entry_title(&self, subject: &Subject) -> Option<String> {
        let tasks = self.tasks.tasks();
        Some(match subject {
            Subject::Ticket(id) => tasks.get(*id).map(|task| format!("{}: {}", task.key(), task.title))?,
            Subject::PullRequest(id) => {
                tasks.review(*id).map(|review| format!("{}: {}", review.key(), review.title))?
            }
        })
    }

    /// Applies `action` at once, so what's done one after another is done in that order.
    fn inbox_action(&self, action: &InboxAction, cx: &mut Context<Self>) {
        if let Err(err) = data::hub(cx).apply(&DataActor::Operator, action) {
            tracing::warn!("Could not change the inbox: {err}");
        }
        self.inbox.entries.update(cx, Live::read_again);
    }

    // ---- opening ----

    /// The page of `entry`: its plan's document, its pull request or its ticket.
    fn entry_page(&self, entry: &InboxEntry) -> PageStep {
        match (&entry.subject, &entry.place) {
            (Subject::Ticket(id), Some(Place::Plan(_))) => {
                self.plan_key(*id).map_or_else(|| trail::ticket(*id), |key| PageStep::Document { key })
            }
            (Subject::Ticket(id), _) => trail::ticket(*id),
            (Subject::PullRequest(id), _) => trail::pull_request(*id),
        }
    }

    /// Opens the entry of `subject` beside the list, at what it's about. The keys stay with the list.
    pub(super) fn open_entry(&mut self, subject: &Subject, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.inbox_entry(subject, cx) else { return };
        self.show_rail(Rail::Inbox, cx);
        self.sidebar.inbox = Some(subject.to_string());
        self.trails.back_to(Rail::Inbox, 0);
        self.trails.open(Rail::Inbox, &SectionPage::Plain, self.entry_page(&entry));
        self.board.picker = None;
        self.settle_pages(cx);
        self.prepare_page(window, cx);
        match (&entry.subject, &entry.place) {
            (Subject::Ticket(id), Some(Place::Comment(n))) => {
                if let Some(page) = self.page(*id) {
                    page.keep.jump_to(super::task_detail::comment_anchor(*n));
                }
            }
            (Subject::PullRequest(id), Some(Place::Said(comment))) => {
                let (id, comment) = (*id, *comment);
                if let Some(screen) = self.reviews_page.screen(id).cloned() {
                    screen.update(cx, |screen, cx| screen.show_comment(comment, cx));
                }
            }
            _ => {}
        }
        if let Some(at) = self.inbox_entries(cx).iter().position(|entry| entry.subject == *subject) {
            self.sidebar_scroll[&Rail::Inbox].scroll_to_item(at);
        }
        self.focus_inbox(window, cx);
        cx.notify();
    }

    /// Opens what a desktop notification about `subject` told of: its entry, or the thing itself where
    /// the entry was deleted since.
    pub(super) fn open_told(&mut self, subject: &Subject, window: &mut Window, cx: &mut Context<Self>) {
        if self.inbox_entry(subject, cx).is_some() {
            self.open_entry(subject, window, cx);
            return;
        }
        let step = match subject {
            Subject::Ticket(id) => trail::ticket(*id),
            Subject::PullRequest(id) => trail::pull_request(*id),
        };
        self.open_fresh(step, window, cx);
    }

    /// Shows the section from the rail, as it was left. News that came about the entry open since opens
    /// it again, at what's new.
    pub(super) fn show_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_rail(Rail::Inbox, cx);
        let open = self.open_entry_subject().filter(|_| self.on_entry());
        match open.and_then(|open| self.inbox_entry(&open, cx)).filter(|entry| entry.unread) {
            Some(entry) => self.open_entry(&entry.subject, window, cx),
            None => self.focus_inbox(window, cx),
        }
    }

    pub(super) fn focus_inbox(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.inbox.focus.focus(window, cx);
    }

    /// Back from the entry's page, or one opened from it, to the list, which shows if it was hidden.
    /// The entry stays open.
    pub(super) fn back_to_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.trails.back_to(Rail::Inbox, 1);
        self.board.picker = None;
        self.settle_pages(cx);
        self.sidebar.visible = true;
        self.focus_inbox(window, cx);
        cx.notify();
    }

    /// Closes the entry open.
    fn close_entry(&mut self, cx: &mut Context<Self>) {
        self.sidebar.inbox = None;
        self.leave_pages(Rail::Inbox, cx);
    }

    // ---- the list's actions ----

    fn move_in_inbox(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.inbox_entries(cx);
        let Some(last) = entries.len().checked_sub(1) else { return };
        let open = self.open_entry_subject();
        let to = match open.as_ref().and_then(|open| entries.iter().position(|entry| entry.subject == *open)) {
            Some(at) => at.saturating_add_signed(step).min(last),
            None if step > 0 => 0,
            None => last,
        };
        let subject = entries[to].subject.clone();
        if open.as_ref() != Some(&subject) {
            self.open_entry(&subject, window, cx);
        }
    }

    /// Marks the entry of `subject` read, or unread if it's read.
    fn toggle_entry_read(&mut self, subject: &Subject, how: How, cx: &mut Context<Self>) {
        let Some(entry) = self.inbox_entry(subject, cx) else { return };
        ran(Command::InboxRead, how);
        if entry.unread {
            self.inbox.kept_unread = self.inbox.kept_unread.take().filter(|kept| kept != subject);
            self.inbox_action(&InboxAction::Read(subject.clone()), cx);
        } else {
            if self.shows_entry(&entry, cx) {
                self.inbox.kept_unread = Some(subject.clone());
            }
            self.inbox_action(&InboxAction::Unread(subject.clone()), cx);
        }
        cx.notify();
    }

    fn read_all_entries(&mut self, how: How, cx: &mut Context<Self>) {
        if self.inbox_unread(cx) == 0 {
            return;
        }
        ran(Command::InboxReadAll, how);
        self.inbox.kept_unread = None;
        self.inbox_action(&InboxAction::ReadAll, cx);
        cx.notify();
    }

    /// Deletes the entry of `subject`, and nothing of what it's about. The one after it opens in its place.
    fn delete_entry(&mut self, subject: &Subject, how: How, window: &mut Window, cx: &mut Context<Self>) {
        if self.inbox_entry(subject, cx).is_none() {
            return;
        }
        ran(Command::InboxDelete, how);
        let next = after_delete(self.inbox_entries(cx), subject);
        self.inbox_action(&InboxAction::Delete(subject.clone()), cx);
        if self.open_entry_subject().as_ref() == Some(subject) {
            match next {
                Some(next) => self.open_entry(&next, window, cx),
                None => self.close_entry(cx),
            }
        }
        self.focus_inbox(window, cx);
        Self::tell_deleted("Deleted from the inbox".into(), vec![subject.clone()], cx);
    }

    fn delete_read_entries(&mut self, how: How, window: &mut Window, cx: &mut Context<Self>) {
        let read: Vec<Subject> =
            (self.inbox_entries(cx).iter()).filter(|entry| !entry.unread).map(|entry| entry.subject.clone()).collect();
        if read.is_empty() {
            return;
        }
        ran(Command::InboxDeleteRead, how);
        self.inbox_action(&InboxAction::DeleteRead, cx);
        if self.open_entry_subject().is_some_and(|open| read.contains(&open)) {
            self.close_entry(cx);
        }
        self.focus_inbox(window, cx);
        let entries = if read.len() == 1 { "entry" } else { "entries" };
        Self::tell_deleted(format!("Deleted {} read {entries}", read.len()), read, cx);
    }

    /// Says what was `deleted`, with Undo; in the place of the last one said.
    fn tell_deleted(said: String, deleted: Vec<Subject>, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        let undo = move |_: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |this, cx| {
                for subject in &deleted {
                    this.inbox_action(&InboxAction::Restore(subject.clone()), cx);
                }
            });
        };
        say(Outcome::success(said).about("inbox-deleted").undo(undo), cx);
    }

    /// The list's keys, Linear's. Each it has is its own: none reaches what else is on screen, such as
    /// Delete the ticket's page.
    fn inbox_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let (plain, shift) = (!modifiers.modified(), modifiers == gpui::Modifiers::shift());
        let alt = modifiers == gpui::Modifiers::alt();
        let open = self.open_entry_subject();
        let key = event.keystroke.key.as_str();
        if let Some(spent) = &mut self.inbox.spent
            && spent.repeats(key, Instant::now())
        {
            spent.released = None;
            cx.stop_propagation();
            return;
        }
        match key {
            "j" | "down" if plain => self.move_in_inbox(1, window, cx),
            "k" | "up" if plain => self.move_in_inbox(-1, window, cx),
            "enter" if plain => {
                if let Some(step) = self.page_on_top().cloned() {
                    self.focus_page(&step, window, cx);
                }
            }
            "u" if plain => {
                if let Some(open) = open {
                    self.toggle_entry_read(&open, How::Shortcut, cx);
                }
            }
            "u" if alt => self.read_all_entries(How::Shortcut, cx),
            "backspace" | "delete" if plain => {
                if let Some(open) = open {
                    self.delete_entry(&open, How::Shortcut, window, cx);
                }
            }
            "backspace" | "delete" if shift => self.delete_read_entries(How::Shortcut, window, cx),
            _ => return,
        }
        // Held, only the arrows go on: Delete would empty the list.
        self.inbox.spent =
            (!matches!(key, "j" | "k" | "up" | "down")).then(|| Spent { key: key.to_owned(), released: None });
        cx.stop_propagation();
    }

    // ---- drawing ----

    /// The sidebar: the entries, newest first, under the section's name and its menu.
    pub(super) fn render_inbox_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let entries = self.inbox_entries(cx).to_vec();
        let open = self.open_entry_subject();
        let focused = self.inbox.focus.is_focused(window);
        let rows: Vec<AnyElement> = entries
            .iter()
            .filter_map(|entry| {
                let row = self.render_entry_row(entry, open.as_ref() == Some(&entry.subject), focused, cx)?;
                Some(self.inbox.keep.anchor(entry.subject.to_string(), row).into_any_element())
            })
            .collect();
        let scroll = &self.sidebar_scroll[&Rail::Inbox];
        let list = v_flex()
            .id("inbox-list")
            .role(gpui::Role::List)
            .aria_label("Entries")
            .size_full()
            .gap_0p5()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .children(rows);
        v_flex()
            .size_full()
            .track_focus(&self.inbox.focus)
            .on_key_down(cx.listener(Self::inbox_key))
            .child(
                h_flex()
                    .flex_none()
                    .pl_3()
                    .pr_2()
                    .pb_1()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted_foreground).child("Inbox"))
                    .child(self.inbox_menu_button(cx)),
            )
            .child(div().flex_1().min_h_0().w_full().child(self.inbox.keep.column(scroll, list)))
            .into_any_element()
    }

    fn inbox_menu_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let inbox = self.inbox.entries.read(cx).get();
        let (none_unread, none_read) = (inbox.unread == 0, inbox.unread == inbox.entries.len());
        Button::new("inbox-menu")
            .icon(icon(IconName::Ellipsis, IconSize::Sm))
            .ghost()
            .small()
            .accessibility_label("Inbox actions")
            .tooltip("Inbox actions")
            .disabled(inbox.entries.is_empty())
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                let (read, delete) = (view.clone(), view.clone());
                menu.item(
                    PopupMenuItem::new("Mark all as read")
                        .icon(icon(IconName::CheckCheck, IconSize::Sm))
                        .disabled(none_unread)
                        .on_click(move |_, _, cx| {
                            let _ = read.update(cx, |this, cx| this.read_all_entries(How::Menu, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new("Delete all read")
                        .icon(icon(IconName::Trash, IconSize::Sm))
                        .disabled(none_read)
                        .on_click(move |_, window, cx| {
                            let _ = delete.update(cx, |this, cx| this.delete_read_entries(How::Menu, window, cx));
                        }),
                )
            })
            .into_any_element()
    }

    /// What `subject` is now; none once it's gone.
    fn entry_of(&self, subject: &Subject, cx: &App) -> Option<Of> {
        let mark = |(glyph, color)| icon(glyph, IconSize::Sm).flex_none().text_color(color).into_any_element();
        let tasks = self.tasks.tasks();
        Some(match subject {
            Subject::Ticket(id) => {
                let task = tasks.get(*id)?;
                Of { mark: mark(status_icon(task.status, cx)), key: task.key(), title: task.title.clone() }
            }
            Subject::PullRequest(id) => {
                let review = tasks.review(*id)?;
                let state = crate::ui::pull_request::state_icon(review, cx);
                Of { mark: mark(state), key: review.key(), title: review.title.clone() }
            }
        })
    }

    fn render_entry_row(
        &self,
        entry: &InboxEntry,
        open: bool,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let Of { mark, key, title } = self.entry_of(&entry.subject, cx)?;
        let said = SharedString::from(words(entry, self.entry_actor(entry).as_deref()));
        let (subject, unread) = (entry.subject.clone(), entry.unread);
        let name = SharedString::from(format!("{key} {title}{}", if unread { ", unread" } else { "" }));
        let view = cx.weak_entity();
        let menu_of = subject.clone();
        let row = h_flex()
            .id(SharedString::from(format!("inbox-{subject}")))
            .role(gpui::Role::ListItem)
            .aria_label(name)
            .aria_description(said.clone())
            .mx_1()
            .px_2()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .min_w_0()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(if open && focused { theme.ring } else { gpui::transparent_black() })
            .cursor_pointer()
            .when(open, |row| row.bg(theme.sidebar_accent).text_color(theme.sidebar_accent_foreground))
            .hover(|style| style.bg(theme.sidebar_accent))
            .on_click(cx.listener(move |this, _, window, cx| this.open_entry(&subject, window, cx)))
            // Its place stays when it's read.
            .child(div().w(px(6.)).flex_none().when(unread, |slot| slot.child(unread_dot(cx))))
            .child(
                div()
                    .flex_none()
                    .w(IconSize::Lg.px())
                    .children(entry.by.as_ref().map(|by| self.actor_avatar(by, IconSize::Lg, cx))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_1p5()
                            .child(mark)
                            .child(div().flex_none().text_color(theme.muted_foreground).child(SharedString::from(key)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(unread, |title| title.font_weight(FontWeight::SEMIBOLD))
                                    .child(SharedString::from(title)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text(Text::Xs, cx)
                                    .text_color(theme.muted_foreground)
                                    .child(SharedString::from(relative_time(now(), entry.at))),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text(Text::Xs, cx)
                                    .text_color(theme.muted_foreground)
                                    .child(said),
                            )
                            .children(entry.private.then(|| private_lock(&format!("entry-{}", entry.subject), cx))),
                    ),
            )
            .context_menu(move |menu, _, _| {
                let (read, delete) = (view.clone(), view.clone());
                let (read_of, delete_of) = (menu_of.clone(), menu_of.clone());
                let (label, glyph) = if unread {
                    ("Mark as read", IconName::CheckCheck)
                } else {
                    ("Mark as unread", IconName::CircleDot)
                };
                menu.item(PopupMenuItem::new(label).icon(icon(glyph, IconSize::Sm)).on_click(move |_, _, cx| {
                    let _ = read.update(cx, |this, cx| this.toggle_entry_read(&read_of, How::Menu, cx));
                }))
                .item(
                    PopupMenuItem::new("Delete from inbox").icon(icon(IconName::Trash, IconSize::Sm)).on_click(
                        move |_, window, cx| {
                            let _ = delete.update(cx, |this, cx| this.delete_entry(&delete_of, How::Menu, window, cx));
                        },
                    ),
                )
            });
        Some(row.into_any_element())
    }

    /// The main area with no entry open.
    pub(super) fn render_inbox_main(&self, cx: &App) -> AnyElement {
        let (title, hint) = if self.inbox_entries(cx).is_empty() {
            ("Nothing new", "Questions, plans, reviews and news about your tickets show up here.")
        } else {
            ("No entry open", "Pick one from the list.")
        };
        let state = empty_state(IconName::Inbox, title, hint, None, cx);
        div().flex_1().min_w_0().h_full().child(state).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use ar_tasks::Status;

    use super::*;

    fn entry(id: u64, n: u64, unread: bool) -> InboxEntry {
        InboxEntry {
            subject: Subject::Ticket(TaskId(id)),
            what: What::Mentioned,
            by: Some(Actor::Bot { id: "hubie".into() }),
            excerpt: "Which one?".into(),
            place: None,
            at: 1,
            unread,
            n,
            deleted: false,
            private: false,
        }
    }

    fn inbox(entries: Vec<InboxEntry>) -> Inbox {
        let unread = entries.iter().filter(|entry| entry.unread).count();
        Inbox { entries, unread }
    }

    #[test]
    fn an_entry_is_told_once_for_each_time_theres_news() {
        let mut told = numbers(&inbox(vec![entry(1, 3, true)]));
        let mut new = |entries: Vec<InboxEntry>| -> Vec<Subject> {
            news(&mut told, &inbox(entries)).into_iter().map(|entry| entry.subject).collect()
        };
        // There as the app started, read, marked unread again: nothing new.
        for unread in [true, false, true] {
            assert_eq!(new(vec![entry(1, 3, unread)]), []);
        }
        assert_eq!(new(vec![entry(2, 1, true), entry(1, 4, true)]), [2, 1].map(|id| Subject::Ticket(TaskId(id))));
        // Deleted and restored, it isn't told again; its next news is.
        assert_eq!(new(vec![entry(2, 1, true)]), []);
        assert_eq!(new(vec![entry(2, 1, true), entry(1, 4, true)]), []);
        assert_eq!(new(vec![entry(1, 5, true)]), [Subject::Ticket(TaskId(1))]);
        // Read by the time it's heard of, as by what the operator did themselves.
        assert_eq!(new(vec![entry(1, 6, false)]), []);
        // Forgotten and made again, it counts from one.
        assert_eq!(new(vec![entry(1, 1, true)]), [Subject::Ticket(TaskId(1))]);
    }

    #[test]
    fn a_held_key_does_its_thing_once() {
        let start = Instant::now();
        let mut spent = Spent { key: "delete".into(), released: None };
        assert!(spent.repeats("delete", start + Duration::from_secs(2)));
        assert!(!spent.repeats("u", start));
        // Let go for good, and for as long as X11 does between two repeats.
        spent.released = Some(start);
        assert!(spent.repeats("delete", start + Duration::from_millis(2)));
        assert!(!spent.repeats("delete", start + Duration::from_millis(80)));
    }

    #[test]
    fn the_next_entry_opens_once_one_is_deleted() {
        let entries = [entry(1, 1, true), entry(2, 1, true), entry(3, 1, true)];
        let after = |id| after_delete(&entries, &Subject::Ticket(TaskId(id)));
        assert_eq!(after(1), Some(Subject::Ticket(TaskId(2))));
        assert_eq!(after(3), Some(Subject::Ticket(TaskId(2))));
        assert_eq!(after(9), None);
        assert_eq!(after_delete(&entries[..1], &entries[0].subject), None);
    }

    #[test]
    fn what_happened_reads_as_words() {
        let said = |what, who: Option<&str>, excerpt: &str| {
            words(&InboxEntry { what, excerpt: excerpt.into(), ..entry(1, 1, true) }, who)
        };
        let hubie = Some("Hubie");
        assert_eq!(said(What::Assigned, None, ""), "Assigned to you");
        assert_eq!(said(What::Assigned, hubie, ""), "Hubie assigned it to you");
        assert_eq!(said(What::Question, hubie, "Which sender?"), "Hubie asks you: Which sender?");
        assert_eq!(said(What::PlanReady, hubie, ""), "Plan ready to approve");
        assert_eq!(said(What::Commented, hubie, "Halfway"), "Hubie: Halfway");
        assert_eq!(said(What::Moved { to: Status::Done }, hubie, "Shipped"), "Done: Shipped");
        assert_eq!(said(What::Moved { to: Status::Cancelled }, hubie, ""), "Cancelled");
        assert_eq!(said(What::ReviewRequested, None, ""), "Review requested");
        assert_eq!(said(What::ReviewRequested, hubie, "It's small"), "Hubie asks you to review: It's small");
        let changes = What::Reviewed { verdict: Verdict::ChangesRequested };
        assert_eq!(said(changes, None, "No"), "Someone requested changes: No");
    }
}
