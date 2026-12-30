//! The bar under the title, the same on Overview and Files: the tabs, what
//! the work adds up to and where it lands on the left; Merge and the answer
//! on the right. What only one tab uses is in that tab. As the main area
//! narrows the branches go first, to the properties, then the totals, to
//! Files, and all but the one decision to make, to a menu.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex};

use super::{MergeBy, PullRequestScreen, ScreenEvent, ScreenTab};
use crate::ui::breadcrumbs::NARROW;
use crate::ui::copy_button::CopyFeedback;
use crate::ui::files::line_counts;
use crate::ui::hover_card::{Target as Link, hover_link};
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Tab, Tabs};
use crate::ui::pull_request::status_chip;
use crate::ui::resize_handle::{pane_visible, workspace_width};
use crate::ui::sizes::{IconSize, SizeExt as _, Type, space};
use ar_store::ui_state::Pane;
use ar_tasks::PullRequestHost;
use ar_tasks::hosted::github_edits;
use ar_tasks::model::{Actor, PullRequestState};
use ar_tasks::pull_request_checks::Gate;

/// The least width of the main area that has the branches beside the tabs.
const BRANCHES_FROM: f32 = 800.;
/// The bar's height, whatever is in it.
const HEIGHT: Pixels = px(44.);
/// The answer button, wide enough for "Request changes · 99".
const ANSWER_WIDTH: f32 = 188.;
/// GitHub's Merge, so the bar doesn't shift while it says Merging… or Retry merge after GitHub refused.
const MERGE_WIDTH: f32 = 124.;
/// The base branch is cut short only past this: the work's own branch gives way first.
const BASE_WIDTH: f32 = 160.;

/// Something the bar does, as a button or, folded away, as a row of the menu.
struct Act {
    label: SharedString,
    glyph: IconName,
    tip: SharedString,
    disabled: bool,
}

/// What a row of the menu does.
type OnPick = Rc<dyn Fn(&mut PullRequestScreen, &mut Window, &mut Context<PullRequestScreen>)>;

/// Merge as it stands, and whom it asks.
struct Merge {
    act: Act,
    by: MergeBy,
    width: Option<f32>,
    /// It's the one thing left to decide: the pull request is approved, or merging it already began.
    leads: bool,
}

impl PullRequestScreen {
    /// Whether the main area has room for the branches in the bar; the properties name them otherwise.
    pub(super) fn branches_in_bar(window: &Window, cx: &gpui::App) -> bool {
        workspace_width(window, cx) >= px(BRANCHES_FROM)
    }

    /// Whether the totals are over the list of files instead of in the bar, and what isn't the
    /// decision to make is in the bar's menu.
    pub(super) fn bar_is_narrow(window: &Window, cx: &gpui::App) -> bool {
        workspace_width(window, cx) < px(NARROW)
    }

    /// The lines added and removed in all, once they're read.
    pub(super) fn render_totals(&self, cx: &gpui::App) -> Option<AnyElement> {
        let (additions, deletions) =
            self.files().iter().fold((0, 0), |(a, d), file| (a + file.additions, d + file.deletions));
        (additions + deletions > 0).then(|| line_counts(additions, deletions, cx).into_any_element())
    }

    pub(super) fn render_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        const TABS: [ScreenTab; 2] = [ScreenTab::Overview, ScreenTab::Files];
        let tabs = vec![
            Tab::label("review-tab-overview", "Overview", "Overview"),
            Tab::label("review-tab-files", "Files", "Files"),
        ];
        let view = cx.weak_entity();
        let selected = TABS.iter().position(|tab| *tab == self.tab).unwrap_or_default();
        let tabs = Tabs::new("review-tabs", self.tabs.clone(), tabs, selected, move |index, window, cx| {
            let _ = view.update(cx, |this, cx| this.show_tab(TABS[index], window, cx));
        });
        let narrow = Self::bar_is_narrow(window, cx);
        let branches = Self::branches_in_bar(window, cx).then(|| self.render_lands(cx)).flatten();
        h_flex()
            .id("review-toolbar")
            .flex_none()
            .min_h(HEIGHT)
            // A tab's label is on the title's edge.
            .pl(space::L)
            .pr(space::M)
            .gap(space::S)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(tabs)
            .children((!narrow).then(|| self.render_totals(cx)).flatten())
            .child(h_flex().flex_1().min_w_0().children(branches))
            .children(self.render_pinning(cx))
            .child(self.render_actions(narrow, cx))
    }

    fn show_tab(&mut self, tab: ScreenTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab != ScreenTab::Files {
            self.close_find(window, cx);
        }
        // Out of a box the other tab doesn't show.
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Where the work lands, as a pull request shows it: `main ← work`, each
    /// branch copied by a click. Nothing for a review without branches.
    fn render_lands(&self, cx: &gpui::App) -> Option<impl IntoElement + use<>> {
        let lands = self.lands.as_ref()?;
        Some(
            h_flex()
                .id("review-lands")
                .role(gpui::Role::Group)
                .aria_label(format!("{} ← {}", lands.base, lands.head))
                .min_w_0()
                .gap(space::XS)
                .overflow_hidden()
                .child(
                    CopyFeedback::chip(&self.copy, "review-base-branch".into(), lands.base.clone(), cx)
                        .flex_shrink_0()
                        .max_w(px(BASE_WIDTH)),
                )
                .child(icon(IconName::ArrowLeft, IconSize::Sm).flex_none().text_color(cx.theme().muted_foreground))
                .child(CopyFeedback::chip(&self.copy, "review-head-branch".into(), lands.head.clone(), cx)),
        )
    }

    /// That the changes aren't the ones asked about yet, or why they can't be. It takes only free
    /// room, so nothing makes way for it.
    fn render_pinning(&self, cx: &gpui::App) -> Option<impl IntoElement + use<>> {
        let said = SharedString::from(self.pinning(cx).filter(|_| self.open(cx))?);
        let tip = said.clone();
        Some(
            div()
                .id("review-pinning")
                .role(gpui::Role::Status)
                .aria_label(said.clone())
                .max_w(px(320.))
                .min_w_0()
                .truncate()
                .typeset(Type::Meta, cx)
                .text_color(cx.theme().muted_foreground)
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(said),
        )
    }

    /// That the author's agent is merging it, as it was told to.
    fn agent_merging(&self, cx: &gpui::App) -> Option<SharedString> {
        let review = self.reviews.read(cx).get(self.id).filter(|review| review.awaits_agent_merge())?;
        let who = match &review.created_by {
            Actor::Operator | Actor::App => "The agent".into(),
            author => self.name(author, cx),
        };
        Some(format!("{who} is merging it").into())
    }

    /// On GitHub it stays open once approved, for whoever merges it.
    fn approved_on_github(&self, cx: &gpui::App) -> bool {
        self.on_github(cx) && self.reviews.read(cx).get(self.id).is_some_and(|r| r.approved_by(&Actor::Operator))
    }

    /// Merge, while the pull request is open and there's something to merge.
    fn merge(&self, cx: &gpui::App) -> Option<Merge> {
        let reviews = self.reviews.read(cx);
        let review = reviews.get(self.id).filter(|_| self.open(cx))?;
        let pending = reviews.pending(self.id);
        if review.host() == PullRequestHost::Github {
            let outgoing = reviews.outgoing(self.id);
            // A refused merge offers Retry in its place, instead of looking busy until retried elsewhere.
            let retry = outgoing
                .rows
                .iter()
                .find(|row| row.kind == github_edits::MERGE && row.failed)
                .map(|row| row.id.clone());
            let merging = outgoing.merging().is_some() && retry.is_none();
            let closing = outgoing.closing().is_some();
            // GitHub's own required checks, which Merge waits on (approving doesn't).
            let gate = self.hosted_reasons(cx);
            let label = match (&retry, merging) {
                (Some(_), _) => "Retry merge",
                (None, true) => "Merging…",
                (None, false) => "Merge",
            };
            let tip = if merging {
                "Merging on GitHub…".into()
            } else if closing {
                "Closing on GitHub…".into()
            } else if gate.is_empty() {
                "Squash and merge on GitHub, where the repo allows it".into()
            } else {
                format!("Can't merge yet: {}", gate.join("; ")).into()
            };
            return Some(Merge {
                act: Act {
                    label: label.into(),
                    glyph: IconName::GitMerge,
                    tip,
                    disabled: merging || closing || !gate.is_empty(),
                },
                leads: pending == 0 && (merging || retry.is_some() || self.approved_on_github(cx)),
                by: retry.map_or(MergeBy::Host, MergeBy::HostAgain),
                width: Some(MERGE_WIDTH),
            });
        }
        let agent_merging = self.agent_merging(cx);
        let merges = reviews.request(self.id).is_some_and(|request| request.merges().is_some())
            && self.loaded.as_ref().and_then(|loaded| loaded.as_ref().ok()).is_some_and(|loaded| loaded.commits > 0);
        if agent_merging.is_none() && (pending > 0 || !merges) {
            return None;
        }
        let stopped = self.held(cx).or_else(|| self.conflicts().map(|(reason, _)| reason)).map(SharedString::from);
        // What the repo's checks, the fetch and the rebase still ask for before it merges: the
        // operator can merge anyway, which the timeline records. It keeps that name while the agent
        // merges, so that nothing shifts.
        let gate = self.gate_reasons(Gate::Merge, cx);
        let anyway = stopped.is_none() && !gate.is_empty();
        let blocked = agent_merging.or(stopped);
        let (label, glyph, by, tip) = if anyway {
            let tip = format!("The merge gate: {}", gate.join("; "));
            ("Merge anyway", IconName::TriangleAlert, MergeBy::Anyway, tip)
        } else {
            ("Merge", IconName::GitMerge, MergeBy::Agent, "Merge without review".to_owned())
        };
        Some(Merge {
            act: Act {
                label: label.into(),
                glyph,
                disabled: blocked.is_some(),
                tip: blocked.unwrap_or_else(|| tip.into()),
            },
            by,
            width: None,
            leads: false,
        })
    }

    /// Approve, or what's written sent as the answer, while the pull request is open.
    fn answer_act(&self, cx: &gpui::App) -> Option<Act> {
        let reviews = self.reviews.read(cx);
        let review = reviews.get(self.id).filter(|_| self.open(cx))?;
        let pending = reviews.pending(self.id);
        let only_private = self.sends_only_private(cx);
        let agent_merging = self.agent_merging(cx);
        let approved_here = self.approved_on_github(cx);
        let approved = approved_here || (agent_merging.is_some() && review.state() == PullRequestState::Approved);
        // Approving leaves the base's freshness to the merge; with comments pending, nothing is approved.
        let refused = (pending == 0)
            .then(|| {
                self.held(cx)
                    .map(SharedString::from)
                    .or_else(|| {
                        let reasons = self.gate_reasons(Gate::Approve, cx);
                        (!reasons.is_empty()).then(|| format!("The merge gate: {}", reasons.join("; ")).into())
                    })
                    .or(agent_merging)
                    .or_else(|| approved_here.then(|| "You approved it".into()))
            })
            .flatten();
        let label = if only_private {
            format!("Send · {pending}")
        } else if pending > 0 {
            format!("Request changes · {pending}")
        } else if approved {
            "Approved".into()
        } else {
            "Approve".into()
        };
        Some(Act {
            label: label.into(),
            glyph: if pending == 0 { IconName::Check } else { IconName::Chat },
            disabled: refused.is_some(),
            tip: refused.unwrap_or_else(|| {
                if only_private { "Only to your bots: Ctrl+Enter".into() } else { "Ctrl+Enter".into() }
            }),
        })
    }

    /// What's decided, at the right: Merge and the answer, or only the one to decide where it's
    /// `narrow`, with the rest in a menu to its left, so that the answer's place never changes.
    fn render_actions(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |id: &'static str, act: Act| {
            Button::new(id)
                .icon(icon(act.glyph, IconSize::Sm))
                .label(act.label)
                .small()
                .disabled(act.disabled)
                .tooltip(act.tip)
        };
        let (mut merge, mut answer) = (self.merge(cx), self.answer_act(cx));
        let mut menu: Vec<(Act, OnPick)> = Vec::new();
        let plain = |label: &'static str, glyph| Act { label: label.into(), glyph, tip: "".into(), disabled: false };
        let mut chat = self.thread.clone();
        if narrow {
            if let Some((thread, _)) = chat.take() {
                let open = move |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                    cx.emit(ScreenEvent::OpenThread(thread.clone()));
                };
                menu.push((plain("Open the chat", IconName::Chats), Rc::new(open)));
            }
            if merge.as_ref().is_some_and(|merge| merge.leads) {
                if let Some(act) = answer.take().filter(|act| !act.disabled) {
                    menu.push((act, Rc::new(|this, _, cx| this.answer_round(cx))));
                }
            } else if let Some(Merge { act, by, .. }) = merge.take() {
                menu.push((act, Rc::new(move |this, window, cx| this.confirm_merge(by.clone(), window, cx))));
            }
        }
        let reviews = self.reviews.read(cx);
        let review = reviews.get(self.id);
        // It's the Ticket property's to do, while that's there.
        let properties = self.properties_below || pane_visible(Pane::ReviewProperties);
        if !properties && review.is_some_and(|review| review.ticket().is_none()) {
            let link = plain("Link to ticket", IconName::Link);
            menu.push((link, Rc::new(|this, window, cx| this.link_ticket(window, cx))));
        }
        // The same of the row that publishes it, in the place of its host's.
        if let Some(publish) = self.publish(cx).filter(|_| !properties) {
            let act = Act {
                label: publish.label().into(),
                glyph: IconName::GitPullRequest,
                tip: "".into(),
                disabled: publish.offer().is_none(),
            };
            menu.push((act, Rc::new(|this, window, cx| this.confirm_publish(window, cx))));
        }
        // How it ended, where the properties don't say it.
        let ended = review
            .filter(|_| !(self.open(cx) || self.tab == ScreenTab::Overview && properties))
            .map(|review| status_chip(review, cx));
        h_flex()
            .flex_none()
            .gap(space::S)
            .children(ended)
            .when(!menu.is_empty(), |this| {
                let view = cx.weak_entity();
                this.child(
                    Button::new("review-more")
                        .icon(icon(IconName::Ellipsis, IconSize::Md))
                        .ghost()
                        .small()
                        .accessibility_label("More actions")
                        .tooltip("More actions")
                        .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |shown, _, _| {
                            menu.iter().fold(shown, |shown, (act, pick)| {
                                let (view, pick) = (view.clone(), pick.clone());
                                shown.item(
                                    PopupMenuItem::new(act.label.clone())
                                        .icon(icon(act.glyph, IconSize::Sm))
                                        .disabled(act.disabled)
                                        .on_click(move |_, window, cx| {
                                            let _ = view.update(cx, |this, cx| pick(this, window, cx));
                                        }),
                                )
                            })
                        }),
                )
            })
            .children(chat.map(|(thread, title)| {
                let target = Link::Thread(thread.clone());
                let button = Button::new("review-thread")
                    .icon(icon(IconName::Chats, IconSize::Md))
                    .ghost()
                    .small()
                    .accessibility_label(format!("Open the chat: {title}"))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(ScreenEvent::OpenThread(thread.clone()))));
                hover_link("review-thread-card", target, button)
            }))
            .children(merge.map(|Merge { act, by, width, .. }| {
                button("review-merge", act)
                    // Alone, it's in the answer's place and as wide.
                    .map(|this| if narrow { this.primary().min_w(px(ANSWER_WIDTH)) } else { this.outline() })
                    .when_some(width.filter(|_| !narrow), |this, width| this.min_w(px(width)))
                    .on_click(cx.listener(move |this, _, window, cx| this.confirm_merge(by.clone(), window, cx)))
            }))
            .children(answer.map(|act| {
                button("review-answer", act)
                    .primary()
                    // The longer label's width, so the bar doesn't shift as it changes.
                    .min_w(px(ANSWER_WIDTH))
                    .on_click(cx.listener(|this, _, _, cx| this.answer_round(cx)))
            }))
    }
}
