//! The Inbox section, where the app starts: what's new for the operator ([`ar_tasks::inbox`]) in the
//! sidebar, and the ticket, plan, pull request or chat of the entry picked beside it, on its own page
//! (`pages.rs`), which starts the section's path.
//!
//! An entry is read as it's opened, as its subject is opened anywhere else, and as news comes about
//! what's on screen. It also makes the desktop notifications: one each time an entry's `n` goes up,
//! unless its subject is on screen.
//!
//! What agents ask and come to is told here ([`WorkspaceView::tell_asked`] and those after it), as it
//! isn't in the data layer.

use std::cell::LazyCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Disableable as _, WindowExt as _, v_flex};

use super::board::{Rail, status_icon};
use super::chat::ChatView;
use super::empty::empty_state;
use super::keep_place::KeepPlace;
use super::outcomes::{Outcome, say};
use super::privacy::private_lock;
use super::trail;
use super::workspace::WorkspaceView;
use crate::app_usage::ran;
use crate::clock::now;
use crate::data::{self, Live};
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Selectable as _, SidebarRow, heading_button, sidebar_heading};
use crate::ui::sizes::IconSize;
use ar_data::Actor as DataActor;
use ar_data::app_usage::{Command, How};
use ar_store::bots::Bot;
use ar_store::threads::relative_time;
use ar_store::ui_state::{PageStep, SectionPage};
use ar_tasks::bot_posts::{BotPostId, PostKind};
use ar_tasks::inbox::{self, Inbox, InboxAction, InboxEntry, News, Place, Subject, What};
use ar_tasks::model::Verdict;
use ar_tasks::sync::ThreadEvent;
use ar_tasks::{Actor, Task, TaskId, ThreadRef};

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
fn after_delete<'a>(entries: impl Iterator<Item = &'a InboxEntry>, deleted: &Subject) -> Option<Subject> {
    let entries: Vec<_> = entries.collect();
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
        // The chat's title, or the bot's name, stands before it.
        What::Asks => ("Asks you".into(), entry.excerpt.as_str()),
        What::AsksToUse { tool } => (format!("Asks to use {tool}"), entry.excerpt.as_str()),
        What::Stopped => ("Agent stopped".into(), entry.excerpt.as_str()),
        What::Failed => ("Agent failed".into(), entry.excerpt.as_str()),
        What::Replied if entry.excerpt.is_empty() => ("Finished".into(), ""),
        What::Replied if matches!(entry.subject, Subject::Post(_)) => {
            (format!("{someone} replied"), entry.excerpt.as_str())
        }
        What::Replied => ("Replied".into(), entry.excerpt.as_str()),
        What::Unavailable => return entry.excerpt.clone(),
        // Its title stands before it.
        What::Posted { kind } => return format!("{someone} · {}", kind.label()),
    };
    if said.is_empty() { happened } else { format!("{happened}: {said}") }
}

/// What a row says of its subject.
struct Of {
    mark: AnyElement,
    /// None for a chat.
    key: Option<String>,
    title: String,
}

/// The `entries` the inbox lists: not the reply of a chat that `has_row` in Conversations, which says it there.
fn listed(entries: &[InboxEntry], has_row: impl Fn(&str) -> bool) -> impl Iterator<Item = &InboxEntry> {
    entries.iter().filter(move |entry| match &entry.subject {
        Subject::Thread(id) => !(entry.is_chat_reply() && has_row(id)),
        _ => true,
    })
}

/// Whether the chat of `thread` replied and the operator hasn't seen it, by its entry among `entries`.
fn replied_unseen(entries: &[InboxEntry], thread: &str) -> bool {
    entries.iter().any(|entry| {
        entry.unread && entry.is_chat_reply() && matches!(&entry.subject, Subject::Thread(id) if id == thread)
    })
}

impl WorkspaceView {
    /// The entries listed: not one whose chat is in a repo that was taken off the list, nor a reply its
    /// chat's row says.
    fn inbox_entries<'a>(&'a self, cx: &'a App) -> impl Iterator<Item = &'a InboxEntry> {
        let chats = LazyCell::new(|| self.user_chats());
        let has_row = move |id: &str| {
            self.bot_of_thread(id).is_some()
                || self.workspace.chat(id).is_some_and(|(_, meta)| chats.contains(id, &meta.participants))
        };
        listed(&self.inbox.entries.read(cx).get().entries, has_row)
            .filter(|entry| self.entry_title(&entry.subject, cx).is_some())
    }

    /// Whether the row of the chat of `thread` has the dot: it replied while the operator looked elsewhere.
    pub(super) fn has_unread_reply(&self, thread: &str, cx: &App) -> bool {
        replied_unseen(&self.inbox.entries.read(cx).get().entries, thread)
    }

    fn inbox_entry(&self, subject: &Subject, cx: &App) -> Option<InboxEntry> {
        self.inbox_entries(cx).find(|entry| entry.subject == *subject).cloned()
    }

    /// How many entries listed are unread.
    pub(super) fn inbox_unread(&self, cx: &App) -> usize {
        self.inbox_entries(cx).filter(|entry| entry.unread).count()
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
        // One in the trash still has its name.
        if let Actor::Bot { id } = by
            && let Some(bot) = self.deleted_bots.iter().find(|bot| bot.id == *id)
        {
            return Some(bot.name.clone());
        }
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
                (_, Subject::Ticket(id)) if self.ticket_on_top() == Some(*id) => true,
                // Its agent stopped before the operator's eyes.
                (_, Subject::Ticket(_)) => match (&entry.what, &entry.by) {
                    (What::Stopped | What::Failed, Some(Actor::Agent { thread })) => self.sees_chat(&thread.id, cx),
                    _ => false,
                },
                (_, Subject::PullRequest(id)) => self.review_on_screen() == Some(*id),
                (_, Subject::Thread(id)) => self.sees_chat(id, cx),
                (Some(PageStep::Post { id }), Subject::Post(post)) => post.0 == *id,
                (_, Subject::Post(_)) => false,
            }
    }

    /// Whether the chat of `thread` is on screen, with the app's window in front.
    fn looks_at_chat(&self, thread: &str, cx: &App) -> bool {
        cx.active_window() == Some(self.window) && self.sees_chat(thread, cx)
    }

    fn sees_chat(&self, thread: &str, cx: &App) -> bool {
        self.visible_thread(cx).is_some_and(|runner| runner.id() == thread)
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
        // Also a chat's reply, which isn't listed.
        let entries = &self.inbox.entries.read(cx).get().entries;
        let shown: Vec<InboxEntry> = entries.iter().filter(|entry| self.shows_entry(entry, cx)).cloned().collect();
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
            // The chat's row or the list has it, and no more than that: nothing waits on them.
            let quiet = matches!(entry.what, What::Replied | What::Posted { kind: PostKind::Update });
            if quiet && !self.shows_entry(&entry, cx) {
                continue;
            }
            if self.shows_entry(&entry, cx) {
                self.inbox.kept_unread = None;
                self.inbox_action(&InboxAction::Read(entry.subject), cx);
                continue;
            }
            let Some(of) = self.entry_title(&entry.subject, cx) else {
                // The tickets aren't read again yet: told once they are.
                self.inbox.told.remove(&entry.subject);
                continue;
            };
            let mut reason = words(&entry, self.entry_actor(&entry).as_deref());
            // The list has more room for it, as it's opened there.
            if let What::Posted { .. } = entry.what {
                reason = crate::ui::pull_request::comment_preview(&entry.excerpt);
            }
            if entry.private {
                reason.push_str(" · Private");
            }
            self.desktop_notify(of, reason, entry.subject, cx);
        }
        cx.notify();
    }

    fn entry_title(&self, subject: &Subject, cx: &App) -> Option<String> {
        let tasks = self.tasks.tasks();
        Some(match subject {
            Subject::Ticket(id) => tasks.get(*id).map(|task| format!("{}: {}", task.key(), task.title))?,
            Subject::PullRequest(id) => {
                tasks.review(*id).map(|review| format!("{}: {}", review.key(), review.title))?
            }
            Subject::Thread(id) => self.entry_chat_title(id)?,
            Subject::Post(id) => self.inbox_title(*id, cx)?,
        })
    }

    /// What the bot's post `id` is called, also once its entry was deleted.
    pub(super) fn inbox_title(&self, id: BotPostId, cx: &App) -> Option<String> {
        self.inbox.entries.read(cx).get().titles.get(&id).cloned()
    }

    /// Applies `action` at once, so what's done one after another is done in that order.
    fn inbox_action(&self, action: &InboxAction, cx: &mut Context<Self>) {
        if let Err(err) = data::hub(cx).apply(&DataActor::Operator, action) {
            tracing::warn!("Could not change the inbox: {err}");
        }
        self.inbox.entries.update(cx, Live::read_again);
    }

    // ---- what agents ask and come to ----

    /// Says `action` happened, as the app.
    fn inbox_says(&self, action: &InboxAction, cx: &mut Context<Self>) {
        if let Err(err) = data::hub(cx).apply(&DataActor::App, action) {
            tracing::error!("Could not write the inbox: {err}");
        }
        self.inbox.entries.update(cx, Live::read_again);
    }

    fn tell_inbox(&self, subject: Subject, what: What, by: Actor, excerpt: String, cx: &mut Context<Self>) {
        let news = News { subject, what, by: Some(by), excerpt, private: false, place: None, at: now() };
        self.inbox_says(&InboxAction::Happened(news), cx);
    }

    /// `request` of the agent of `thread`, a chat of the operator's or a bot's own, waits on them.
    pub(super) fn tell_asked(
        &self,
        thread: &ThreadRef,
        request: &ar_agents::PermissionRequest,
        cx: &mut Context<Self>,
    ) {
        let (what, excerpt) = match &request.prompt {
            Some(ar_agents::Prompt::Questions { questions }) => {
                (What::Asks, questions.first().map_or(&request.summary, |first| &first.question))
            }
            None => (What::AsksToUse { tool: request.tool.clone() }, &request.summary),
        };
        self.tell_of_chat(thread, what, excerpt.clone(), cx);
    }

    /// News of the chat of `thread`, by its bot or its agent.
    fn tell_of_chat(&self, thread: &ThreadRef, what: What, excerpt: String, cx: &mut Context<Self>) {
        let by = match self.bot_of_thread(&thread.id) {
            Some(bot) => Actor::Bot { id: bot.id.clone() },
            None => Actor::Agent { thread: thread.clone() },
        };
        self.tell_inbox(Subject::Thread(thread.id.clone()), what, by, excerpt, cx);
    }

    /// The open ticket `thread` works on or plans, whose news its agent's end is.
    pub(super) fn told_ticket(&self, thread: &ThreadRef) -> Option<&Task> {
        let tasks = self.tasks.tasks();
        tasks.executed_by(thread).or_else(|| tasks.planned_by(thread))
    }

    /// `event` may have ended a turn of a chat of the operator's or a bot's own while they looked
    /// elsewhere: what it said is that chat's entry, which its row shows as a dot in place of the inbox. What
    /// the agent of a ticket says is the ticket's, but for its answer to a message they wrote in its chat.
    pub(super) fn tell_replied(&self, thread: &ThreadRef, event: &ThreadEvent, cx: &mut Context<Self>) {
        if !matches!(event, ThreadEvent::TurnEnded { .. }) || self.looks_at_chat(&thread.id, cx) {
            return;
        }
        let Some(runner) = self.runners.get(&thread.id).map(|runner| runner.read(cx)) else { return };
        // What it asks stays its chat's entry until it's answered.
        if runner.quiet_end() || runner.asks_operator() {
            return;
        }
        let ending = runner.turn_ending();
        let answers_ticket = || {
            let tasks = self.tasks.tasks();
            ending.to_operator
                && tasks.ticket_of(thread).is_some()
                && ar_tasks::sync::stalled(tasks, thread, event).is_none()
        };
        let told = self.bot_of_thread(&thread.id).is_some()
            || self.threads_bot(thread, cx).is_none() && (self.is_user_chat(thread, cx) || answers_ticket());
        if told {
            let said = ending.reply.clone().unwrap_or_default();
            self.tell_of_chat(thread, What::Replied, said, cx);
        }
    }

    /// The agent of `thread` failed: news of its chat, unless that's on screen or a ticket has the
    /// news. A bot's own is told either way, as its notices may be lost with the turn.
    pub(super) fn tell_chat_failed(&self, thread: &ThreadRef, error: String, cx: &mut Context<Self>) {
        let own = || {
            self.threads_bot(thread, cx).is_none()
                && self.told_ticket(thread).is_none()
                && (self.is_user_chat(thread, cx) || self.tasks.tasks().ticket_of(thread).is_some())
                && !self.looks_at_chat(&thread.id, cx)
        };
        if self.bot_of_thread(&thread.id).is_some() || own() {
            self.tell_of_chat(thread, What::Failed, error, cx);
        }
    }

    /// The agent of `thread` stopped without completing `task`, or failed: that's the ticket's news.
    pub(super) fn tell_of_agent(
        &self,
        task: TaskId,
        thread: &ThreadRef,
        what: What,
        excerpt: String,
        cx: &mut Context<Self>,
    ) {
        self.tell_inbox(Subject::Ticket(task), what, Actor::Agent { thread: thread.clone() }, excerpt, cx);
    }

    /// The agent of `thread` stopped without completing `task`, with what it said last.
    pub(super) fn tell_stopped(&self, task: TaskId, thread: &ThreadRef, cx: &mut Context<Self>) {
        let runner = self.runners.get(&thread.id).map(|runner| runner.read(cx));
        let said = runner.and_then(|runner| runner.transcript.last_reply()).map_or_default(str::to_owned);
        self.tell_of_agent(task, thread, What::Stopped, said, cx);
    }

    /// `bot` can't take what its workers ask: an entry of its own chat.
    pub(super) fn tell_of_bot(&self, bot: &Bot, what: What, excerpt: String, cx: &mut Context<Self>) {
        self.tell_inbox(Subject::Thread(bot.thread.clone()), what, Actor::Bot { id: bot.id.clone() }, excerpt, cx);
    }

    /// The entry of `subject` as it's stored, also one that was deleted.
    fn stored_entry(subject: &Subject) -> Option<InboxEntry> {
        data::database().read(|read| read.get::<InboxEntry>(&subject.to_string())).unwrap_or_else(|err| {
            tracing::error!("Could not read the inbox: {err}");
            None
        })
    }

    /// Nothing `subject`'s agent asked waits any more: `dealt_with`, or cut short.
    pub(super) fn settle_entry(&self, subject: &Subject, dealt_with: bool, cx: &mut Context<Self>) {
        if Self::stored_entry(subject).is_some() {
            self.inbox_says(&InboxAction::Settled { subject: subject.clone(), dealt_with }, cx);
        }
    }

    /// The agent of `thread` is at work again: that it stopped or failed is over for its ticket. In a chat
    /// without one, a failure stays until it's seen, as the reply that comes next isn't in the inbox.
    pub(super) fn agent_goes_on(&self, thread: &ThreadRef, cx: &mut Context<Self>) {
        let tasks = self.tasks.tasks();
        let Some(task) = tasks.executed_by(thread).or_else(|| tasks.planned_by(thread)) else { return };
        let subject = Subject::Ticket(task.id);
        let over = |entry: InboxEntry| entry.unread && matches!(entry.what, What::Stopped | What::Failed);
        if Self::stored_entry(&subject).is_some_and(over) {
            self.settle_entry(&subject, true, cx);
        }
    }

    /// The bots `able`, by id, take what their workers ask, also those that couldn't.
    pub(super) fn settle_available(&self, able: &[String], cx: &mut Context<Self>) {
        for bot in self.bots.iter().filter(|bot| able.contains(&bot.id)) {
            let subject = Subject::Thread(bot.thread.clone());
            if Self::stored_entry(&subject)
                .is_some_and(|entry| entry.what == What::Unavailable && !entry.waits.is_empty())
            {
                self.settle_entry(&subject, true, cx);
            }
        }
    }

    /// The chat of an entry, by its thread's id: the operator's, or a bot's own.
    fn entry_thread(&self, id: &str, cx: &App) -> Option<ThreadRef> {
        let repo = match self.runners.get(id) {
            Some(runner) => runner.read(cx).cwd().to_path_buf(),
            None => match self.bot_of_thread(id) {
                Some(bot) => self.bot_store.home(&bot.id),
                None => self.workspace.chat(id)?.0.to_path_buf(),
            },
        };
        Some(ThreadRef { repo, id: id.to_owned() })
    }

    /// What the chat of an entry is called: the bot whose own it is, or its title.
    fn entry_chat_title(&self, id: &str) -> Option<String> {
        match self.bot_of_thread(id) {
            Some(bot) => Some(bot.name.clone()),
            None => self.workspace.chat(id).map(|(_, meta)| meta.title.clone()),
        }
    }

    /// Closes the entry open if it's a chat that works for a bot now.
    pub(super) fn leave_bots_thread_in_inbox(&mut self, cx: &mut Context<Self>) {
        if let Some(Subject::Thread(id)) = self.open_entry_subject()
            && let Some(thread) = self.entry_thread(&id, cx)
            && self.threads_bot(&thread, cx).is_some()
        {
            self.close_entry(cx);
        }
    }

    /// The chat open from the list, while the keys are in it and not in the list.
    pub(super) fn entry_chat_with_keys(&self, window: &Window) -> Option<&Entity<ChatView>> {
        let chat = matches!(self.page_on_top(), Some(PageStep::Thread(_))) && self.on_entry();
        (chat && !self.inbox.focus.is_focused(window)).then(|| self.visible_chat()).flatten()
    }

    // ---- opening ----

    /// The page of `entry`: its plan's document, its pull request, its ticket or its chat.
    fn entry_page(&self, entry: &InboxEntry, cx: &App) -> Option<PageStep> {
        Some(match (&entry.subject, &entry.place) {
            (Subject::Ticket(id), Some(Place::Plan(_))) => {
                self.plan_key(*id).map_or_else(|| trail::ticket(*id), |key| PageStep::Document { key })
            }
            (Subject::Ticket(id), _) => trail::ticket(*id),
            (Subject::PullRequest(id), _) => trail::pull_request(*id),
            (Subject::Thread(id), _) => PageStep::Thread(trail::chat_ref(&self.entry_thread(id, cx)?)),
            (Subject::Post(id), _) => trail::post(*id),
        })
    }

    /// Opens the entry of `subject` beside the list, at what it's about. The keys stay with the list.
    pub(super) fn open_entry(&mut self, subject: &Subject, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.inbox_entry(subject, cx) else { return };
        let Some(page) = self.entry_page(&entry, cx) else { return };
        self.show_rail(Rail::Inbox, cx);
        self.sidebar.inbox = Some(subject.to_string());
        self.trails.back_to(Rail::Inbox, 0);
        self.trails.open(Rail::Inbox, &SectionPage::Plain, page);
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
            (Subject::Post(id), Some(Place::Reply(n))) => self.show_post_reply(*id, *n),
            (Subject::Thread(id), _) => {
                if let Some(chat) = self.chats.get(id) {
                    let latest = entry.unread && matches!(entry.what, What::Replied | What::Failed);
                    chat.update(cx, if latest { ChatView::show_latest } else { ChatView::show_asked });
                }
            }
            _ => {}
        }
        if let Some(at) = self.inbox_entries(cx).position(|entry| entry.subject == *subject) {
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
            // Only the inbox has it, and it was deleted there.
            Subject::Post(_) => return,
            Subject::Thread(id) => {
                if let Some(thread) = self.entry_thread(id, cx) {
                    self.open_linked_thread(&thread, window, cx);
                }
                return;
            }
        };
        self.open_fresh(step, window, cx);
    }

    /// Closes the entry open if it's a chat whose reply took its place, which the inbox doesn't list.
    pub(super) fn leave_reply_in_inbox(&mut self, cx: &mut Context<Self>) {
        if self.on_entry()
            && let Some(open @ Subject::Thread(_)) = self.open_entry_subject()
            && self.inbox_entry(&open, cx).is_none()
            && Self::stored_entry(&open).is_some_and(|entry| entry.is_chat_reply())
        {
            self.close_entry(cx);
        }
    }

    /// Shows the section from the rail, as it was left. News that came about the entry open since opens
    /// it again, at what's new.
    pub(super) fn show_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Not while it's on screen, where the operator may be in that chat.
        let arrives = self.rail() != Rail::Inbox;
        self.show_rail(Rail::Inbox, cx);
        if arrives {
            self.leave_reply_in_inbox(cx);
        }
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
        let entries: Vec<Subject> = self.inbox_entries(cx).map(|entry| entry.subject.clone()).collect();
        let Some(last) = entries.len().checked_sub(1) else { return };
        let open = self.open_entry_subject();
        let to = match open.as_ref().and_then(|open| entries.iter().position(|entry| entry == open)) {
            Some(at) => at.saturating_add_signed(step).min(last),
            None if step > 0 => 0,
            None => last,
        };
        let subject = entries[to].clone();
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
        let unread: Vec<Subject> =
            self.inbox_entries(cx).filter(|entry| entry.unread).map(|entry| entry.subject.clone()).collect();
        if unread.is_empty() {
            return;
        }
        ran(Command::InboxReadAll, how);
        self.inbox.kept_unread = None;
        self.inbox_action(&InboxAction::ReadAll(unread), cx);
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
            self.inbox_entries(cx).filter(|entry| !entry.unread).map(|entry| entry.subject.clone()).collect();
        if read.is_empty() {
            return;
        }
        ran(Command::InboxDeleteRead, how);
        self.inbox_action(&InboxAction::DeleteRead(read.clone()), cx);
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
        let entries: Vec<InboxEntry> = self.inbox_entries(cx).cloned().collect();
        let open = self.open_entry_subject();
        // The keyboard's ring, which a click doesn't bring.
        let focused = self.inbox.focus.is_focused(window) && window.last_input_was_keyboard();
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
            .overflow_y_scroll()
            .track_scroll(scroll)
            .children(rows);
        v_flex()
            .size_full()
            .track_focus(&self.inbox.focus)
            .on_key_down(cx.listener(Self::inbox_key))
            .child(sidebar_heading("Inbox", Some(self.inbox_menu_button(cx)), cx))
            .child(div().flex_1().min_h_0().w_full().child(self.inbox.keep.column(scroll, list)))
            .into_any_element()
    }

    fn inbox_menu_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let (all, unread) = (self.inbox_entries(cx).count(), self.inbox_unread(cx));
        let (none_unread, none_read) = (unread == 0, unread == all);
        heading_button("inbox-menu", IconName::Ellipsis, "Inbox actions")
            .disabled(all == 0)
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
                Of { mark: mark(status_icon(task.status, cx)), key: Some(task.key()), title: task.title.clone() }
            }
            Subject::PullRequest(id) => {
                let review = tasks.review(*id)?;
                let state = crate::ui::pull_request::state_icon(review, cx);
                Of { mark: mark(state), key: Some(review.key()), title: review.title.clone() }
            }
            Subject::Thread(id) => {
                let title = self.entry_chat_title(id)?;
                Of { mark: mark((IconName::Chat, cx.theme().muted_foreground)), key: None, title }
            }
            Subject::Post(id) => {
                let title = self.inbox_title(*id, cx)?;
                Of { mark: mark((IconName::ChatText, cx.theme().muted_foreground)), key: None, title }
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
        let Of { mark, key, title } = self.entry_of(&entry.subject, cx)?;
        let said = SharedString::from(words(entry, self.entry_actor(entry).as_deref()));
        let (subject, unread) = (entry.subject.clone(), entry.unread);
        let named = key.as_ref().map_or_else(|| title.clone(), |key| format!("{key} {title}"));
        let name = SharedString::from(format!("{named}{}", if unread { ", unread" } else { "" }));
        let view = cx.weak_entity();
        let menu_of = subject.clone();
        // Its title leads, with where it stands at the end; then its key and what happened.
        let mut row = SidebarRow::new(SharedString::from(format!("inbox-{subject}")), title)
            .selected(open)
            .unread(unread)
            .keys_in_list()
            .trailing(mark)
            .detail(key.map_or_else(|| said.to_string(), |key| format!("{key} · {said}")))
            .time(relative_time(now(), entry.at));
        if let Some(by) = &entry.by {
            row = row.leading(self.actor_avatar(by, IconSize::Lg, cx));
        }
        if entry.private {
            row = row.detail_trailing(private_lock(&format!("entry-{}", entry.subject), cx));
        }
        let row = row
            .build(cx)
            .aria_label(name)
            .aria_description(said)
            .keys_here(open && focused, cx)
            .on_click(cx.listener(move |this, _, window, cx| this.open_entry(&subject, window, cx)))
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
        let (title, hint) = if self.inbox_entries(cx).next().is_none() {
            ("Nothing new", "Questions, plans, reviews and news from your agents show up here.")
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
            title: String::new(),
            what: What::Mentioned,
            by: Some(Actor::Bot { id: "hubie".into() }),
            excerpt: "Which one?".into(),
            place: None,
            at: 1,
            unread,
            n,
            deleted: false,
            private: false,
            waits: Vec::new(),
        }
    }

    fn inbox(entries: Vec<InboxEntry>) -> Inbox {
        let unread = entries.iter().filter(|entry| entry.unread).count();
        Inbox { entries, unread, ..Inbox::default() }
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
    fn a_chats_reply_is_its_rows_dot_and_no_entry_listed() {
        let of = |subject, what, unread| InboxEntry { subject, what, ..entry(1, 1, unread) };
        let thread = |id: &str| Subject::Thread(id.into());
        let entries = [
            of(thread("replied"), What::Replied, true),
            of(thread("read"), What::Replied, false),
            of(thread("asks"), What::Asks, true),
            of(thread("failed"), What::Failed, true),
            of(thread("hubie"), What::Unavailable, true),
            // A ticket's agent, whose chat has no row to say it.
            of(thread("worker"), What::Replied, true),
            of(Subject::Post(BotPostId(3)), What::Replied, true),
            entry(1, 1, true),
        ];
        let listed: Vec<String> =
            listed(&entries, |id| id != "worker").map(|entry| entry.subject.to_string()).collect();
        let kept = ["thread:asks", "thread:failed", "thread:hubie", "thread:worker", "post:bp3", "ticket:t1"];
        assert_eq!(listed, kept);
        // What the inbox lists has no dot too.
        let dots = ["replied", "read", "asks", "failed", "hubie", "other"].map(|id| replied_unseen(&entries, id));
        assert_eq!(dots, [true, false, false, false, false, false]);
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
        let after = |id| after_delete(entries.iter(), &Subject::Ticket(TaskId(id)));
        assert_eq!(after(1), Some(Subject::Ticket(TaskId(2))));
        assert_eq!(after(3), Some(Subject::Ticket(TaskId(2))));
        assert_eq!(after(9), None);
        assert_eq!(after_delete(entries[..1].iter(), &entries[0].subject), None);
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
        assert_eq!(said(What::Asks, hubie, "Which color?"), "Asks you: Which color?");
        assert_eq!(said(What::AsksToUse { tool: "Bash".into() }, hubie, "cargo test"), "Asks to use Bash: cargo test");
        assert_eq!(said(What::Stopped, hubie, ""), "Agent stopped");
        assert_eq!(said(What::Failed, hubie, "Overloaded"), "Agent failed: Overloaded");
        assert_eq!(said(What::Replied, hubie, "It's blue"), "Replied: It's blue");
        assert_eq!(said(What::Replied, None, ""), "Finished");
        assert_eq!(said(What::Posted { kind: PostKind::Update }, hubie, "Two invoices"), "Hubie · Update");
        let on_post = InboxEntry { subject: Subject::Post(BotPostId(3)), ..entry(1, 1, true) };
        let on_post = InboxEntry { what: What::Replied, excerpt: "By Friday".into(), ..on_post };
        assert_eq!(words(&on_post, hubie), "Hubie replied: By Friday");
        assert_eq!(said(What::Unavailable, hubie, "Codex is disabled"), "Codex is disabled");
    }
}
