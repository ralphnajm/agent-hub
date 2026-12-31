//! The page of what a bot wrote to the user's inbox ([`ar_tasks::bot_posts`]): its text as a project's update
//! reads, the conversation under it and the box to reply in, which says what a reply waits for. It's opened
//! from its entry, or from the row its turn left in the bot's chat.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement as _, ParentElement as _, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::input::{Escape, InputEvent, TextareaState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};

use super::attachments;
use super::keep_place::KeepPlace;
use super::places;
use super::pull_request::comment_preview;
use super::task_detail::moment;
use super::task_files;
use super::workspace::WorkspaceView;
use crate::app_usage::ran;
use crate::clock::now;
use crate::data::{self, Live};
use crate::runner::ThreadRunner;
use crate::ui::parts::{BoxState, message_box, message_text, send_button, send_keys};
use crate::ui::sizes::{IconSize, SizeExt as _, Text, Type, space};
use crate::usage::clock_time;
use ar_data::app_usage::{Command, How};
use ar_store::threads::ThreadState;
use ar_tasks::Actor;
use ar_tasks::bot_posts::{self, BotPost, BotPostAction, BotPostId, Op, PostReply, ReplyState};

/// The width of its text, as a ticket's.
const TEXT_WIDTH: f32 = 760.;

pub(super) struct PostPage {
    post: Entity<Live<Option<BotPost>>>,
    input: Entity<TextareaState>,
    /// What has the keys where nothing can be written.
    focus: FocusHandle,
    scroll: ScrollHandle,
    keep: KeepPlace,
}

/// What the page goes to reply `n` by.
fn anchor(n: u32) -> String {
    format!("reply:{n}")
}

/// Keeps the reply being written under post `id`, until it's sent or emptied.
fn keep_draft(id: BotPostId, text: &str) {
    places::store().update(|state| {
        if text.trim().is_empty() {
            state.board_drafts.post_replies.remove(&id.0);
        } else {
            state.board_drafts.post_replies.insert(id.0, text.to_owned());
        }
    });
}

/// What the reply that waits longest under a post waits for, with its bot's thread as `runner` has it.
fn waits_for(name: &str, runner: Option<&ThreadRunner>, now: i64) -> String {
    let Some(runner) = runner else { return format!("{name} is working") };
    if let Some(pause) = runner.pause() {
        return match pause.until.filter(|until| *until > now) {
            Some(until) => format!("{name} is paused until {}", clock_time(until, now)),
            None => format!("{name} is paused"),
        };
    }
    if let Some(retry) = runner.retry_pending() {
        return format!("{name} tries again at {}", clock_time(retry.at, now));
    }
    if runner.state() == ThreadState::Failed {
        return format!("{name} failed");
    }
    if runner.is_held() || runner.is_interrupted() {
        return format!("{name} is stopped");
    }
    format!("{name} is working")
}

impl WorkspaceView {
    pub(super) fn post_page(&self, id: BotPostId) -> Option<&PostPage> {
        self.pages.posts.get(&id)
    }

    pub(super) fn make_post_page(id: BotPostId, window: &mut Window, cx: &mut Context<Self>) -> PostPage {
        let post = Live::new(bot_posts::KINDS, move |read| bot_posts::get(read, id), cx);
        cx.observe(&post, |_, _, cx| cx.notify()).detach();
        let draft = places::store().read(|state| state.board_drafts.post_replies.get(&id.0).cloned());
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).auto_grow(1, 8).placeholder("Reply…");
            input.set_value(draft.unwrap_or_default(), window, cx);
            input
        });
        cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { secondary: true, .. } => this.reply_to_post(id, How::Shortcut, window, cx),
            InputEvent::Change => {
                keep_draft(id, &input.read(cx).value());
                cx.notify();
            }
            _ => {}
        })
        .detach();
        PostPage { post, input, focus: cx.focus_handle(), scroll: ScrollHandle::new(), keep: KeepPlace::default() }
    }

    /// Gives the keys to the reply box, or to the page where its bot is gone.
    pub(super) fn focus_post(&self, id: BotPostId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.post_page(id) else { return };
        let gone = page.post.read(cx).get().as_ref().is_none_or(|post| self.gone_bot(post));
        if gone {
            page.focus.focus(window, cx);
        } else {
            page.input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Scrolls the page of post `id` to its reply `n`.
    pub(super) fn show_post_reply(&self, id: BotPostId, n: u32) {
        if let Some(page) = self.post_page(id) {
            page.keep.jump_to(anchor(n));
        }
    }

    fn gone_bot(&self, post: &BotPost) -> bool {
        !self.bots.iter().any(|bot| bot.id == post.bot)
    }

    fn reply_to_post(&mut self, id: BotPostId, how: How, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.post_page(id).map(|page| page.input.clone()) else { return };
        let text = input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let reply = BotPostAction::new(Op::Reply { post: id, text });
        if let Err(err) = data::hub(cx).apply(&ar_data::Actor::Operator, &reply) {
            tracing::warn!("Could not reply in the inbox: {err}");
            super::outcomes::say(super::outcomes::Outcome::error(format!("Couldn't reply: {err}")), cx);
            return;
        }
        ran(Command::InboxReply, how);
        input.update(cx, |input, cx| input.set_value("", window, cx));
        // Setting the box's text tells nobody, so its draft goes here.
        keep_draft(id, "");
        if let Some(page) = self.post_page(id) {
            page.post.clone().update(cx, Live::read_again);
            page.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    pub(super) fn render_post(&self, id: BotPostId, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let page = self.post_page(id)?;
        let post = page.post.read(cx).get().clone()?;
        let theme = cx.theme().clone();
        let bot = Actor::Bot { id: post.bot.clone() };
        let text = v_flex()
            .gap(space::M)
            .child(
                div()
                    .id("post-title")
                    .role(gpui::Role::Heading)
                    .aria_label(SharedString::from(post.title.clone()))
                    .typeset(Type::Title, cx)
                    .child(SharedString::from(post.title.clone())),
            )
            .child(self.said_in_post("post", &post, &bot, Some(post.kind.label()), &post.text, post.at, cx));
        let replies: Vec<AnyElement> = post
            .replies
            .iter()
            .map(|reply| {
                let said = self.said_in_post(
                    &format!("post-reply-{}", reply.n),
                    &post,
                    &reply.by,
                    None,
                    &reply.text,
                    reply.at,
                    cx,
                );
                page.keep.anchor(anchor(reply.n), said).into_any_element()
            })
            .collect();
        let column = v_flex()
            .w_full()
            .max_w(px(TEXT_WIDTH))
            .mx_auto()
            .px(space::XL)
            .pt(space::XXL)
            .pb(space::XXXL)
            .gap(space::XL)
            .typeset(Type::Body, cx)
            .child(page.keep.anchor("post", text))
            .children(replies)
            .child(self.render_reply_box(id, page, &post, window, cx));
        // The box takes Escape first: it's left, and the next one goes back.
        let left = cx.listener(move |this, _: &Escape, window, cx| {
            if let Some(page) = this.post_page(id).filter(|_| window.has_focused_input(cx)) {
                page.focus.focus(window, cx);
                cx.stop_propagation();
                cx.notify();
            }
        });
        let scrolled = div()
            .id("post-page")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&page.scroll)
            .vertical_scrollbar(&page.scroll)
            .capture_action(left)
            .child(column);
        Some(
            div()
                .id("post")
                .size_full()
                .min_w_0()
                .track_focus(&page.focus)
                .bg(theme.background)
                .child(page.keep.column(&page.scroll, scrolled))
                .into_any_element(),
        )
    }

    /// Something said on the page of `post`, the post itself or a reply, as a project's update looks: who and
    /// when, then the text.
    #[allow(clippy::too_many_arguments)]
    fn said_in_post(
        &self,
        id: &str,
        post: &BotPost,
        by: &Actor,
        kind: Option<&'static str>,
        text: &str,
        at: i64,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let gone = self.gone_bot(post);
        let name = match by {
            // A bot that's gone keeps its name here.
            Actor::Bot { .. } if gone => post.bot_name.clone(),
            _ => self.actor_name(by),
        };
        let who = match by {
            Actor::Bot { .. } if gone => h_flex()
                .gap(space::S)
                .child(self.actor_avatar(by, IconSize::Md, cx))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(name.clone())))
                .into_any_element(),
            _ => self.actor_named(format!("{id}-by"), by, FontWeight::SEMIBOLD, cx),
        };
        let when = h_flex()
            .flex_none()
            .gap(space::XS)
            .text(Text::Xs, cx)
            .text_color(theme.muted_foreground)
            .children(kind.map(|kind| h_flex().gap(space::XS).child(kind).child("·")))
            .child(moment(id, at, cx));
        v_flex()
            .id(SharedString::from(id.to_owned()))
            .role(gpui::Role::Article)
            .aria_label(SharedString::from(format!("{name}: {}", comment_preview(text))))
            .w_full()
            .gap(space::S)
            .child(h_flex().gap(space::S).child(who).child(when))
            .child(div().w_full().typeset(Type::Prose, cx).child(attachments::task_text(
                &format!("{id}-text"),
                text,
                &self.bot_store.home(&post.bot),
                &[],
                cx,
            )))
            .into_any_element()
    }

    /// How the last reply stands, or why none can be written.
    fn post_stands(&self, post: &BotPost, cx: &App) -> Option<String> {
        let found = self.bots.iter().find(|bot| bot.id == post.bot);
        let Some(bot) = found else { return Some(format!("{} was deleted", post.bot_name)) };
        if post.replies.iter().any(PostReply::waits) {
            let runner = self.runners.get(&bot.thread).map(|runner| runner.read(cx));
            return Some(waits_for(&bot.name, runner, now()));
        }
        let last = post.replies.iter().rev().find_map(|reply| reply.state);
        match last? {
            ReplyState::Unanswered => Some(format!("{} gave no answer", bot.name)),
            ReplyState::Stopped => Some(format!("{} was stopped", bot.name)),
            _ => None,
        }
    }

    fn render_reply_box(
        &self,
        id: BotPostId,
        page: &PostPage,
        post: &BotPost,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let gone = self.gone_bot(post);
        let focused = page.input.focus_handle(cx).is_focused(window);
        let empty = page.input.read(cx).value().trim().is_empty();
        let stands = self.post_stands(post, cx).map(|stands| {
            div()
                .id("post-stands")
                .role(gpui::Role::Status)
                .aria_label(SharedString::from(stands.clone()))
                .min_w_0()
                .truncate()
                .text(Text::Sm, cx)
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from(stands))
        });
        message_box("post-reply-box", BoxState::Ready { focused }, cx)
            .child(message_text(task_files::textarea(&page.input).disabled(gone)))
            .child(
                h_flex().gap(space::S).child(div().flex_1().min_w_0().children(stands)).child(
                    send_button("send-post-reply", "Reply", send_keys()).disabled(gone || empty).on_click(
                        cx.listener(move |this, _, window, cx| this.reply_to_post(id, How::Button, window, cx)),
                    ),
                ),
            )
            .into_any_element()
    }
}
