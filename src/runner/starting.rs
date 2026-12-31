//! What a session of Claude Code or Codex needs before it can start, and what's done when it couldn't:
//! Claude Code waits for the SDK it's run with, and one found damaged is downloaded again; Codex waits
//! until the process that had the session has ended; one that can't go back to where a message was
//! taken back gives way to a fresh one.

use std::time::SystemTime;

use super::*;
use crate::claude_sdk::{self, Pending};

/// A thread that waits for the SDK. Its messages are in the queue meanwhile, or with one found damaged,
/// the turn that found it waits.
pub(super) struct SdkWait {
    /// How the download stands.
    pending: Entity<crate::data::Live<Option<Pending>>>,
    /// Whether the data layer has said it isn't there: once it no longer does, it is.
    missed: bool,
    /// Why it failed, for what the data layer doesn't have.
    failed: Option<String>,
    _watch: gpui::Subscription,
    _ready: Task<()>,
}

/// How the SDK a thread waits for stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SdkState {
    Downloading,
    /// Why it couldn't be downloaded, as the user is told.
    Failed(String),
}

/// The message a session started with, until the agent has it.
pub(super) struct First {
    /// What was sent, which can be more than the chat shows.
    text: String,
    attachments: Vec<Attachment>,
    /// Where the conversation shows it; its end for one it doesn't.
    at: usize,
    resume_at: Option<String>,
    started: SystemTime,
    /// The SDK was downloaded again for it already.
    repaired: bool,
}

/// What the chat says of a fresh session whose agent couldn't take the conversation back.
const NOT_REWOUND: &str = "it couldn't go back to before that message";
/// What the user is told when the SDK downloaded again is no better.
const STILL_DAMAGED: &str = "Claude Code couldn't start: what Agent Hub downloaded for it doesn't work, and \
                             downloading it again didn't help. Update Agent Hub, or go on with another agent.";

impl ThreadRunner {
    /// Whether the session may start now. When not, `steps`, those from [`Step::Start`] on, are kept
    /// for when it can.
    pub(super) fn may_start(&mut self, steps: &mut std::collections::VecDeque<Step>, cx: &mut Context<Self>) -> bool {
        match self.agent_kind() {
            Some(AgentKind::Claude) if claude_sdk::installed().is_none() => {
                self.keep_waiting(steps.pop_front(), true);
                if self.sdk_state(cx) != Some(SdkState::Downloading) {
                    self.wait_for_sdk(None, cx);
                }
                self.save_queue();
                cx.emit(SaveThread);
                cx.notify();
                false
            }
            // Codex keeps a session to one process.
            Some(AgentKind::Codex) if self.transcript.session_id.is_some() => {
                let Some(ending) = self.ending.take().filter(|ending| !ending.is_closed()) else { return true };
                self.gated_steps = std::iter::once(Step::Start).chain(steps.drain(..)).collect();
                cx.spawn(async move |this, cx| {
                    let _ = ending.recv().await;
                    let _ = this.update(cx, Self::release_gated);
                })
                .detach();
                cx.notify();
                false
            }
            _ => true,
        }
    }

    /// Ends `session` in the background, asked to finish first. The next one waits for it where it has to.
    pub(super) fn let_end(&mut self, session: Session, cx: &mut Context<Self>) {
        let (ended, ending) = async_channel::bounded(1);
        self.ending = Some(ending);
        cx.background_spawn(async move {
            session.shutdown(SHUTDOWN_GRACE);
            drop(ended);
        })
        .detach();
    }

    /// How the SDK stands while the thread waits for it.
    pub fn sdk_state(&self, cx: &App) -> Option<SdkState> {
        let wait = self.sdk.as_ref()?;
        let said = wait.pending.read(cx).get().as_ref().and_then(|pending| pending.failed.as_deref());
        let failed = said.or(wait.failed.as_deref());
        Some(failed.map_or(SdkState::Downloading, |reason| SdkState::Failed(claude_sdk::failure(reason))))
    }

    /// Asks for the SDK again, after the download failed.
    pub fn retry_sdk(&mut self, cx: &mut Context<Self>) {
        if matches!(self.sdk_state(cx), Some(SdkState::Failed(_))) && self.operators("download it again") {
            self.wait_for_sdk(None, cx);
        }
    }

    /// Has the thread go on once the SDK is there, asked for now: downloaded again when the one that
    /// was there at `damaged` didn't work.
    fn wait_for_sdk(&mut self, damaged: Option<SystemTime>, cx: &mut Context<Self>) {
        let pending = crate::data::Live::new(&[<Pending as ar_data::Entity>::KIND], claude_sdk::pending, cx);
        let watch = cx.observe(&pending, |this: &mut Self, pending, cx| {
            let there = pending.read(cx).get().is_none();
            let Some(wait) = &mut this.sdk else { return };
            // One that failed can come by itself later, asked for by nobody here.
            if std::mem::replace(&mut wait.missed, !there) && there && this.first.is_none() {
                this.sdk_there(cx);
            }
            cx.notify();
        });
        let hub = crate::data::hub(cx);
        let ready = cx.spawn(async move |this, cx| {
            let ready = match damaged {
                Some(since) => claude_sdk::repaired(hub, since).await,
                None => claude_sdk::ready(hub).await,
            };
            let _ = this.update(cx, |this, cx| match ready {
                Ok(_) => this.sdk_there(cx),
                Err(problem) => this.sdk_failed(&problem.to_string(), cx),
            });
        });
        self.sdk = Some(SdkWait { missed: false, pending, failed: None, _watch: watch, _ready: ready });
        cx.notify();
    }

    /// The SDK is there: what waited for it goes.
    fn sdk_there(&mut self, cx: &mut Context<Self>) {
        if self.sdk.take().is_none() {
            return;
        }
        tracing::info!(thread = %self.id, "The Claude Agent SDK is there: the thread goes on");
        if self.first.is_some() {
            self.start_again(cx);
            return;
        }
        let steps = self.delivery.release();
        self.run(steps, cx);
        cx.emit(SaveThread);
    }

    fn sdk_failed(&mut self, reason: &str, cx: &mut Context<Self>) {
        if self.first.take().is_some() {
            // The turn that waited ends, to be tried again.
            self.sdk = None;
            self.on_event(Event::Exited { error: Some(claude_sdk::failure(reason)) }, cx);
        } else if let Some(wait) = &mut self.sdk {
            wait.failed = Some(reason.to_owned());
        }
        cx.notify();
    }

    /// The user stops the thread as it waits for the SDK, with the line `note` for a turn that does:
    /// what waits is held. Whether it waited.
    pub(super) fn stop_waiting_for_sdk(&mut self, note: Option<String>, cx: &mut Context<Self>) -> bool {
        if self.sdk.take().is_none() {
            return false;
        }
        if self.first.is_some() {
            (self.stopping, self.stop_note) = (true, note);
            self.on_event(Event::Exited { error: None }, cx);
        } else {
            let _ = self.delivery.stopped();
            self.save_queue();
        }
        cx.emit(SaveThread);
        cx.notify();
        true
    }

    /// Nothing waits for the SDK any more, once what did was taken back.
    pub(super) fn forget_sdk_if_idle(&mut self) {
        if self.first.is_none() && self.delivery.pending().next().is_none() {
            self.sdk = None;
        }
    }

    /// Keeps what was sent to a session that just started, for one that has to take its place.
    pub(super) fn note_first(&mut self, text: &str, attachments: &[Attachment], at: usize) {
        if let Some((resume_at, started)) = self.just_started.take() {
            let (text, attachments) = (text.to_owned(), attachments.to_vec());
            self.first = Some(First { text, attachments, at, resume_at, started, repaired: false });
        }
    }

    /// Whether `event` was the end of a session that never had its first message, and another takes its place.
    pub(super) fn starts_over(&mut self, event: &Event, cx: &mut Context<Self>) -> bool {
        match event {
            Event::Exited { .. } => {
                let code = self.session.as_ref().and_then(Session::exit_code);
                let damaged = self.agent_kind() == Some(AgentKind::Claude) && code == Some(ar_acp::NO_CLAUDE_SDK);
                let Some(first) = self.first.as_mut().filter(|_| damaged && !self.stopping) else {
                    self.first = None;
                    return false;
                };
                let (since, repaired) = (first.started, std::mem::replace(&mut first.repaired, true));
                self.session = None;
                self.stop_listening();
                if repaired {
                    self.first = None;
                    self.on_event(Event::Exited { error: Some(STILL_DAMAGED.to_owned()) }, cx);
                    return true;
                }
                tracing::warn!(thread = %self.id, "The Claude Agent SDK is damaged: downloading it again");
                self.wait_for_sdk(Some(since), cx);
                true
            }
            Event::NotRewound { why } if self.stopping => {
                // Stopped before it went anywhere.
                self.first = None;
                self.on_event(Event::TurnFinished { error: Some(why.clone()) }, cx);
                true
            }
            Event::NotRewound { why } => {
                tracing::warn!(thread = %self.id, "The agent couldn't go back in its conversation: {why}");
                let Some(first) = &mut self.first else {
                    self.on_event(Event::TurnFinished { error: Some(why.clone()) }, cx);
                    return true;
                };
                first.resume_at = None;
                let at = first.at;
                self.session = None;
                self.stop_listening();
                // The fresh session is told of what came before the message.
                let after = self.transcript.items.split_off(at.min(self.transcript.items.len()));
                let handoff = self.start_over(NOT_REWOUND, cx);
                // Earlier items may have been loaded ahead of it.
                let at = self.transcript.items.len();
                self.transcript.items.extend(after);
                if let Some(first) = &mut self.first {
                    first.at = at;
                    first.text = format!("{handoff}\n\n{}", first.text);
                }
                self.changed(at, cx);
                self.start_again(cx);
                true
            }
            // It's the agent's now.
            event if event.from_model() => {
                self.first = None;
                false
            }
            _ => false,
        }
    }

    /// Starts another session for the turn that runs, with the message the last one never had.
    fn start_again(&mut self, cx: &mut Context<Self>) {
        let Some(first) = self.first.take() else { return };
        self.resume_at.clone_from(&first.resume_at);
        if !self.start_session(&first.text, cx) {
            // It said why.
            self.transcript.busy = false;
            self.delivery.observe(&Event::TurnFinished { error: Some(String::new()) });
            cx.emit(SaveThread);
            cx.notify();
            return;
        }
        let sent = self.session.as_ref().map(|session| session.send(&first.text, &first.attachments));
        if let Some(Err(err)) = sent {
            self.on_event(Event::Exited { error: Some(format!("{err:#}")) }, cx);
            return;
        }
        let started = self.just_started.take().map_or(first.started, |(_, started)| started);
        self.first = Some(First { started, ..first });
        cx.notify();
    }
}
