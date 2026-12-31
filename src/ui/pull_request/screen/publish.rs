//! Publishing a local pull request to GitHub: a row of the properties where one on GitHub has its host's (in
//! the work panel's menu while they're away), and what's asked first. What goes is `ar_tasks::hosted::publish`'s
//! to say; until GitHub has it, the pull request is a local one, which only can't be approved or merged.

use gpui::{AnyElement, App, Context, IntoElement as _, SharedString, StatefulInteractiveElement as _, Window};

use super::PullRequestScreen;
use crate::ui::host_mark::publish_row;
use crate::ui::icons::IconName;
use crate::ui::question::Question;
use ar_tasks::Host;
use ar_tasks::hosted::publish::{Offer, PublishAction, offer};

/// How publishing it stands.
pub(super) enum Publish {
    /// It can be, and why it couldn't the last time.
    Ready {
        offer: Offer,
        scope: String,
        failed: Option<String>,
    },
    /// Not now, and why.
    Held(String),
    Going,
}

impl Publish {
    pub(super) fn label(&self) -> &'static str {
        if matches!(self, Self::Going) { "Publishing…" } else { "Publish to GitHub" }
    }

    /// Why it can't be now.
    pub(super) fn held(&self) -> Option<String> {
        match self {
            Self::Ready { .. } => None,
            Self::Held(why) => Some(why.clone()),
            Self::Going => Some("It's on its way".into()),
        }
    }

    pub(super) fn offer(&self) -> Option<&Offer> {
        match self {
            Self::Ready { offer, .. } => Some(offer),
            Self::Held(_) | Self::Going => None,
        }
    }
}

impl PullRequestScreen {
    /// How publishing it stands; none when it isn't a pull request that could be.
    pub(super) fn publish(&self, cx: &App) -> Option<Publish> {
        let reviews = self.reviews.read(cx);
        let review = reviews.get(self.id).filter(|review| review.remote.is_none())?;
        if self.is_publishing(cx) {
            return Some(Publish::Going);
        }
        let scope = reviews.publishes_to(self.id, cx)?;
        let outgoing = reviews.outgoing(self.id);
        let sent = outgoing.publishing();
        let failed = sent.map(|sent| sent.error.clone().unwrap_or_else(|| "It couldn't be sent".into()));
        Some(match offer(review, reviews.git(self.id)) {
            Ok(offer) => Publish::Ready { offer, scope, failed },
            Err(why) => Publish::Held(why),
        })
    }

    pub(super) fn is_publishing(&self, cx: &App) -> bool {
        let reviews = self.reviews.read(cx);
        reviews.get(self.id).is_some_and(|review| review.remote.is_none())
            && reviews.outgoing(self.id).publishing().is_some_and(|sent| !sent.failed)
    }

    pub(super) fn render_publish(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let publish = self.publish(cx)?;
        let tip = match &publish {
            Publish::Ready { failed, .. } => failed.as_ref().map(|why| format!("Couldn't publish it: {why}")),
            Publish::Held(why) => Some(why.clone()),
            Publish::Going => None,
        };
        let ready = publish.offer().is_some();
        let row = publish_row("review-publish", Host::Github, publish.label(), ready, tip.map(SharedString::from), cx);
        Some(if ready {
            row.on_click(cx.listener(|this, _, window, cx| this.confirm_publish(window, cx))).into_any_element()
        } else {
            row.into_any_element()
        })
    }

    /// Asks before it's published, as it's shown now: what's said while it's asked stays here.
    pub(super) fn confirm_publish(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Publish::Ready { offer, scope, .. }) = self.publish(cx) else { return };
        let id = self.id;
        let question = Question {
            id: "publish",
            glyph: IconName::GitPullRequest,
            title: format!("Publish {id} to GitHub?").into(),
            text: what_goes(&offer, &scope).into(),
            yes: "Publish",
        };
        question.ask(window, cx, move |cx| {
            let threads = offer.threads.iter().map(|going| (going.n, going.comments)).collect();
            let start = PublishAction::Start { review: id, head: offer.head.clone(), threads };
            crate::ui::github_sync::apply(start, cx);
        });
    }
}

/// What publishing does, in words: where it goes, and which comments with it.
fn what_goes(offer: &Offer, scope: &str) -> String {
    let Offer { branch, base, sent, kept, .. } = offer;
    let does = format!("Pushes {branch} to origin and opens a pull request into {base} in {scope}.");
    comments_go(*sent, *kept).map_or_else(|| does.clone(), |comments| format!("{does} {comments}"))
}

fn comments_go(sent: usize, kept: usize) -> Option<String> {
    let go = if sent == 1 { "goes" } else { "go" };
    let stay = if kept == 1 { "stays" } else { "stay" };
    Some(match (sent, kept) {
        (0, 0) => return None,
        (0, 1) => "Its comment stays in Agent Hub.".into(),
        (0, _) => format!("Its {kept} comments stay in Agent Hub."),
        (1, 0) => "Your comment goes with it.".into(),
        (_, 0) => format!("Your {sent} comments go with it."),
        _ => format!("{sent} of your comments {go} with it, {kept} {stay} in Agent Hub."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_says_where_it_goes_and_how_many_comments_with_it() {
        let said = |sent, kept| comments_go(sent, kept);
        assert_eq!(said(0, 0), None);
        assert_eq!(said(0, 1).unwrap(), "Its comment stays in Agent Hub.");
        assert_eq!(said(0, 4).unwrap(), "Its 4 comments stay in Agent Hub.");
        assert_eq!(said(1, 0).unwrap(), "Your comment goes with it.");
        assert_eq!(said(2, 0).unwrap(), "Your 2 comments go with it.");
        assert_eq!(said(1, 1).unwrap(), "1 of your comments goes with it, 1 stays in Agent Hub.");
        assert_eq!(said(2, 3).unwrap(), "2 of your comments go with it, 3 stay in Agent Hub.");
    }
}
