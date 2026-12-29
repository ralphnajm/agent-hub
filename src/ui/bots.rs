//! The bots' side of Conversations: a form to make one, a bot's thread,
//! and its settings (`bot_settings.rs`). The bots are
//! listed with the chats (`conversations.rs`).

use std::path::{Path, PathBuf};

use super::notifications::toast;
use gpui::StatefulInteractiveElement as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::notification::Notification;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::board::Rail;
use super::work_state::WorkState;
use super::workspace::WorkspaceView;
use crate::agents::{self, Use};
use crate::clock::{now, now_millis};
use crate::runner::{BotLink, ContinueWith, ThreadInit, ThreadRunner};
use crate::ui::icons::{IconName, icon};
use crate::ui::models;
use crate::ui::resize_handle::{Side, pane_toggle};
use crate::ui::sizes::{BOT_AVATAR_LARGE, IconSize, SizeExt as _, Text};
use ar_agents::AgentKind;
use ar_store::bots::{Bot, NewBot, became_bot_prompt};
use ar_store::thread_data::ThreadAction;
use ar_store::threads::{Participant, TitleSource, new_thread_id};
use ar_store::ui_state::Pane;
use ar_tasks::participants::bot_of;
use ar_tasks::{AgentSpec, Role, ThreadRef};

/// A bot being made.
pub struct BotForm {
    name: Entity<InputState>,
    instructions: Entity<TextareaState>,
    /// The model the bot runs on; the default one while none is picked.
    model: Option<String>,
    /// The chat the bot is made from: it becomes the bot's thread.
    from_chat: Option<ThreadRef>,
    error: Option<String>,
    /// The id the name would get, and the variant of its look: the avatar previewed.
    look: Option<(String, u32)>,
    _name_events: Subscription,
}

/// How a new bot receives its first message, or the chat it carries on.
#[derive(Clone, Copy)]
pub(super) enum BotStart<'a> {
    Form(Option<&'a ThreadRef>),
    Tool(&'a ThreadRef),
}

/// What a thread that works for `works_for` is at, as a session of `bot`: none when it isn't
/// one of that bot's, or isn't at work.
fn session_state(works_for: Option<&str>, bot: &str, state: impl FnOnce() -> WorkState) -> Option<WorkState> {
    (works_for == Some(bot)).then(state).filter(WorkState::at_work)
}

impl WorkspaceView {
    /// The sessions of bot `id` that are at work, and what each is at: the threads that work for
    /// it (never its own chat), whatever their tickets' statuses and also without one.
    pub(super) fn bot_sessions(&self, id: &str, cx: &App) -> Vec<(ThreadRef, WorkState)> {
        let loaded = self.runners.values().filter_map(|runner| {
            let runner = runner.read(cx);
            let state = session_state(runner.works_for(), id, || Self::loaded_work_state(runner, cx))?;
            Some((ThreadRef { repo: runner.cwd().into(), id: runner.id().into() }, state))
        });
        // Since a restart, a paused one isn't loaded until something needs it.
        // Whom it works for first: every bot's row asks this of all the threads.
        let saved = self
            .workspace
            .all_threads()
            .filter(|meta| meta.participants.works_for() == Some(id) && !self.runners.contains_key(&meta.id));
        let saved = saved.filter_map(|meta| {
            let works_for = bot_of(&meta.participants, self.bot_of_thread(&meta.id).is_some());
            let state = session_state(works_for, id, || self.saved_work_state(meta, cx))?;
            Some((ThreadRef { repo: self.saved_thread_repo(&meta.id)?, id: meta.id.clone() }, state))
        });
        loaded.chain(saved).collect()
    }

    /// The repo of saved thread `id`, whose record has only the repo's key: as its ticket has
    /// it, else the one it's found in.
    fn saved_thread_repo(&self, id: &str) -> Option<PathBuf> {
        let tickets = self.tasks.tasks().all();
        let mut linked = tickets.flat_map(|task| [&task.threads.executing, &task.threads.planner]).flatten();
        if let Some(thread) = linked.find(|thread| thread.id == id) {
            return Some(thread.repo.clone());
        }
        let homes = self.bots.iter().map(|bot| self.bot_store.home(&bot.id));
        let mut repos = self.workspace.chat_repos().map(Path::to_path_buf).chain(homes);
        repos.find(|repo| self.workspace.thread(repo, id).is_some())
    }

    /// Whether bot `id` is there, and not deleted.
    pub(crate) fn has_bot(&self, id: &str) -> bool {
        self.bots.iter().any(|bot| bot.id == id)
    }

    /// The bot whose thread `thread` is, if it's one's.
    pub(crate) fn bot_of_thread(&self, thread: &str) -> Option<&Bot> {
        self.bots.iter().find(|bot| bot.thread == thread)
    }

    /// Whether Conversations shows a bot (its thread or its settings) or the bot form, in the operator's chat's place.
    pub(super) fn bot_side(&self) -> bool {
        self.bot_form.is_some() || self.bot_settings.is_some() || self.open_bot_id.is_some()
    }

    /// Shows the operator's chat again in place of the bot or the bot form.
    pub(super) fn leave_bots(&mut self, cx: &mut Context<Self>) {
        self.bot_form = None;
        self.close_bot_settings(cx);
        self.open_bot_id = None;
    }

    /// Opens the bot `id`: its thread, with the bot's role and memory.
    pub(super) fn open_bot(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.repo_settings = None;
        self.close_bot_settings(cx);
        self.restore_bot(id, window, cx);
        self.show_rail(Rail::Conversations, cx);
    }

    pub(super) fn restore_bot(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bot) = self.bots.iter().find(|bot| bot.id == id).cloned() else { return };
        self.bot_form = None;
        self.open_bot_id = Some(bot.id.clone());
        self.bot_runner(&bot, cx);
        if !self.chats.contains_key(&bot.thread) {
            self.add_chat(&bot.thread, window, cx);
        }
        cx.notify();
    }

    /// The bot's thread, run as the bot: loaded, or made, when it isn't yet.
    pub(super) fn bot_runner(&mut self, bot: &Bot, cx: &mut Context<Self>) -> Entity<ThreadRunner> {
        if let Some(runner) = self.runners.get(&bot.thread) {
            return runner.clone();
        }
        let home = self.bot_store.home(&bot.id);
        // A bot made from a chat has the chat's record, kept in the bot's home now (an older
        // one still under the chat's repo, if that's listed).
        let chat_repo = [home.clone()]
            .into_iter()
            .chain(self.workspace.repos().iter().cloned())
            .chain([self.workspace.no_repo().to_path_buf()])
            .find(|repo| self.workspace.thread(repo, &bot.thread).is_some());
        let runner = self.load_runner(chat_repo.as_deref().unwrap_or(&home), &bot.thread, cx).unwrap_or_else(|| {
            // Said to be the bot's from the start, so it never takes the default agent.
            let link = BotLink { store: self.bot_store.clone(), id: bot.id.clone() };
            let init = ThreadInit { bot: Some(link), ..ThreadInit::new(bot.thread.clone()) };
            let runner = self.add_runner(&home, init, cx);
            // A new thread of a bot whose agent is gone starts on who takes over, when it may by itself.
            let named = AgentSpec { kind: bot.agent, model: bot.model.clone(), effort: bot.effort.clone() };
            let successor = agents::successor(bot.agent, &self.agents).filter(|_| self.bot_can_take(bot));
            let models = self.catalog.read(cx).models_of(AgentKind::Hub);
            let moved = successor.and_then(|_| agents::moved(&named, models, Use::Chat).ok());
            let spec = moved.unwrap_or(named);
            runner.update(cx, |runner, _| runner.choose(spec.kind, spec.model, spec.effort));
            runner
        });
        let link = BotLink { store: self.bot_store.clone(), id: bot.id.clone() };
        // The runner is the bot's from the start (`add_runner`), unless the bot is newer than
        // the list of them. The operator talks to the bot in its thread; the bot's own agent
        // is the other end.
        runner.update(cx, |runner, cx| {
            runner.bot = Some(link);
            runner.begin(Participant::Operator, cx);
        });
        runner
    }

    pub(super) fn open_bot_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_bot_form_from(None, window, cx);
    }

    /// The bot form, made from the chat `from_chat` when there is one.
    pub(super) fn open_bot_form_from(
        &mut self,
        from_chat: Option<ThreadRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let instructions = cx
            .new(|cx| TextareaState::new(window, cx).auto_grow(6, 20).placeholder("Starting instructions (optional)"));
        name.update(cx, |name, cx| name.focus(window, cx));
        // A chat goes on as the bot on the model it's on, or the nearest to that.
        let model = from_chat.as_ref().and_then(|chat| self.workspace.thread(&chat.repo, &chat.id)).and_then(|meta| {
            let models = self.catalog.read(cx).models_of(AgentKind::Hub);
            agents::nearest(meta.agent, meta.model.as_deref(), None, models, Use::Chat)?.0.model
        });
        let name_events = cx.subscribe(&name, |this: &mut Self, name, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let name = name.read(cx).value().trim().to_owned();
                let look = (!name.is_empty()).then(|| {
                    let id = this.bot_store.free_id(&name);
                    let variant = ar_store::bot_avatar::variant(this.bot_store.default_avatar(&id).as_ref());
                    (id, variant)
                });
                if let Some(form) = &mut this.bot_form {
                    form.look = look;
                    cx.notify();
                }
            }
        });
        self.bot_form =
            Some(BotForm { name, instructions, model, from_chat, error: None, look: None, _name_events: name_events });
        self.bot_settings = None;
        self.open_bot_id = None;
        self.repo_settings = None;
        self.show_rail(Rail::Conversations, cx);
        self.save_settings();
        cx.notify();
    }

    /// The chat `chat` just became the bot `bot`, run by `agent` on its model: the thread moves to the bot's
    /// home (its folder, whatever repo the chat was in, listed or not), where its next turn
    /// runs, and goes on with `agent` as when another agent is picked in the message box:
    /// a session of its own with the conversation handed over. Then its agent gets, out of the
    /// transcript's sight, what it has become.
    fn chat_became_bot(
        &mut self,
        bot: &Bot,
        chat: &ThreadRef,
        agent: AgentKind,
        instructions: &str,
        cx: &mut Context<Self>,
    ) {
        let home = self.bot_store.home(&bot.id);
        let Some(old) = self.load_runner(&chat.repo, &chat.id, cx) else { return };
        // What it has so far is kept, then the thread is let go of where it was.
        self.save_thread(&old, cx);
        self.subscriptions.remove(&chat.id);
        self.chats.remove(&chat.id);
        self.runners.remove(&chat.id);
        self.open.retain(|_, open| *open != chat.id);
        old.update(cx, ThreadRunner::stop_for_delete);
        let Some(mut meta) = self.workspace.thread(&chat.repo, &chat.id).cloned() else { return };
        // Its folder is the bot's; a session of the old agent's, or the chat's folder's, is not.
        meta.workspace = None;
        meta.session_folder = None;
        meta.branch = None;
        meta.session_id = None;
        meta.checkpoint = None;
        meta.model = None;
        meta.effort = None;
        self.apply_thread(&ThreadAction::Save { repo: home.clone(), meta: meta.clone() });
        self.workspace.remove_thread(&chat.repo, &chat.id);
        self.workspace.save_thread(&home, meta);
        let Some(runner) = self.load_runner(&home, &chat.id, cx) else { return };
        let link = BotLink { store: self.bot_store.clone(), id: bot.id.clone() };
        runner.update(cx, |runner, cx| {
            runner.bot = Some(link);
            runner.begin(Participant::Operator, cx);
        });
        let reason = Some("The chat became a bot".into());
        let to = ContinueWith { agent, model: bot.model.clone(), effort: None, reason };
        let thread = ThreadRef { repo: home.clone(), id: chat.id.clone() };
        if let Err(err) = self.continue_thread(&thread, &to, &Role::Operator, cx) {
            // A chat with nothing said yet has no conversation to hand over: it starts on the agent.
            tracing::info!(bot = %bot.id, "The chat goes on as the bot without a handover: {err}");
            runner.update(cx, |runner, _| {
                runner.choose(agent, bot.model.clone(), None);
            });
        }
        let text = became_bot_prompt(&bot.name, &home, instructions);
        runner.update(cx, |runner, cx| runner.hand_over(text, cx));
    }

    fn create_bot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.bot_form else { return };
        let new = NewBot {
            name: form.name.read(cx).value().trim().to_owned(),
            instructions: form.instructions.read(cx).value().to_string(),
            model: form.model.clone(),
        };
        if new.name.is_empty() {
            form.error = Some("A bot needs a name.".into());
            cx.notify();
            return;
        }
        let from_chat = form.from_chat.clone();
        // A turn in progress can't be carried over to the bot's home: it ends first.
        if let Some(runner) = from_chat.as_ref().and_then(|chat| self.runners.get(&chat.id))
            && runner.read(cx).is_busy()
        {
            if let Some(form) = &mut self.bot_form {
                form.error = Some("The chat is in a turn: stop it, or wait for it to end.".into());
            }
            cx.notify();
            return;
        }
        match self.make_bot(&new, agents::for_new_work(), BotStart::Form(from_chat.as_ref()), cx) {
            Ok(bot) => self.open_bot(&bot.id, window, cx),
            Err(err) => toast(Notification::error(err), cx),
        }
    }

    /// Makes the bot and starts its thread, without changing what's open.
    pub(super) fn make_bot(
        &mut self,
        new: &NewBot,
        agent: AgentKind,
        start: BotStart<'_>,
        cx: &mut Context<Self>,
    ) -> Result<Bot, String> {
        let thread = match start {
            BotStart::Form(Some(chat)) => chat.id.clone(),
            _ => new_thread_id(now_millis()),
        };
        // The default model as it is now stays the bot's.
        let default = || agents::set_default(self.catalog.read(cx).models_of(agent));
        let model = new.model.clone().or_else(|| (agent == AgentKind::Hub).then(default).flatten());
        let new = &NewBot { model, ..new.clone() };
        let bot =
            self.bot_store.create(new, agent, thread, now()).map_err(|err| format!("Couldn't make the bot: {err}"))?;
        self.bots = self.bot_store.list();
        let first = new.instructions.trim();
        match start {
            BotStart::Form(Some(chat)) => self.chat_became_bot(&bot, chat, agent, &new.instructions, cx),
            BotStart::Form(None) if !first.is_empty() => {
                self.bot_runner(&bot, cx).update(cx, |runner, cx| {
                    runner.send_user(first.to_owned(), Vec::new(), Vec::new(), cx);
                });
            }
            BotStart::Form(None) => {}
            BotStart::Tool(caller) => {
                let runner = self.bot_runner(&bot, cx);
                runner.update(cx, |runner, cx| {
                    // A tool-created bot is reachable even before its first turn.
                    runner.set_title(&bot.name, TitleSource::FirstLine);
                    if !first.is_empty() {
                        let from = self.caller_name(caller);
                        let card = self.thread_card(caller, first.to_owned());
                        runner.deliver_cards(
                            format!("Starting instructions from {from}:\n\n{first}"),
                            ar_agents::delivery::Origin::Thread,
                            vec![card],
                            cx,
                        );
                    }
                });
                // The caller can send to the returned id as soon as the tool answers.
                self.save_thread(&runner, cx);
            }
        }
        cx.notify();
        Ok(bot)
    }

    /// What a bot needs the operator for, as its row's tooltip says it: a
    /// request its own thread asks them (a question, a plan or a permission),
    /// or its agent back, while its workers' requests wait on it. Its tasks
    /// never do: a ticket waiting on them shows in Tasks, and what its
    /// workers ask goes to the bot.
    pub(super) fn bot_asks(&self, bot: &Bot, cx: &App) -> Option<String> {
        self.runners
            .get(&bot.thread)
            .and_then(|runner| runner.read(cx).operator_request())
            .map(|(_, request)| super::requests::asks_line(&bot.name, request))
            .or_else(|| self.bot_unavailable(bot, cx))
    }

    pub(super) fn bots_needing_operator(&self, cx: &App) -> usize {
        self.bots.iter().filter(|bot| self.bot_asks(bot, cx).is_some()).count()
    }

    /// Shows the request `thread`'s chat waits on the operator for, if it
    /// has one open: scrolled to, and a questionnaire focused.
    pub(super) fn show_operator_request(&self, thread: &str, cx: &mut Context<Self>) {
        if let Some(chat) = self.chats.get(thread) {
            chat.update(cx, crate::ui::chat::ChatView::show_operator_request);
        }
    }

    /// The chat of `thread`, loaded or as it is; none when the thread is gone.
    pub(super) fn loaded_chat(
        &mut self,
        thread: &ThreadRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::ui::chat::ChatView>> {
        self.load_runner(&thread.repo, &thread.id, cx)?;
        match self.chats.get(&thread.id) {
            Some(chat) => Some(chat.clone()),
            None => self.add_chat(&thread.id, window, cx),
        }
    }

    /// The bot side's part of the title bar.
    pub(super) fn render_bots_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let bot = self.open_bot_id.as_ref().and_then(|id| self.bots.iter().find(|bot| &bot.id == id));
        // Its thread is shown, with a column beside it to hide.
        let column = self.bot_form.is_none()
            && self.bot_settings.is_none()
            && bot
                .is_some_and(|bot| self.chats.get(&bot.thread).is_some_and(|chat| self.has_bot_column(bot, chat, cx)));
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl_4()
            .pr_2()
            .gap_2()
            .text(Text::Sm, cx)
            .child(match bot.filter(|_| self.bot_form.is_none()) {
                Some(bot) => crate::ui::avatar::BotAvatar::new(bot.id.clone(), IconSize::Md.px()).into_any_element(),
                None => icon(IconName::Bot, IconSize::Md).text_color(theme.muted_foreground).into_any_element(),
            })
            .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(bot.map_or_else(
                || if self.bot_form.is_some() { "New bot" } else { "Bots" }.to_owned(),
                |bot| bot.name.clone(),
            ))))
            .when(self.bot_settings.is_some(), |this| {
                this.child(icon(IconName::ChevronRight, IconSize::Sm).text_color(theme.muted_foreground))
                    .child("Settings")
            })
            .when_some(bot.filter(|bot| !bot.purpose.is_empty() && self.bot_settings.is_none()), |this, bot| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(bot.purpose.clone())),
                )
            })
            .when(column, |this| {
                this.child(div().flex_1()).child(pane_toggle(
                    Pane::BotUpcoming,
                    Side::Right,
                    "automations and processes",
                ))
            })
            .into_any_element()
    }

    /// The bot side's main area: the form, a bot's settings or thread, or a start.
    pub(super) fn render_bots_main(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        if let Some(form) = &self.bot_form {
            return self.render_bot_form(form, cx);
        }
        if let Some(settings) = &self.bot_settings {
            return self.render_bot_settings(settings, cx);
        }
        let bot = self.open_bot_id.as_ref().and_then(|id| self.bots.iter().find(|bot| &bot.id == id));
        if let Some(bot) = bot
            && let Some(chat) = self.chats.get(&bot.thread)
        {
            return self.render_bot_thread(bot, chat.clone(), window, cx);
        }
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(theme.background)
            .child(icon(IconName::Bot, IconSize::Xl).text_color(theme.muted_foreground))
            .child(div().text_color(theme.muted_foreground).child(if self.bots.is_empty() {
                "No bots"
            } else {
                "Pick a bot"
            }))
            .child(
                Button::new("first-bot")
                    .icon(icon(IconName::Plus, IconSize::Sm))
                    .label("New bot")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.open_bot_form(window, cx))),
            )
            .into_any_element()
    }

    fn render_bot_form(&self, form: &BotForm, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let catalog = self.catalog.read(cx);
        let current = catalog.or_default(AgentKind::Hub, form.model.as_deref()).map(str::to_owned);
        let face = catalog.face(AgentKind::Hub, form.model.as_deref());
        let view = cx.entity();
        let on_pick: models::OnPick = std::rc::Rc::new(move |id, _, cx| {
            view.update(cx, |this, cx| {
                if let Some(form) = &mut this.bot_form {
                    form.model = Some(id.to_owned());
                }
                cx.notify();
            });
        });
        let model = models::ModelPicker {
            id: "bot-model",
            name: "Choose model",
            face,
            catalog: self.catalog.clone(),
            current,
            on_pick,
            automatic: None,
        }
        .popover(cx);
        // The avatar the bot would get, in a slot that's there before it has a name.
        let avatar = match &form.look {
            Some((id, variant)) => {
                crate::ui::avatar::tile(ar_store::bot_avatar::look(id, *variant), None, BOT_AVATAR_LARGE, cx)
            }
            None => div()
                .flex_none()
                .size(BOT_AVATAR_LARGE)
                .flex()
                .items_center()
                .justify_center()
                .rounded(crate::ui::avatar::tile_radius(BOT_AVATAR_LARGE))
                .bg(theme.sidebar_accent)
                .text_color(theme.sidebar_accent_foreground)
                .child(icon(IconName::Bot, IconSize::Lg))
                .into_any_element(),
        };
        div()
            .id("bot-form")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme.background)
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(640.))
                    .mx_auto()
                    .px_4()
                    .py_8()
                    .gap_4()
                    .text(Text::Sm, cx)
                    .child(div().text(Text::Xl, cx).font_weight(FontWeight::SEMIBOLD).child("New bot"))
                    .child(h_flex().gap_3().child(avatar).child(div().flex_1().min_w_0().child(Input::new(&form.name))))
                    .child(Textarea::new(&form.instructions))
                    .child(div().text_color(theme.muted_foreground).child("Model"))
                    .child(h_flex().child(model))
                    .child({
                        const ACCESS: &str = "Hub always has full access";
                        let note = div().id("bot-access").role(gpui::Role::Label).aria_value(ACCESS).child(ACCESS);
                        note.text_color(theme.muted_foreground)
                    })
                    .when_some(form.error.clone(), |this, error| {
                        this.child(div().text_color(theme.danger).child(SharedString::from(error)))
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("create-bot")
                                    .label("Make bot")
                                    .primary()
                                    .on_click(cx.listener(|this, _, window, cx| this.create_bot(window, cx))),
                            )
                            .child(Button::new("cancel-bot").label("Cancel").ghost().on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.bot_form = None;
                                    cx.notify();
                                },
                            ))),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bots_sessions_are_the_threads_that_work_for_it_while_they_are_at_work() {
        let counted = |works_for, state| session_state(works_for, "hubie", || state).is_some();
        for state in [
            WorkState::Background,
            WorkState::Retrying,
            WorkState::OnBot("Hubie".into()),
            WorkState::OnYou,
            WorkState::Paused(None),
        ] {
            assert!(counted(Some("hubie"), state.clone()), "{state:?}");
            // Another bot's, and the operator's own, the bot's chat among them.
            assert!(!counted(Some("ada"), state.clone()), "{state:?}");
            assert!(!counted(None, state.clone()), "{state:?}");
        }
        for state in [WorkState::Idle, WorkState::Stopped, WorkState::Failed] {
            assert!(!counted(Some("hubie"), state.clone()), "{state:?}");
        }
    }
}
