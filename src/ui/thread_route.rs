//! Where a link to a thread leads. The operator never comes across a bot's
//! threads: a link to one opens its ticket, a bot's own chat opens as that
//! bot, and only the operator's threads open as chats. Every link to a thread
//! goes through here ([`WorkspaceView::open_linked_thread`]); the ways into
//! a bot's thread are its ticket's menu and, without a ticket, the pill of the bot's sessions
//! (`worker_view`).

use gpui::{App, Context, Window};

use super::hover_card::Target;
use super::workspace::WorkspaceView;
use ar_store::threads::Participants;
use ar_tasks::participants::bot_of;
use ar_tasks::{TaskId, Tasks, ThreadRef};

/// What a link to a thread opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Route {
    /// A bot's own chat: the bot, by id.
    Bot(String),
    /// The ticket a bot's thread works on.
    Ticket(TaskId),
    /// The thread, the operator's.
    Thread,
}

/// Where a link to `thread` with `participants` (none when it's gone) leads:
/// `home` is the bot whose own chat it is. None when there's nothing to open.
fn route(thread: &ThreadRef, participants: Option<&Participants>, home: Option<&str>, tasks: &Tasks) -> Option<Route> {
    if let Some(bot) = home {
        return Some(Route::Bot(bot.to_owned()));
    }
    match participants {
        Some(participants) if bot_of(participants, false).is_none() => Some(Route::Thread),
        _ => tasks.ticket_of(thread).map(|task| Route::Ticket(task.id)),
    }
}

impl WorkspaceView {
    /// Where a link to `thread` leads; none when it leads nowhere, and is drawn as plain text.
    pub(crate) fn thread_route(&self, thread: &ThreadRef, cx: &App) -> Option<Route> {
        let home = self.bot_of_thread(&thread.id).map(|bot| bot.id.as_str());
        // A deleted bot's chat isn't a worker: it opens nowhere.
        if self.deleted_bots.iter().any(|bot| bot.thread == thread.id) {
            return None;
        }
        route(thread, self.thread_participants(&thread.repo, &thread.id, cx), home, self.tasks.tasks())
            .filter(|route| *route != Route::Thread || self.workspace.has_chats(&thread.repo))
    }

    /// What a link to `thread` shows on hover: what it opens.
    pub(crate) fn thread_target(&self, thread: &ThreadRef, cx: &App) -> Option<Target> {
        Some(match self.thread_route(thread, cx)? {
            Route::Ticket(id) => Target::Ticket(id),
            Route::Bot(_) | Route::Thread => Target::Thread(thread.clone()),
        })
    }

    /// Opens what a link to `thread` leads to; whether it leads anywhere.
    pub(crate) fn open_linked_thread(
        &mut self,
        thread: &ThreadRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(route) = self.thread_route(thread, cx) else {
            tracing::info!(thread = %thread.id, "A link to a thread has nothing to open");
            return false;
        };
        match route {
            Route::Bot(id) => self.open_bot(&id, window, cx),
            Route::Ticket(id) => Self::open_ticket_here(id, window, cx),
            Route::Thread => self.open_thread(&thread.repo, &thread.id, window, cx),
        }
        true
    }

    /// Opens ticket `id` as a link to it does: beside the chat on screen, else on its page.
    pub(super) fn open_ticket_here(id: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.entity();
        // After this update: the chat it opens beside reads the workspace.
        window.defer(cx, move |window, cx| {
            super::chat::open_target_here(&workspace, &Target::Ticket(id), window, cx);
        });
    }

    /// Lets go of the operator's places in threads that are a bot's now, their
    /// tickets having been reassigned: another chat opens where one was open,
    /// and none stays marked unread.
    pub(super) fn leave_bots_threads(&mut self, cx: &mut Context<Self>) {
        let unread: Vec<ThreadRef> = super::places::store().read(|state| {
            let threads = state.unread_threads.iter();
            threads
                .flat_map(|(repo, ids)| ids.iter().map(|id| ThreadRef { repo: repo.clone(), id: id.clone() }))
                .collect()
        });
        let unread: Vec<ThreadRef> =
            unread.into_iter().filter(|thread| self.threads_bot(thread, cx).is_some()).collect();
        if !unread.is_empty() {
            super::places::store().update(|state| {
                for thread in &unread {
                    if let Some(ids) = state.unread_threads.get_mut(&thread.repo) {
                        ids.remove(&thread.id);
                    }
                }
                state.unread_threads.retain(|_, ids| !ids.is_empty());
            });
        }
        if !self.open_bots_threads(cx).is_empty() {
            let (window, view) = (self.window, cx.weak_entity());
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        // Placing the next chat closes a repo's settings, which may be on screen.
                        let settings = this.repo_settings.take();
                        for thread in this.open_bots_threads(cx) {
                            this.close_thread(&thread, window, cx);
                        }
                        this.repo_settings = settings;
                    });
                });
            });
        }
    }

    /// The threads open as chats that are a bot's.
    fn open_bots_threads(&self, cx: &App) -> Vec<ThreadRef> {
        let open = self.open.iter().map(|(repo, id)| ThreadRef { repo: repo.clone(), id: id.clone() });
        open.filter(|thread| self.threads_bot(thread, cx).is_some()).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ar_store::threads::Participant;
    use ar_tasks::{NewTask, Op, Role, Status};

    use super::*;

    fn thread(id: &str) -> ThreadRef {
        ThreadRef { repo: PathBuf::from("/work/demo"), id: id.into() }
    }

    #[test]
    fn a_link_to_a_thread_opens_what_the_operator_may_come_across() {
        let mut tasks = Tasks::default();
        let new = NewTask { title: "Work".into(), ready: true, ..NewTask::default() };
        let id = tasks.apply(&Role::Operator, Op::Create(new), 1).unwrap().created.unwrap();
        tasks.apply(&Role::App, Op::StartPlanning { id, thread: thread("planner") }, 2).unwrap();
        tasks.apply(&Role::App, Op::Attach { id, thread: thread("worker"), executing: true }, 3).unwrap();
        let bots = Participants::started_by(Participant::Bot("hubie".into()));
        let mine = Participants::started_by(Participant::Operator);

        // A bot's worker and planner lead to their ticket, also once it's closed.
        for name in ["worker", "planner"] {
            assert_eq!(route(&thread(name), Some(&bots), None, &tasks), Some(Route::Ticket(id)), "{name}");
        }
        tasks.apply(&Role::Operator, Op::SetStatus { id, status: Status::Cancelled, comment: None }, 4).unwrap();
        assert_eq!(route(&thread("worker"), Some(&bots), None, &tasks), Some(Route::Ticket(id)));
        // With no ticket left, nowhere; nor does a thread that's gone.
        assert_eq!(route(&thread("stray"), Some(&bots), None, &tasks), None);
        assert_eq!(route(&thread("stray"), None, None, &tasks), None);
        // The operator's open, a ticket's among them; a bot's own chat opens as the bot.
        assert_eq!(route(&thread("worker"), Some(&mine), None, &tasks), Some(Route::Thread));
        assert_eq!(route(&thread("chat"), Some(&Participants::default()), None, &tasks), Some(Route::Thread));
        assert_eq!(route(&thread("home"), Some(&mine), Some("hubie"), &tasks), Some(Route::Bot("hubie".into())));

        tasks.apply(&Role::Operator, Op::Delete { id, with_subtasks: false }, 5).unwrap();
        assert_eq!(route(&thread("worker"), Some(&bots), None, &tasks), None);
    }
}
