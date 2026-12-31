//! The panel of a piece of work: a bar with its state and the one thing to do next, with the rest in a "…" menu, over
//! its tabs. Where it stands is [`ar_tasks::work`]'s to say, from what's stored. What Details shows is the page's that
//! has the panel, as are the menu's rows that are only about that page. Where the page has no room for the panel, or it's
//! hidden, the bar's state, button and menu are in the title bar ([`WorkPanel::compact`]).

mod checks;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};

use super::outcomes::{Outcome, say};
use super::question::Question;
use crate::pull_requests::PullRequests;
use crate::ui::assets::host_icon;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Tab, Tabs};
use crate::ui::person_card::with_card;
use crate::ui::sizes::{IconSize, SizeExt as _, Type, space};
use crate::ui::work_circle::{Look, work_circle};
use ar_tasks::hosted::github_edits;
use ar_tasks::model::Verdict;
use ar_tasks::pull_request_checks::ChecksAction;
use ar_tasks::work::{Act, Offer, State, Work};
use ar_tasks::{Host, Party, PullRequest, PullRequestHost, PullRequestId};

/// The bar and the row of tabs, as high as a page's title and its toolbar beside them.
const BAR: Pixels = px(44.);
/// The button's place in the title bar, as wide for every word so that nothing beside it moves.
const COMPACT_BUTTON: Pixels = px(108.);
/// Where a reason in the menu goes on to the next line.
const REASON_WIDTH: Pixels = px(240.);
/// How strongly the state's color covers the bar.
const TINT: f32 = 0.14;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelTab {
    Details,
    Checks,
}

const TABS: [PanelTab; 2] = [PanelTab::Details, PanelTab::Checks];

/// What the page puts under Details.
type Details = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// What such a row does.
type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// A row of the menu that's only about the page the panel is on.
#[derive(Clone)]
pub struct Extra {
    pub label: SharedString,
    pub glyph: IconName,
    /// Why it can't be done now.
    pub off: Option<SharedString>,
    pub run: Run,
}

pub struct WorkPanel {
    id: PullRequestId,
    reviews: Entity<PullRequests>,
    details: Details,
    /// The page's own rows of the menu.
    pub extras: Vec<Extra>,
    /// It's under the page's text rather than beside it, with its bar in the title bar.
    pub stacked: bool,
    tab: PanelTab,
    /// What has the keys on the page, which a tab picked gives them back to.
    page: FocusHandle,
    /// The keyboard on the tabs.
    tabs: FocusHandle,
    /// The checks whose logs are open, by name, and what those say.
    open: HashSet<String>,
    logs: HashMap<String, SharedString>,
    reading: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// How a state looks: its icon and color, and whether the bar takes that color.
fn look(state: &State, cx: &App) -> (IconName, Hsla, bool) {
    let theme = cx.theme();
    match state {
        State::Merged => (IconName::GitMerge, theme.success, false),
        State::Closed => (IconName::CircleX, theme.muted_foreground, false),
        State::Merging => (IconName::CircleHalf, theme.primary, false),
        State::MergeFailed(_) => (IconName::TriangleAlert, theme.danger, true),
        State::Unsent(_) => (IconName::Chat, theme.foreground, false),
        State::Draft => (IconName::GitPullRequest, theme.muted_foreground, false),
        State::Conflict(_) => (IconName::TriangleAlert, theme.warning, true),
        State::ChecksFailed(_) => (IconName::GitPullRequest, theme.danger, true),
        State::ChangesRequested => (IconName::SentBack, theme.warning, false),
        State::ChecksRunning(_) => (IconName::GitPullRequest, theme.warning, false),
        State::Behind(_) => (IconName::ArrowDown, theme.warning, false),
        State::Waiting(_) => (IconName::Clock, theme.muted_foreground, false),
        State::Ready => (IconName::GitPullRequest, theme.success, true),
        State::NoPullRequest(_) => (IconName::GitBranch, theme.foreground, false),
    }
}

fn act_icon(act: Act) -> IconName {
    match act {
        Act::Merge | Act::MergeAnyway => IconName::GitMerge,
        Act::Approve => IconName::Check,
        Act::Retry | Act::RunChecks => IconName::RotateCw,
        Act::SendBack => IconName::SentBack,
        Act::Fix => IconName::Wrench,
        Act::Update => IconName::RefreshCw,
        Act::CreatePullRequest => IconName::GitPullRequest,
        Act::Close => IconName::CircleX,
    }
}

impl WorkPanel {
    /// The panel of pull request `id`, whose page draws its `details`.
    pub fn new(
        id: PullRequestId,
        reviews: Entity<PullRequests>,
        page: FocusHandle,
        details: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let watch = cx.observe(&reviews, |this, _, cx| {
            this.read_logs(cx);
            cx.notify();
        });
        Self {
            id,
            reviews,
            details: Rc::new(details),
            extras: Vec::new(),
            stacked: false,
            tab: PanelTab::Details,
            page,
            tabs: cx.focus_handle(),
            open: HashSet::new(),
            logs: HashMap::new(),
            reading: Task::ready(()),
            _subscriptions: vec![watch],
        }
    }

    fn work(&self, cx: &App) -> Option<Work> {
        self.reviews.read(cx).work(self.id, cx)
    }

    fn review<'a>(&self, cx: &'a App) -> Option<&'a PullRequest> {
        self.reviews.read(cx).get(self.id)
    }

    /// The state in words. One that's ready but can't be answered yet says why instead.
    fn words(&self, work: &Work, cx: &App) -> String {
        let held = work.next.as_ref().and_then(|next| next.off.clone()).filter(|_| work.state == State::Ready);
        let base = self.reviews.read(cx).seen(self.id, cx).and_then(|seen| seen.base);
        held.unwrap_or_else(|| work.state.words(base.as_deref(), |party| super::avatar::name(party, cx)))
    }

    /// Whose faces are beside the state: those it waits on, else who asked, unless that's the operator's own work.
    fn faces(&self, work: &Work, cx: &App) -> Vec<Party> {
        if let State::Waiting(who) = &work.state {
            return who.clone();
        }
        let author = self.review(cx).and_then(|review| review.created_by.party());
        author.filter(|author| !author.is_operator()).into_iter().collect()
    }

    /// The state's icon, how many where it counts something, and the faces.
    fn render_state(&self, work: &Work, cx: &App) -> impl IntoElement + use<> {
        let (glyph, color, _) = look(&work.state, cx);
        let held = work.state == State::Ready && work.next.as_ref().is_some_and(|next| next.off.is_some());
        let color = if held { cx.theme().muted_foreground } else { color };
        let words = SharedString::from(self.words(work, cx));
        let count = match work.state {
            State::Unsent(count) | State::Behind(count) => Some(count),
            _ => None,
        };
        let faces = self.faces(work, cx).into_iter().enumerate().map(|(index, party)| {
            let face = super::avatar::face_on_card(&party, IconSize::Lg, cx);
            with_card(("work-face", index), &party, div().flex_none().child(face))
        });
        let mark = match work.state {
            State::Merging => work_circle("work-merging", IconSize::Md, Look::Working).into_any_element(),
            _ => icon(glyph, IconSize::Md).text_color(color).into_any_element(),
        };
        h_flex()
            .flex_none()
            .gap(space::S)
            .child(
                h_flex()
                    .id("work-state")
                    .role(gpui::Role::Status)
                    .aria_label(words.clone())
                    .gap(space::XS)
                    .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
                    .child(mark)
                    .children(count.map(|count| {
                        div().typeset(Type::Label, cx).text_color(color).child(SharedString::from(count.to_string()))
                    })),
            )
            .children(faces)
    }

    /// The one thing to do next.
    fn render_next(&self, work: &Work, cx: &mut Context<Self>) -> Option<Button> {
        let Offer { act, off } = work.next.clone()?;
        let merging = work.state == State::Merging;
        let tip = off.clone().unwrap_or_else(|| self.tip(act, work, cx));
        let solid = matches!(work.state, State::Ready) && off.is_none();
        Some(
            Button::new("work-next")
                .icon(icon(act_icon(act), IconSize::Sm))
                .label(act.label())
                .small()
                .h_7()
                .map(|button| if solid { button.success() } else { button.secondary() })
                .when(merging, |button| button.loading(true).accessibility_label("Merging…"))
                .disabled(off.is_some())
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, window, cx| this.run(act, window, cx))),
        )
    }

    /// What the button does, where its word leaves something out.
    fn tip(&self, act: Act, work: &Work, cx: &App) -> String {
        let hosted = self.hosted(cx);
        match act {
            Act::Merge if hosted => "Squash and merge on GitHub, where the repo allows it".into(),
            Act::Merge => "Approve and merge: Ctrl+Enter".into(),
            Act::Approve => "Approve: Ctrl+Enter".into(),
            Act::SendBack if self.only_private(cx) => "Send only to your bots: Ctrl+Enter".into(),
            Act::SendBack => "Send your comments: Ctrl+Enter".into(),
            Act::Fix => "Ask the agent to fix it".into(),
            Act::Update => "Ask the agent to rebase it".into(),
            Act::CreatePullRequest => "Ask the agent to open a pull request".into(),
            Act::Retry => self.words(work, cx),
            Act::MergeAnyway | Act::RunChecks | Act::Close => act.label().into(),
        }
    }

    fn hosted(&self, cx: &App) -> bool {
        self.review(cx).is_some_and(|review| review.host() == PullRequestHost::Github)
    }

    /// Whether all that's written stays in Agent Hub, for the bots.
    fn only_private(&self, cx: &App) -> bool {
        self.hosted(cx) && self.reviews.read(cx).only_private(self.id)
    }

    /// The "…" menu, or its place while there's nothing in it.
    fn render_menu(&self, work: &Work, cx: &mut Context<Self>) -> AnyElement {
        let url = self.review(cx).and_then(|review| review.remote.as_ref()?.url.clone());
        let (more, extras) = (work.more.clone(), self.extras.clone());
        let slot = div().flex_none().size_7();
        if more.is_empty() && extras.is_empty() && url.is_none() {
            return slot.into_any_element();
        }
        let view = cx.weak_entity();
        let menu = move |menu: PopupMenu, _: &mut Window, cx: &mut Context<PopupMenu>| {
            let (close, rest): (Vec<_>, Vec<_>) = more.iter().cloned().partition(|offer| offer.act == Act::Close);
            let row = |offer: Offer, cx: &App| {
                let (act, view) = (offer.act, view.clone());
                let glyph = icon(act_icon(act), IconSize::Sm);
                let label = if act == Act::Update { "Update branch" } else { act.label() };
                let item = menu_row(label.into(), glyph, offer.off.map(SharedString::from), cx);
                let item = if act == Act::Close { item.danger() } else { item };
                item.on_click(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.run(act, window, cx));
                })
            };
            let mut menu = rest.into_iter().fold(menu, |menu, offer| menu.item(row(offer, cx)));
            for extra in &extras {
                let run = extra.run.clone();
                let glyph = icon(extra.glyph, IconSize::Sm);
                let item = menu_row(extra.label.clone(), glyph, extra.off.clone(), cx);
                menu = menu.item(item.on_click(move |_, window, cx| run(window, cx)));
            }
            if let Some(url) = &url {
                let url = url.clone();
                let item = menu_row("GitHub".into(), host_icon(Host::Github).size(IconSize::Sm.px()), None, cx);
                menu = menu.item(item.on_click(move |_, _, cx| cx.open_url(&url)));
            }
            close.into_iter().fold(menu, |menu, offer| menu.item(row(offer, cx)))
        };
        let button = Button::new("work-more")
            .icon(icon(IconName::Ellipsis, IconSize::Md))
            .ghost()
            .size_7()
            .accessibility_label("More actions")
            .tooltip("More actions")
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, menu);
        slot.child(button).into_any_element()
    }

    /// The bar's state, button and menu, for the title bar.
    pub fn compact(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let work = self.work(cx)?;
        Some(
            h_flex()
                .id("work-compact")
                .flex_none()
                .gap(space::S)
                .child(self.render_state(&work, cx))
                .child(h_flex().min_w(COMPACT_BUTTON).justify_end().children(self.render_next(&work, cx)))
                .child(self.render_menu(&work, cx))
                .into_any_element(),
        )
    }

    fn render_bar(&self, work: &Work, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (_, color, tinted) = look(&work.state, cx);
        // Ready, but not to be answered yet: nothing is lit.
        let tinted = tinted && !(work.state == State::Ready && work.next.as_ref().is_some_and(|n| n.off.is_some()));
        let border = cx.theme().border;
        h_flex()
            .id("work-bar")
            .flex_none()
            .h(BAR)
            .pl(space::L)
            .pr(space::S)
            .gap(space::S)
            .border_b_1()
            .border_color(if tinted { border.blend(color.opacity(TINT * 2.)) } else { border })
            .when(tinted, |bar| bar.bg(color.opacity(TINT)))
            .child(self.render_state(work, cx))
            .child(div().flex_1())
            .children(self.render_next(work, cx))
            .child(self.render_menu(work, cx))
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (name, glyph, color) = self.checks_mark(cx);
        let tabs = vec![
            Tab::icon("work-tab-details", "Details", IconName::Info),
            Tab::icon("work-tab-checks", name, glyph).colored(color),
        ];
        let view = cx.weak_entity();
        let selected = TABS.iter().position(|tab| *tab == self.tab).unwrap_or_default();
        let tabs = Tabs::new("work-tabs", self.tabs.clone(), tabs, selected, move |index, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.tab = TABS[index];
                this.page.focus(window, cx);
                cx.notify();
            });
        });
        // What's done to the tab shown ends its row.
        let actions = (self.tab == PanelTab::Checks).then(|| self.render_run_again(cx)).flatten();
        h_flex().flex_none().h(BAR).px(space::S).gap(space::S).child(tabs).child(div().flex_1()).children(actions)
    }

    /// Does `act`, if it's still offered.
    fn run(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let Some(work) = self.work(cx) else { return };
        let offered = work.next.iter().chain(&work.more).any(|offer| offer.act == act && offer.off.is_none());
        let Some(key) = self.review(cx).filter(|_| offered).map(PullRequest::key) else { return };
        let (id, hosted) = (self.id, self.hosted(cx));
        let yours = self.reviews.read(cx).seen(id, cx).is_some_and(|seen| seen.yours);
        match act {
            Act::Merge if hosted && yours => super::github_sync::land(id, true, cx),
            Act::Merge if !hosted => self.answer(Verdict::Approved, cx),
            // Someone else's code, and what the gate stops, are asked about.
            Act::Merge | Act::MergeAnyway => self.ask_to_merge(act == Act::MergeAnyway, window, cx),
            Act::Approve => self.answer(Verdict::Approved, cx),
            Act::SendBack => {
                // GitHub takes no request for changes from its author, and a private one goes nowhere.
                let comments = self.only_private(cx) || (hosted && yours);
                self.answer(if comments { Verdict::Commented } else { Verdict::ChangesRequested }, cx);
            }
            Act::Retry if hosted => {
                let outgoing = self.reviews.read(cx).outgoing(id);
                let refused = outgoing.rows.iter().find(|row| row.kind == github_edits::MERGE && row.failed);
                if let Some(row) = refused {
                    super::github_sync::retry(row.id.clone(), cx);
                }
            }
            Act::Fix | Act::Update | Act::Retry | Act::CreatePullRequest => {
                self.reviews.update(cx, |_, cx| PullRequests::ask(id, act, cx));
                let to = match act {
                    Act::Fix => "fix",
                    Act::Update => "rebase",
                    _ => "merge",
                };
                say(Outcome::success(format!("Asked the agent to {to} {key}")), cx);
            }
            Act::RunChecks => {
                crate::data::apply(ar_data::Actor::Operator, ChecksAction::Rerun { review: id, name: None }, cx);
            }
            Act::Close => {
                let title = self.review(cx).map_or_default(|review| review.title.clone());
                let question = Question {
                    id: "close",
                    glyph: IconName::CircleX,
                    title: format!("Close {key}?").into(),
                    text: title.into(),
                    yes: "Close",
                };
                let reviews = self.reviews.clone();
                question.ask(window, cx, move |cx| {
                    if hosted {
                        super::github_sync::land(id, false, cx);
                    } else {
                        reviews.update(cx, |reviews, cx| reviews.answer(id, Verdict::Closed, cx));
                    }
                });
            }
        }
    }

    fn answer(&self, verdict: Verdict, cx: &mut Context<Self>) {
        let id = self.id;
        self.reviews.update(cx, |reviews, cx| reviews.answer(id, verdict, cx));
    }

    /// Asks before it's merged, which can't be taken back.
    fn ask_to_merge(&self, anyway: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review(cx) else { return };
        let into = self.reviews.read(cx).seen(self.id, cx).and_then(|seen| seen.base);
        let question = Question {
            id: "merge",
            glyph: IconName::GitMerge,
            title: merge_question(&review.key(), into.as_deref(), anyway).into(),
            text: review.title.clone().into(),
            yes: if anyway { "Merge anyway" } else { "Merge" },
        };
        let (id, reviews) = (self.id, self.reviews.clone());
        question.ask(window, cx, move |cx| {
            if anyway {
                reviews.update(cx, |reviews, cx| reviews.answer_anyway(id, cx));
            } else {
                super::github_sync::land(id, true, cx);
            }
        });
    }

    /// Ctrl+Enter: the button's, where that answers the pull request. A merge on GitHub takes a click.
    pub fn press(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.work(cx).and_then(|work| work.next).filter(|next| next.off.is_none());
        let Some(act) = next.map(|next| next.act) else { return };
        if matches!(act, Act::Approve | Act::SendBack) || (act == Act::Merge && !self.hosted(cx)) {
            self.run(act, window, cx);
        }
    }
}

/// A row of the menu. One that's off says why under its name.
fn menu_row(label: SharedString, glyph: Icon, off: Option<SharedString>, cx: &App) -> PopupMenuItem {
    let Some(why) = off else { return PopupMenuItem::new(label).icon(glyph) };
    let name = SharedString::from(format!("{label}: {why}"));
    let muted = cx.theme().muted_foreground;
    PopupMenuItem::element(move |_, cx| {
        v_flex().py(space::XS).child(label.clone()).child(
            div().w(REASON_WIDTH).whitespace_normal().typeset(Type::Meta, cx).text_color(muted).child(why.clone()),
        )
    })
    .icon(glyph)
    .accessibility_label(name)
    .disabled(true)
}

/// What's asked before pull request `key` is merged into branch `into`.
fn merge_question(key: &str, into: Option<&str>, anyway: bool) -> String {
    let into = into.map_or_default(|base| format!(" into {base}"));
    let anyway = if anyway { " anyway" } else { "" };
    format!("Merge {key}{into}{anyway}?")
}

impl Render for WorkPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let details = self.details.clone();
        let content = match self.tab {
            PanelTab::Details => details(window, cx),
            PanelTab::Checks => self.render_checks(cx),
        };
        let tabs = self.render_tabs(cx);
        let panel = v_flex().id("work-panel").role(gpui::Role::Group).aria_label("Work").w_full();
        if self.stacked {
            return panel.child(tabs).child(content);
        }
        panel
            .h_full()
            .children(self.work(cx).map(|work| self.render_bar(&work, cx)))
            .child(tabs)
            .child(div().flex_1().min_h_0().child(div().size_full().overflow_y_scrollbar().child(content)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_is_asked_about_by_key_and_branch() {
        assert_eq!(merge_question("PR-12", Some("main"), false), "Merge PR-12 into main?");
        assert_eq!(merge_question("demo#17", Some("release"), true), "Merge demo#17 into release anyway?");
        assert_eq!(merge_question("PR-12", None, false), "Merge PR-12?");
    }
}
