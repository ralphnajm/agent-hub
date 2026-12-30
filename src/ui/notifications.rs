//! Unseen thread activity and desktop notifications. What a thread asks and an
//! agent that stopped or failed notify the operator here; news about tickets and
//! pull requests comes from the inbox (`inbox.rs`). Ordinary turns mark the
//! thread unread for the operator, whose it is. A bot's threads do neither:
//! what they ask and say is the bot's to hear.

use std::collections::HashMap;
use std::path::Path;

use gpui::{
    App, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::notification::{Notification, NotificationType};
use gpui_component::{ActiveTheme as _, WindowExt as _};

use ar_agents::Prompt;
use ar_agents::delivery::{BotNotice, NoticeKind, Origin};
use ar_agents::transcript::{Item, ToolStatus};
use ar_store::threads::Participants;
use ar_store::ui_state::PageStep;
use ar_tasks::events::InThread;
use ar_tasks::inbox::Subject;
use ar_tasks::{Actor, Party, TaskId, ThreadRef, sync::ThreadEvent};

use super::board::Rail;
use super::requests::Routed;
use super::thread_route::Route;
use super::trail;
use super::workspace::WorkspaceView;
use crate::runner::ThreadRunner;

/// Shows `note` in the window the user is in, for code that has no window of its
/// own at hand; it appears once the update in progress is done.
pub(super) fn toast(note: Notification, cx: &mut App) {
    cx.defer(move |cx| {
        let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
        let _ = window.update(cx, |_, window, cx| window.push_notification(note, cx));
    });
}

/// A short success message that also exposes its outcome to assistive technology.
pub(super) fn success_status(message: impl Into<SharedString>) -> Notification {
    let message = message.into();
    Notification::new().with_type(NotificationType::Success).content(move |_, _, cx| {
        use super::sizes::{SizeExt as _, Text};
        div()
            .id("success-status")
            .role(gpui::Role::Status)
            .aria_label(message.clone())
            .text(Text::Sm, cx)
            .child(message.clone())
            .into_any_element()
    })
}

pub(super) fn unread_dot(cx: &App) -> impl IntoElement {
    div().size(px(6.)).flex_none().rounded_full().bg(cx.theme().primary)
}

fn thread_unread(repo: &Path, id: &str) -> bool {
    super::places::store().read(|state| state.unread_threads.get(repo).is_some_and(|ids| ids.contains(id)))
}

fn unread_for_user(participants: Option<&Participants>, unread: bool) -> bool {
    unread && participants.is_some_and(Participants::has_operator)
}

/// What a desktop notification opens when it's clicked.
pub(super) enum Opens {
    Thread(ThreadRef),
    Task(TaskId),
    /// An entry of the inbox.
    Entry(Subject),
}

/// What the agent asks in a prompt, in its notification.
fn prompt_reason(prompt: Option<&Prompt>) -> &'static str {
    match prompt {
        Some(Prompt::Questions { .. }) => "The agent has a question",
        None => "The agent is waiting for permission",
    }
}

impl WorkspaceView {
    /// Who takes part in thread `id` of `repo`, as its runner or its saved record has it.
    pub(super) fn thread_participants<'a>(&'a self, repo: &Path, id: &str, cx: &'a App) -> Option<&'a Participants> {
        self.runners
            .get(id)
            .map(|runner| runner.read(cx).participants())
            .or_else(|| self.workspace.thread(repo, id).map(|meta| &meta.participants))
    }

    pub(super) fn thread_unread_for_user(&self, repo: &Path, id: &str, cx: &App) -> bool {
        unread_for_user(self.thread_participants(repo, id, cx), thread_unread(repo, id))
    }

    pub(super) fn conversation_rail_count(&self, cx: &App) -> usize {
        let (chats, bots) = super::places::store().read(|state| {
            let mut chats = 0;
            let mut bots = 0;
            for (repo, ids) in &state.unread_threads {
                for id in ids {
                    if !unread_for_user(self.thread_participants(repo, id, cx), true) {
                        continue;
                    }
                    if self.bot_of_thread(id).is_some() {
                        bots += 1;
                    } else if self.workspace.has_chats(repo) {
                        chats += 1;
                    }
                }
            }
            (chats, bots)
        });
        chats + if bots > 0 { bots } else { self.bots_needing_operator(cx) }
    }

    /// The chat on screen: the section's own, unless a page covers it, or a bot's thread read over
    /// another page. One that's covered goes unread, and its notifications show.
    pub(super) fn visible_chat(&self) -> Option<&gpui::Entity<super::chat::ChatView>> {
        match self.page_on_top() {
            Some(PageStep::Thread(chat)) => self.chats.get(&chat.id),
            Some(_) => None,
            None => self.section_chat(),
        }
    }

    /// The chat Conversations shows by itself, whatever is open over it.
    pub(super) fn section_chat(&self) -> Option<&gpui::Entity<super::chat::ChatView>> {
        if self.rail() != Rail::Conversations || self.sidebar.history_open {
            return None;
        }
        if !self.bot_side() {
            return self.repo_settings.is_none().then(|| self.active_chat()).flatten();
        }
        if self.bot_form.is_some() || self.bot_settings.is_some() {
            return None;
        }
        let bot = self.open_bot_id.as_ref().and_then(|id| self.bots.iter().find(|bot| &bot.id == id))?;
        self.chats.get(&bot.thread)
    }

    fn visible_thread<'a>(&'a self, cx: &'a App) -> Option<&'a ThreadRunner> {
        Some(self.visible_chat()?.read(cx).runner().read(cx))
    }

    pub(super) fn clear_visible_unread(&self, cx: &App) {
        let Some(thread) = self.visible_thread(cx) else { return };
        if thread_unread(thread.cwd(), thread.id()) {
            super::places::store().update(|state| {
                if let Some(ids) = state.unread_threads.get_mut(thread.cwd()) {
                    ids.remove(thread.id());
                    if ids.is_empty() {
                        state.unread_threads.remove(thread.cwd());
                    }
                }
            });
        }
    }

    pub(super) fn thread_prompt(
        &mut self,
        runner: &gpui::Entity<ThreadRunner>,
        index: usize,
        requests: &mut HashMap<usize, String>,
        cx: &mut Context<Self>,
    ) {
        let entity = runner;
        let runner = runner.read(cx);
        let Some(Item::Tool(tool)) = runner.transcript.items.get(index) else {
            requests.retain(|at, _| *at < runner.transcript.items.len());
            return;
        };
        let ToolStatus::Asking(request) = &tool.status else {
            requests.remove(&index);
            return;
        };
        if requests.get(&index) == Some(&request.id) {
            return;
        }
        requests.insert(index, request.id.clone());
        let request = request.clone();
        let thread = ThreadRef { repo: runner.cwd().into(), id: runner.id().into() };
        // Here, once per request: `tell_request` is called again as whom it asks changes.
        let asks = match &request.prompt {
            Some(Prompt::Questions { questions }) => {
                InThread::Question(questions.first().map_or("", |first| first.question.as_str()))
            }
            None => InThread::Permission(&request.tool),
        };
        self.thread_happened(&thread, asks, cx);
        self.tell_request(entity, &thread, &request, cx);
    }

    pub(super) fn tell_request(
        &mut self,
        runner: &gpui::Entity<ThreadRunner>,
        thread: &ThreadRef,
        request: &ar_agents::PermissionRequest,
        cx: &mut Context<Self>,
    ) {
        let reason = prompt_reason(request.prompt.as_ref());
        // Whom it went to, or will, isn't told of it twice.
        let bot_thread = match self.route_request(runner, thread, request, cx) {
            Routed::HandedOver => return,
            Routed::Bot { thread } => Some(thread),
            Routed::Waits { bot } => {
                let bot = bot.and_then(|id| self.bots.iter().find(|bot| bot.id == id)).cloned();
                if let Some(bot) = &bot {
                    self.tell_unavailable(&bot.id, cx);
                }
                bot.map(|bot| bot.thread)
            }
            Routed::Operator => {
                self.mark_unread(thread, cx);
                if !self.thread_visible(thread, cx) {
                    let title = self.thread_title(thread);
                    self.desktop_notify(title, reason.to_owned(), Opens::Thread(thread.clone()), cx);
                }
                None
            }
        };
        self.thread_asking(thread, bot_thread.as_deref(), cx);
    }

    /// The error the conversation of `thread` ends in, if it does.
    pub(super) fn ended_in_error(&self, thread: &ThreadRef, cx: &App) -> Option<String> {
        match self.runners.get(&thread.id)?.read(cx).transcript.items.last()? {
            Item::Error { text, .. } => Some(text.clone()),
            _ => None,
        }
    }

    /// Marks `thread` unread when its turn ended, failed or stopped
    /// unexpectedly; that's no desktop notification.
    pub(super) fn thread_event_unread(&mut self, thread: &ThreadRef, event: &ThreadEvent, cx: &mut Context<Self>) {
        let unread = match event {
            ThreadEvent::TurnEnded { .. } => {
                !self.runners.get(&thread.id).is_some_and(|runner| runner.read(cx).quiet_end())
            }
            ThreadEvent::Failed { .. } => true,
            ThreadEvent::Interrupted => self.ended_in_error(thread, cx).is_some(),
            _ => false,
        };
        if unread {
            self.mark_unread(thread, cx);
        }
    }

    /// Tells the operator the agent of `thread` stopped without completing
    /// its task: the thread is unread, and the task newly needs them.
    pub(super) fn notify_stalled(&mut self, thread: &ThreadRef, cx: &mut Context<Self>) {
        self.mark_unread(thread, cx);
        let Some(task) = self.tasks.tasks().executed_by(thread) else { return };
        self.notify_task(task.id, "The agent stopped without completing it", cx);
    }

    /// Tells the operator something about `bot`, such as what it did to its own settings: a
    /// desktop notification that opens the bot's thread (`home` is its folder).
    pub(super) fn notify_bot_change(
        &mut self,
        bot: &ar_store::bots::Bot,
        home: std::path::PathBuf,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let thread = ThreadRef { repo: home, id: bot.thread.clone() };
        self.desktop_notify(bot.name.clone(), text.to_owned(), Opens::Thread(thread), cx);
    }

    pub(super) fn notify_task(&mut self, id: TaskId, reason: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(task) = self.tasks.tasks().get(id)
            && !self.task_visible(id)
        {
            self.desktop_notify(format!("{}: {}", task.key(), task.title), reason.into(), Opens::Task(id), cx);
        }
    }

    fn thread_visible(&self, thread: &ThreadRef, cx: &App) -> bool {
        self.visible_thread(cx).is_some_and(|runner| runner.cwd() == thread.repo && runner.id() == thread.id)
    }

    /// Records new activity for participating operators when the thread is out of view.
    fn mark_unread(&self, thread: &ThreadRef, cx: &mut Context<Self>) {
        if self.thread_visible(thread, cx)
            || !unread_for_user(self.thread_participants(&thread.repo, &thread.id, cx), true)
        {
            return;
        }
        super::places::store().update(|state| {
            state.unread_threads.entry(thread.repo.clone()).or_default().insert(thread.id.clone());
        });
        cx.notify();
    }

    fn thread_title(&self, thread: &ThreadRef) -> String {
        self.workspace
            .thread(&thread.repo, &thread.id)
            .map_or_else(|| "Agent Hub".to_owned(), |meta| meta.title.clone())
    }

    /// Tells each bot of the tickets newly assigned to it by someone else, as
    /// the operator is of theirs: from what the tasks hold, whichever way
    /// they came to.
    pub(super) fn notify_bot_assignments(&mut self, cx: &mut Context<Self>) {
        let now = ar_tasks::sync::bot_assignments(self.tasks.tasks());
        if now == self.bot_assignments {
            return;
        }
        let new = ar_tasks::sync::new_bot_assignments(&self.bot_assignments, &now, |id| self.tasks.history(id));
        self.bot_assignments = now;
        for (id, bot, by) in new {
            let Some(task) = self.tasks.tasks().get(id) else { continue };
            let by = match &by {
                Actor::Bot { id } => self.bot_name(id),
                Actor::Operator => "the operator".to_owned(),
                Actor::Person { id } => self.party_name(&Party::Person { id: id.clone() }),
                Actor::Agent { thread } => format!("the agent of thread {}", thread.id),
                Actor::App => "Agent Hub".to_owned(),
                Actor::Host { host } => host.label().to_owned(),
            };
            let text = ar_tasks::sync::assigned_notice(task, &by);
            let card = self.task_card(id, text.clone());
            let notice =
                BotNotice { group: task.known_key(), origin: Origin::Task, card, kind: NoticeKind::Assigned(text) };
            self.queue_bot_notice(&bot, notice, cx);
        }
    }

    /// Whether the user is looking at task `id`'s page.
    fn task_visible(&self, id: TaskId) -> bool {
        self.ticket_on_top() == Some(id)
    }

    /// Shows a desktop notification, if the settings have them, which opens
    /// what it's about when clicked.
    pub(super) fn desktop_notify(&mut self, title: String, reason: String, opens: Opens, cx: &mut Context<Self>) {
        if !super::settings::store().read(|settings| settings.general.desktop_notifications) {
            return;
        }
        tracing::info!("Desktop notification: {title}: {reason}");
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let opened = cx.background_spawn(desktop_notification(title, reason)).await;
            if opened {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| match opens {
                        Opens::Thread(thread) => this.open_notification(&thread, window, cx),
                        Opens::Task(id) => {
                            // A ticket with a review requested opens on the review.
                            let review = this.open_review_of(id).map(trail::pull_request);
                            this.open_fresh(review.unwrap_or_else(|| trail::ticket(id)), window, cx);
                            cx.activate(true);
                            window.activate_window();
                        }
                        Opens::Entry(subject) => {
                            this.open_told(&subject, window, cx);
                            cx.activate(true);
                            window.activate_window();
                        }
                    });
                });
            }
        })
        .detach();
    }

    fn open_notification(&mut self, thread: &ThreadRef, window: &mut Window, cx: &mut Context<Self>) {
        let opened = match self.thread_route(thread, cx) {
            Some(Route::Ticket(id)) => {
                self.open_fresh(trail::ticket(id), window, cx);
                true
            }
            _ => self.open_linked_thread(thread, window, cx),
        };
        if opened {
            cx.activate(true);
            window.activate_window();
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn desktop_notification(title: String, reason: String) -> bool {
    use notify_rust::{Hint, Notification, get_capabilities};

    let actions = get_capabilities().is_ok_and(|caps| caps.iter().any(|cap| cap == "actions"));
    let mut notification = Notification::new();
    notification
        .appname("Agent Hub")
        .summary(&title)
        .body(&reason)
        .icon("io.github.ralphnajm.AgentHub")
        .hint(Hint::DesktopEntry("io.github.ralphnajm.AgentHub".into()));
    if actions {
        notification.action("default", "Open");
    }
    match notification.show_async().await {
        Ok(handle) if actions => {
            let opened = std::sync::atomic::AtomicBool::new(false);
            handle
                .wait_for_action_async(|action| {
                    opened.store(action.is_default_action(), std::sync::atomic::Ordering::Relaxed);
                })
                .await;
            opened.into_inner()
        }
        Ok(_) => false,
        Err(err) => {
            tracing::debug!("Couldn't show desktop notification: {err}");
            false
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
async fn desktop_notification(title: String, reason: String) -> bool {
    // The native notification APIs wait for user input synchronously.
    let (send, receive) = async_channel::bounded(1);
    let started = std::thread::Builder::new().name("desktop-notification".into()).spawn(move || {
        let opened = match notify_rust::Notification::new().appname("Agent Hub").summary(&title).body(&reason).show() {
            Ok(handle) => {
                let mut opened = false;
                let result = handle.wait_for_response(|action: &notify_rust::NotificationResponse| {
                    opened = action.is_default_action();
                });
                if let Err(err) = result {
                    tracing::debug!("Couldn't receive desktop notification action: {err}");
                }
                opened
            }
            Err(err) => {
                tracing::debug!("Couldn't show desktop notification: {err}");
                false
            }
        };
        let _ = send.try_send(opened);
    });
    started.is_ok() && receive.recv().await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use ar_store::threads::Participant;

    use super::*;

    #[test]
    fn only_the_operators_own_threads_are_unread_for_them() {
        let chat = Participants::started_by(Participant::Operator);
        let worker = Participants::started_by(Participant::Bot("hubie".into()));
        assert!(unread_for_user(Some(&chat), true));
        assert!(!unread_for_user(Some(&chat), false));
        assert!(!unread_for_user(Some(&worker), true));
        assert!(!unread_for_user(None, true));
        assert_eq!(prompt_reason(None), "The agent is waiting for permission");
    }
}
