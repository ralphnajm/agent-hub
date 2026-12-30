//! Acting on a pull request on GitHub from its review, and what goes wrong sending it: a line in the status bar
//! for each change GitHub refused or that couldn't go out, with Retry.

use std::collections::BTreeSet;

use ar_data::sync::{OverrideNote, Unsent};
use ar_data::{Action, Actor, Effect, Entity as _, Reader};
use ar_tasks::PullRequest;
use ar_tasks::PullRequestId;
use ar_tasks::hosted::github_edits::{self, GITHUB, GithubEditAction};
use ar_tasks::hosted::publish;
use gpui::{App, AppContext as _, Context};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};

use super::outcomes::{Outcome, clear, say};
use super::workspace::WorkspaceView;

/// The pull request `effect` is about, when it's on its way to GitHub for the first time.
fn published(effect: &Effect) -> Option<PullRequestId> {
    let publishes = matches!(effect.kind.as_str(), publish::BRANCH_PUSH | publish::CREATE);
    effect.payload["target"]["review"].as_str().filter(|_| publishes)?.parse().ok()
}

/// What a change is, for a list or the status bar: "#17 · merge".
pub(super) fn change_label(effect: &Effect) -> String {
    if let Some(review) = published(effect) {
        return format!("{review} · Publish");
    }
    let number = effect.payload["target"]["number"].as_u64().map_or_else(String::new, |n| format!("#{n} · "));
    let kind = match effect.kind.as_str() {
        github_edits::MERGE => "Merge",
        github_edits::CLOSE => "Close",
        github_edits::COMMENT => "Comment",
        github_edits::REVIEW => "Review",
        github_edits::REQUEST_REVIEWER => "Review request",
        github_edits::REPLY => "Reply",
        github_edits::RESOLVE => "Resolve",
        github_edits::UNRESOLVE => "Reopen",
        _ => "Change",
    };
    format!("{number}{kind}")
}

/// Applies `action` as the operator, saying why it's refused here.
pub(super) fn apply(action: impl Action + Send + 'static, cx: &mut App) {
    let hub = crate::data::hub(cx);
    let work = cx.background_spawn(async move { hub.apply(&Actor::Operator, &action) });
    cx.spawn(async move |cx| {
        if let Err(error) = work.await {
            cx.update(|cx| say(Outcome::error(error.to_string()), cx));
        }
    })
    .detach();
}

/// Merges (`merge`) or closes the pull request of `review` on GitHub: queued here, sent by the connector.
pub(super) fn land(review: PullRequestId, merge: bool, cx: &mut App) {
    apply(if merge { GithubEditAction::Merge { review } } else { GithubEditAction::Close { review } }, cx);
}

/// Sends a refused change again.
pub(super) fn retry(effect: String, cx: &mut App) {
    apply(GithubEditAction::Retry { id: effect }, cx);
}

pub(super) fn retry_button(id: impl Into<gpui::ElementId>, effect: String) -> Button {
    Button::new(id).label("Retry").small().ghost().on_click(move |_, _, cx| retry(effect.clone(), cx))
}

/// What a change in the data was about.
enum Read {
    Row(String, Option<Unsent>),
    Sent(Effect),
    /// The pull request of this effect is on GitHub, as this says.
    Published(String, String),
    /// A pull request's key, whose thread GitHub changed under an unsent change.
    Override(String),
}

enum Notice {
    Failed { id: String, text: String },
    Done(String),
    ClearFailure(String),
    Overridden(String),
}

/// What the outcomes of sending the edit `effect` are about.
fn about(effect: &str) -> String {
    format!("github-{effect}")
}

/// What shows when a change went through, of those that change the pull request itself.
fn done_text(kind: &str, number: Option<u64>) -> Option<String> {
    let number = number.map_or_else(String::new, |n| format!(" #{n}"));
    match kind {
        github_edits::MERGE => Some(format!("Merged{number} on GitHub")),
        github_edits::CLOSE => Some(format!("Closed{number} on GitHub")),
        _ => None,
    }
}

/// What shows when the pull request of `effect` was made on GitHub.
fn published_text(read: &Reader<'_>, effect: &Effect) -> Result<Option<String>, ar_data::Error> {
    let Some(id) = published(effect).filter(|_| effect.kind == publish::CREATE) else { return Ok(None) };
    let review = ar_tasks::data::review(read, id)?;
    Ok(review.map(|review| format!("Published {id} as {}", review.key())))
}

pub(super) fn watch(cx: &mut Context<WorkspaceView>) -> gpui::Task<()> {
    let hub = crate::data::hub(cx);
    let changes = hub.subscribe();
    let mut told: BTreeSet<String> = hub
        .read(github_edits::unsent)
        .unwrap_or_default()
        .into_iter()
        .filter(|row| row.failed)
        .map(|row| row.effect.id)
        .collect();
    // Several queued changes can see the same completed effect when they're read.
    let mut confirmed = BTreeSet::new();
    cx.spawn(async move |_, cx| {
        while let Ok(commit) = changes.recv().await {
            if !commit.touches(Unsent::KIND) && !commit.touches(OverrideNote::KIND) {
                continue;
            }
            let hub = hub.clone();
            let found = cx
                .background_spawn(async move {
                    hub.read(|read| {
                        let mut notices = Vec::new();
                        for change in commit.changes {
                            match change.kind {
                                Unsent::KIND => {
                                    let row = github_edits::unsent_effect(read, &change.id)?;
                                    if row.is_none()
                                        && let Some(sent) = read.sent_effect(GITHUB, &change.id)?
                                    {
                                        notices.push(match published_text(read, &sent)? {
                                            Some(text) => Read::Published(sent.id, text),
                                            None => Read::Sent(sent),
                                        });
                                    } else {
                                        notices.push(Read::Row(change.id, row));
                                    }
                                }
                                OverrideNote::KIND => {
                                    if let Some(note) =
                                        read.get::<OverrideNote>(&change.id)?.filter(|note| note.connector == GITHUB)
                                    {
                                        let review = note
                                            .target
                                            .entity_id
                                            .parse::<PullRequestId>()
                                            .ok()
                                            .and_then(|id| ar_tasks::data::review(read, id).ok().flatten());
                                        let key =
                                            review.as_ref().map_or_else(|| "a pull request".into(), PullRequest::key);
                                        notices.push(Read::Override(key));
                                    }
                                }
                                _ => {}
                            }
                        }
                        Ok(notices)
                    })
                })
                .await;
            let Ok(found) = found else { continue };
            let mut notices = Vec::new();
            for read in found {
                let (id, row) = match read {
                    Read::Override(key) => {
                        notices.push(Notice::Overridden(format!(
                            "A thread on {key} was changed on GitHub. Your change to it was overridden."
                        )));
                        continue;
                    }
                    Read::Row(id, row) => (id, row),
                    Read::Published(id, text) => {
                        if confirmed.insert(id.clone()) {
                            notices.push(Notice::Done(text));
                        }
                        notices.push(Notice::ClearFailure(id));
                        continue;
                    }
                    Read::Sent(effect) => {
                        if let Some(text) = done_text(&effect.kind, effect.payload["target"]["number"].as_u64())
                            && confirmed.insert(effect.id.clone())
                        {
                            notices.push(Notice::Done(text));
                        }
                        notices.push(Notice::ClearFailure(effect.id));
                        continue;
                    }
                };
                match row {
                    Some(row) if row.failed => {
                        let reason = row.error.as_deref().unwrap_or("it could not be sent");
                        if let Some(review) = published(&row.effect) {
                            let text = format!("Couldn't publish {review}: {reason}");
                            notices.push(Notice::Failed { id, text });
                            continue;
                        }
                        let what = match row.effect.kind.as_str() {
                            github_edits::MERGE => "merge",
                            github_edits::CLOSE => "close",
                            github_edits::COMMENT => "post the comment on",
                            github_edits::REVIEW => "send the review of",
                            github_edits::REPLY => "post the reply on",
                            github_edits::RESOLVE => "resolve the thread on",
                            github_edits::UNRESOLVE => "reopen the thread on",
                            _ => "update",
                        };
                        let number = row.effect.payload["target"]["number"]
                            .as_u64()
                            .map_or_else(|| "a pull request".into(), |n| format!("#{n}"));
                        notices.push(Notice::Failed {
                            id: id.clone(),
                            text: format!("Couldn't {what} {number} on GitHub: {reason}"),
                        });
                    }
                    Some(_) | None => notices.push(Notice::ClearFailure(id)),
                }
            }
            cx.update(|cx| {
                for notice in notices {
                    match notice {
                        Notice::Failed { id, text } if told.insert(id.clone()) => {
                            let about = about(&id);
                            let retry = move |_: &mut gpui::Window, cx: &mut App| {
                                apply(GithubEditAction::Retry { id: id.clone() }, cx);
                            };
                            say(Outcome::error(text).about(about).action("Retry", retry), cx);
                        }
                        Notice::Done(text) => say(Outcome::success(text), cx),
                        Notice::Overridden(text) => say(Outcome::warning(text), cx),
                        Notice::ClearFailure(id) if told.remove(&id) => clear(about(&id), cx),
                        Notice::ClearFailure(_) | Notice::Failed { .. } => {}
                    }
                }
            });
        }
    })
}
