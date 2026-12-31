//! The panel of a piece of work: a bar with its state and the one thing to do next, with the rest in a "…" menu, over
//! its tabs. Where it stands is [`ar_tasks::work`]'s to say, from what's stored. What Details shows is the page's that
//! has the panel, as are the files Changes lists there and the menu's rows that are only about that page. Where the page has no room for the panel, or it's
//! hidden, the bar's state, button and menu are in the title bar ([`WorkPanel::compact`]).
//!
//! In a chat it's about the work in the folder of the chat, whose pull request it finds. It draws only the bar there,
//! and what Checks shows: the tabs are the files panel's (`ui::files`).
//!
//! On a ticket it's about the ticket's pull request, or before that the branch in the folder of its agent, and has
//! Changes between its other tabs. The ticket's page gives it both ([`WorkPanel::follow_ticket`]) and shows it only once
//! there's work.
//!
//! Nothing is approved or merged but on the pull request's own page, so elsewhere **Review** opens that in place of what
//! does.

mod checks;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};

use super::outcomes::{Outcome, say};
use super::question::Question;
use crate::pull_requests::PullRequests;
use crate::runner::ThreadRunner;
use crate::ui::app_panel::AppPanel;
use crate::ui::assets::host_icon;
use crate::ui::change_list::{ChangeList, no_changes, totals};
use crate::ui::files::{Folder, line_counts};
use crate::ui::icons::{IconName, icon};
use crate::ui::pages::{open_page, open_review};
use crate::ui::parts::{Tab, Tabs, text_width};
use crate::ui::person_card::with_card;
use crate::ui::sizes::{IconSize, SizeExt as _, Type, space};
use crate::ui::trail;
use crate::ui::work_circle::{Look, work_circle};
use ar_store::ui_state::PageStep;
use ar_tasks::code::Of;
use ar_tasks::hosted::github_edits;
use ar_tasks::model::Verdict;
use ar_tasks::pull_request_checks::ChecksAction;
use ar_tasks::work::{self, Act, ChatWork, Offer, Seen, State, TicketWork, Work};
use ar_tasks::{Host, Party, PullRequest, PullRequestHost, PullRequestId, Task, ThreadRef};

/// The bar and the row of tabs, as high as a page's title and its toolbar beside them.
const BAR: Pixels = px(44.);
/// What the tabs take of their row, with a count of three digits.
const TABS_ROOM: Pixels = px(200.);
/// The button's place in the title bar, as wide for every word so that nothing beside it moves.
const COMPACT_BUTTON: Pixels = px(108.);
/// Where a reason in the menu goes on to the next line.
const REASON_WIDTH: Pixels = px(240.);
/// The height of a tab with nothing in it.
const EMPTY: Pixels = px(200.);
/// The height of the app under a page's text.
const APP: Pixels = px(360.);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelTab {
    Details,
    Changes,
    Checks,
    App,
}

/// What the page puts under Details.
type Details = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// What such a row does.
type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// Opens the file at a path.
type Pick = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Rows at the end of the menu that its page brings whole.
type MenuEnd = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// Where the panel is.
enum On {
    /// The pull request's own page.
    Page(Tabbed, PageFiles),
    Ticket(Tabbed, Ticket),
    Chat(Chat),
}

/// The tabs of a page that shows them here.
struct Tabbed {
    details: Details,
    tab: PanelTab,
    /// The work's app, once it's drawn, for work in a repo.
    app: Option<(Entity<AppPanel>, Subscription)>,
    /// What has the keys on the page, which a tab picked gives them back to.
    page: FocusHandle,
    /// The keyboard on the tabs.
    focus: FocusHandle,
}

impl Tabbed {
    fn new(
        page: FocusHandle,
        details: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
        cx: &mut Context<WorkPanel>,
    ) -> Self {
        Self { details: Rc::new(details), tab: PanelTab::Details, app: None, page, focus: cx.focus_handle() }
    }
}

/// The files the pull request's page shows the changes of.
struct PageFiles {
    /// None until they're read, or while nothing changed.
    list: Option<ChangeList>,
    pick: Pick,
    /// The tab the panel had as the page went to its files, which it goes back to with it.
    before: Option<PanelTab>,
}

/// The ticket whose work it's about, as its page last said ([`WorkPanel::follow_ticket`]).
#[derive(Default)]
struct Ticket {
    /// The agent's work in its folder, while no pull request asks about it.
    branch: Option<TicketBranch>,
    folder: Option<(Entity<Folder>, Subscription)>,
}

struct TicketBranch {
    thread: ThreadRef,
    /// Whether the agent is at work, if it can be asked for something.
    agent: Option<bool>,
}

/// The chat whose work it's about.
struct Chat {
    runner: Entity<ThreadRunner>,
    /// The folder it works in.
    folder: Entity<Folder>,
    _follow: Subscription,
}

impl Chat {
    fn new(runner: Entity<ThreadRunner>, folder: Entity<Folder>, cx: &mut Context<WorkPanel>) -> Self {
        let follow = cx.observe(&folder, |this, _, cx| this.find(cx));
        Self { runner, folder, _follow: follow }
    }

    fn thread(&self, cx: &App) -> ThreadRef {
        let runner = self.runner.read(cx);
        ThreadRef { repo: runner.cwd().to_path_buf(), id: runner.id().to_owned() }
    }

    /// Whether its agent is at work: none where the operator can't ask it for something, before the first message, in a
    /// bot's thread or once it's done.
    fn agent(&self, cx: &App) -> Option<bool> {
        let runner = self.runner.read(cx);
        let asked = !runner.transcript.items.is_empty() && runner.works_for().is_none() && !runner.is_done();
        asked.then(|| runner.is_busy() || runner.in_background())
    }

    /// Its work as it is without a pull request: none before the first message, or while nothing changed.
    fn alone(&self, cx: &App) -> Option<Work> {
        let folder = self.folder.read(cx);
        let there = ChatWork { thread: &self.thread(cx), info: &folder.info, changes: &folder.changes }.is_there();
        let started = !self.runner.read(cx).transcript.items.is_empty();
        (there && started).then(|| work::branch(branch_name(folder), self.agent(cx)))
    }
}

fn branch_name(folder: &Folder) -> &str {
    folder.info.branch.as_deref().unwrap_or("detached HEAD")
}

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
    /// The pull request it's about; none for work that has none.
    id: Option<PullRequestId>,
    reviews: Entity<PullRequests>,
    on: On,
    /// The page's own rows of the menu.
    pub extras: Vec<Extra>,
    /// The page's own menu, which goes on after those.
    pub menu_end: Option<MenuEnd>,
    /// It's under the page's text rather than beside it, with its bar in the title bar.
    pub stacked: bool,
    /// How wide it is, where its page says so.
    pub width: Option<Pixels>,
    /// The checks whose logs are open, by name, and what those say.
    open: HashSet<String>,
    logs: HashMap<String, SharedString>,
    reading: gpui::Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// How a state looks: its icon and color.
fn look(state: &State, cx: &App) -> (IconName, Hsla) {
    let theme = cx.theme();
    match state {
        State::Merged => (IconName::GitMerge, theme.success),
        State::Closed => (IconName::CircleX, theme.muted_foreground),
        State::Merging => (IconName::CircleHalf, theme.primary),
        State::MergeFailed(_) => (IconName::TriangleAlert, theme.danger),
        State::Unsent(_) => (IconName::Chat, theme.foreground),
        State::Draft => (IconName::GitPullRequest, theme.muted_foreground),
        State::Conflict(_) => (IconName::TriangleAlert, theme.warning),
        State::ChecksFailed(_) => (IconName::GitPullRequest, theme.danger),
        State::ChangesRequested => (IconName::SentBack, theme.warning),
        State::ChecksRunning(_) => (IconName::GitPullRequest, theme.warning),
        State::Behind(_) => (IconName::ArrowDown, theme.warning),
        State::Waiting(_) => (IconName::Clock, theme.muted_foreground),
        State::Ready => (IconName::GitPullRequest, theme.success),
        State::NoPullRequest(_) => (IconName::GitBranch, theme.foreground),
    }
}

fn act_icon(act: Act) -> IconName {
    match act {
        Act::Merge | Act::MergeAnyway => IconName::GitMerge,
        Act::Approve => IconName::Check,
        Act::Review => IconName::Eye,
        Act::Retry | Act::RunChecks => IconName::RotateCw,
        Act::SendBack => IconName::SentBack,
        Act::Fix => IconName::Wrench,
        Act::Update => IconName::RefreshCw,
        Act::CreatePullRequest => IconName::GitPullRequest,
        Act::Close => IconName::CircleX,
    }
}

impl WorkPanel {
    /// The panel of pull request `id`, whose page draws its `details` and opens the changed file `pick` is given.
    pub fn new(
        id: PullRequestId,
        reviews: Entity<PullRequests>,
        page: FocusHandle,
        details: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
        pick: impl Fn(&str, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let on = On::Page(Tabbed::new(page, details, cx), PageFiles { list: None, pick: Rc::new(pick), before: None });
        Self::on(on, Some(id), reviews, cx)
    }

    /// The panel of a ticket, whose page draws its `details` and says what its work is.
    pub fn on_ticket(
        reviews: Entity<PullRequests>,
        page: FocusHandle,
        details: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let on = On::Ticket(Tabbed::new(page, details, cx), Ticket::default());
        Self::on(on, None, reviews, cx)
    }

    /// The panel of the work `runner`'s chat does in `folder`.
    pub fn in_chat(
        runner: Entity<ThreadRunner>,
        folder: Entity<Folder>,
        reviews: Entity<PullRequests>,
        cx: &mut Context<Self>,
    ) -> Self {
        let on = On::Chat(Chat::new(runner, folder, cx));
        let mut this = Self::on(on, None, reviews, cx);
        this.find(cx);
        this
    }

    fn on(on: On, id: Option<PullRequestId>, reviews: Entity<PullRequests>, cx: &mut Context<Self>) -> Self {
        let watch = cx.observe(&reviews, |this, _, cx| {
            this.find(cx);
            this.read_logs(cx);
        });
        Self {
            id,
            reviews,
            on,
            extras: Vec::new(),
            menu_end: None,
            stacked: false,
            width: None,
            open: HashSet::new(),
            logs: HashMap::new(),
            reading: gpui::Task::ready(()),
            _subscriptions: vec![watch],
        }
    }

    /// The chat went on in another folder.
    pub fn set_folder(&mut self, folder: Entity<Folder>, cx: &mut Context<Self>) {
        if let On::Chat(chat) = &self.on {
            self.on = On::Chat(Chat::new(chat.runner.clone(), folder, cx));
            self.find(cx);
        }
    }

    /// The folder the agent of its ticket works in, if there's one.
    pub fn set_ticket_folder(&mut self, folder: Option<Entity<Folder>>, cx: &mut Context<Self>) {
        if let On::Ticket(_, ticket) = &mut self.on {
            ticket.folder = folder.map(|folder| {
                let follow = cx.observe(&folder, |_, _, cx| cx.notify());
                (folder, follow)
            });
            cx.notify();
        }
    }

    /// Works out what the work of `ticket` is, before it's drawn: `own` is its latest pull request, and `thread` its
    /// agent's, with whether that's at work if it can be asked for something. Returns whether there's any.
    pub fn follow_ticket(
        &mut self,
        ticket: &Task,
        own: Option<PullRequestId>,
        thread: Option<(ThreadRef, Option<bool>)>,
        cx: &App,
    ) -> bool {
        let On::Ticket(_, at) = &mut self.on else { return false };
        let folder = at.folder.as_ref().map(|(folder, _)| folder.read(cx));
        let here = folder.zip(thread.as_ref()).map(|(folder, (thread, _))| ChatWork {
            thread,
            info: &folder.info,
            changes: &folder.changes,
        });
        let work = self.reviews.read(cx).of_ticket(ticket, own, here);
        at.branch =
            thread.filter(|_| work == Some(TicketWork::Branch)).map(|(thread, agent)| TicketBranch { thread, agent });
        let id = match work {
            Some(TicketWork::PullRequest(id)) => Some(id),
            Some(TicketWork::Branch) | None => None,
        };
        self.set_id(id);
        work.is_some()
    }

    /// Shows its first tab, which has the page's own properties.
    pub fn show_details(&mut self, cx: &mut Context<Self>) {
        if let On::Page(tabbed, _) | On::Ticket(tabbed, _) = &mut self.on {
            tabbed.tab = PanelTab::Details;
            cx.notify();
        }
    }

    /// Takes what Changes lists on the pull request's page.
    pub fn set_files(&mut self, list: Option<ChangeList>) {
        if let On::Page(_, files) = &mut self.on {
            files.list = list;
        }
    }

    /// Has Changes shown as the pull request's page goes to its files, and the tab before it as it leaves them, unless
    /// another was picked there.
    pub fn follow_page(&mut self, on_files: bool, cx: &mut Context<Self>) {
        let On::Page(tabbed, files) = &mut self.on else { return };
        if on_files {
            files.before = Some(tabbed.tab);
            tabbed.tab = PanelTab::Changes;
        } else if let Some(before) = files.before.take().filter(|_| tabbed.tab == PanelTab::Changes) {
            tabbed.tab = before;
        }
        cx.notify();
    }

    fn set_id(&mut self, id: Option<PullRequestId>) {
        if id != self.id {
            self.id = id;
            self.open.clear();
            self.logs.clear();
        }
    }

    /// Looks for the pull request of the chat's work again, as what it's found by may have changed.
    fn find(&mut self, cx: &mut Context<Self>) {
        if let On::Chat(chat) = &self.on {
            let folder = chat.folder.read(cx);
            let of = ChatWork { thread: &chat.thread(cx), info: &folder.info, changes: &folder.changes };
            let id = self.reviews.read(cx).of_chat(of);
            self.set_id(id);
        }
        cx.notify();
    }

    fn work(&self, cx: &App) -> Option<Work> {
        let reviews = self.reviews.read(cx);
        match (&self.on, self.id) {
            (On::Page(..), id) => reviews.work(id?, cx),
            (On::Ticket(..), Some(id)) => Some(reviews.work(id, cx)?.off_page()),
            (On::Ticket(_, ticket), None) => {
                let (folder, at) = (ticket.folder.as_ref()?.0.read(cx), ticket.branch.as_ref()?);
                Some(work::branch(branch_name(folder), at.agent))
            }
            (On::Chat(chat), None) => chat.alone(cx),
            (On::Chat(chat), Some(id)) => {
                let mut seen = reviews.seen(id, cx)?;
                // Where nothing says whose work it is, it's this chat's.
                seen.agent = seen.agent.or_else(|| chat.agent(cx));
                Some(work::work(&seen).off_page())
            }
        }
    }

    fn review<'a>(&self, cx: &'a App) -> Option<&'a PullRequest> {
        self.reviews.read(cx).get(self.id?)
    }

    fn seen(&self, cx: &App) -> Option<Seen> {
        self.reviews.read(cx).seen(self.id?, cx)
    }

    /// Whether it's on the pull request's own page.
    fn on_its_page(&self) -> bool {
        matches!(self.on, On::Page(..))
    }

    /// The state in words. One that's ready but can't be answered yet says why instead.
    fn words(&self, work: &Work, cx: &App) -> String {
        let base = self.seen(cx).and_then(|seen| seen.base);
        work.held.clone().unwrap_or_else(|| work.state.words(base.as_deref(), |party| super::avatar::name(party, cx)))
    }

    /// Whose faces are beside the state: those it waits on, else who asked, unless that's the operator's own work.
    fn faces(&self, work: &Work, cx: &App) -> Vec<Party> {
        if let State::Waiting(who) = &work.state {
            return who.clone();
        }
        let author = self.review(cx).and_then(|review| review.created_by.party());
        author.filter(|author| !author.is_operator()).into_iter().collect()
    }

    /// What the work is called where the path doesn't say it, in a chat or on a ticket: its pull request's key, which
    /// opens it, or else the branch it's on.
    fn render_name(&self, work: &Work, cx: &App) -> Option<AnyElement> {
        if self.on_its_page() {
            return None;
        }
        let name = div().min_w_0().truncate().typeset(Type::Label, cx).text_color(cx.theme().foreground);
        let Some(review) = self.review(cx) else {
            let State::NoPullRequest(branch) = &work.state else { return None };
            return Some(name.child(SharedString::from(branch.clone())).into_any_element());
        };
        let (id, key, title) = (review.id, SharedString::from(review.key()), SharedString::from(review.title.clone()));
        let hovered = cx.theme().primary;
        let name = name
            .id("work-pull-request")
            .role(gpui::Role::Link)
            .aria_label(key.clone())
            .tab_index(0)
            .cursor_pointer()
            .hover(move |style| style.text_color(hovered))
            .focus_visible(move |style| style.text_color(hovered))
            .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
            .on_click(move |_, window, cx| open_page(trail::pull_request(id), window, cx));
        Some(name.child(key).into_any_element())
    }

    /// The state's icon, what the work is called where that's `named`, how many where it counts something, and the
    /// faces.
    fn render_state(&self, work: &Work, named: bool, cx: &App) -> impl IntoElement + use<> {
        let (glyph, color) = look(&work.state, cx);
        let color = if work.held.is_some() { cx.theme().muted_foreground } else { color };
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
        let count = count
            .map(|count| div().typeset(Type::Label, cx).text_color(color).child(SharedString::from(count.to_string())));
        let name = named.then(|| self.render_name(work, cx)).flatten();
        // Beside its icon, or after the name.
        let (beside, after) = if name.is_some() { (None, count) } else { (count, None) };
        h_flex()
            .min_w_0()
            .gap(space::S)
            .child(
                h_flex()
                    .id("work-state")
                    .flex_none()
                    .role(gpui::Role::Status)
                    .aria_label(words.clone())
                    .gap(space::XS)
                    .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
                    .child(mark)
                    .children(beside),
            )
            .children(name)
            .children(after)
            .children(faces)
    }

    /// The one thing to do next.
    fn render_next(&self, work: &Work, cx: &mut Context<Self>) -> Option<Button> {
        let Offer { act, off } = work.next.clone()?;
        let merging = work.state == State::Merging && act == Act::Merge;
        let tip = off.clone().unwrap_or_else(|| self.tip(act, work, cx));
        let yours = work.state == State::Ready && work.held.is_none();
        Some(
            Button::new("work-next")
                .icon(icon(act_icon(act), IconSize::Sm))
                .label(act.label())
                .small()
                .h_7()
                .map(|button| if yours { button.primary() } else { button.secondary() })
                .when(merging, |button| button.loading(true).accessibility_label("Merging…"))
                .disabled(off.is_some())
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, window, cx| this.run(act, window, cx))),
        )
    }

    /// What the button does, where its word leaves something out.
    fn tip(&self, act: Act, work: &Work, cx: &App) -> String {
        let hosted = self.hosted(cx);
        // The page's own shortcut.
        let keys = if self.on_its_page() { ": Ctrl+Enter" } else { "" };
        match act {
            Act::Merge if hosted => "Squash and merge on GitHub, where the repo allows it".into(),
            Act::Merge => format!("Approve and merge{keys}"),
            Act::Approve => format!("Approve{keys}"),
            Act::Review => "Open its files".into(),
            Act::SendBack if self.only_private(cx) => format!("Send only to your bots{keys}"),
            Act::SendBack => format!("Send your comments{keys}"),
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
        self.hosted(cx) && self.id.is_some_and(|id| self.reviews.read(cx).only_private(id))
    }

    /// The "…" menu, or its place while there's nothing in it.
    fn render_menu(&self, work: &Work, cx: &mut Context<Self>) -> AnyElement {
        let url = self.review(cx).and_then(|review| review.remote.as_ref()?.url.clone());
        let (more, extras, end) = (work.more.clone(), self.extras.clone(), self.menu_end.clone());
        let slot = div().flex_none().size_7();
        // Among the page's own rows it says what it closes.
        let closes = end.as_ref().and_then(|_| Some(format!("Close {}", self.review(cx)?.key())));
        let own = !more.is_empty() || !extras.is_empty() || url.is_some();
        if !own && end.is_none() {
            return slot.into_any_element();
        }
        let view = cx.weak_entity();
        let menu = move |menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
            let (close, rest): (Vec<_>, Vec<_>) = more.iter().cloned().partition(|offer| offer.act == Act::Close);
            let row = |offer: Offer, cx: &App| {
                let (act, view) = (offer.act, view.clone());
                let glyph = icon(act_icon(act), IconSize::Sm);
                let label = match (act, &closes) {
                    (Act::Close, Some(closes)) => SharedString::from(closes.clone()),
                    _ => act.label().into(),
                };
                let item = menu_row(label, glyph, offer.off.map(SharedString::from), cx);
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
            let menu = close.into_iter().fold(menu, |menu, offer| menu.item(row(offer, cx)));
            let Some(end) = &end else { return menu };
            end(if own { menu.separator() } else { menu }, window, cx)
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
        // A branch has no room for its name there: the state's words have it, and a chat's message box.
        let named = self.id.is_some();
        Some(
            h_flex()
                .id("work-compact")
                .flex_none()
                // Clear of the path before it, also where that's cut short.
                .pl(space::M)
                .gap(space::S)
                .child(self.render_state(&work, named, cx))
                .child(h_flex().min_w(COMPACT_BUTTON).justify_end().children(self.render_next(&work, cx)))
                .child(self.render_menu(&work, cx))
                .into_any_element(),
        )
    }

    fn render_bar(&self, work: &Work, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .id("work-bar")
            .flex_none()
            .h(BAR)
            .pl(space::L)
            .pr(space::S)
            .gap(space::S)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(h_flex().flex_1().min_w_0().child(self.render_state(work, true, cx)))
            .children(self.render_next(work, cx))
            .child(self.render_menu(work, cx))
    }

    /// What the App tab is about: none for work with no repo.
    fn app_of(&self, cx: &App) -> Option<Of> {
        if let Some(id) = self.id {
            return self.review(cx)?.repo.is_some().then_some(Of::PullRequest(id));
        }
        let On::Ticket(_, ticket) = &self.on else { return None };
        let (folder, at) = (ticket.folder.as_ref()?.0.read(cx), ticket.branch.as_ref()?);
        let (thread, repo) = (at.thread.id.clone(), at.thread.repo.clone());
        Some(Of::Folder { thread, repo, folder: folder.path().to_path_buf() })
    }

    /// Has the App tab be about the work as it is now.
    fn follow_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let of = self.app_of(cx);
        let (On::Page(tabbed, _) | On::Ticket(tabbed, _)) = &mut self.on else { return };
        match (of, &tabbed.app) {
            (None, _) => tabbed.app = None,
            (Some(of), Some((app, _))) => app.update(cx, |app, cx| app.set_work(of, cx)),
            (Some(of), None) => {
                let app = cx.new(|cx| AppPanel::of_work(of, window, cx));
                let follow = cx.observe(&app, |_, _, cx| cx.notify());
                tabbed.app = Some((app, follow));
            }
        }
    }

    /// The page's tabs, over what the one shown has.
    fn render_tabs(
        &self,
        tabbed: &Tabbed,
        shown: PanelTab,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let files = self.changes(cx).map(|changes| changes.files().to_vec());
        let count = files.as_ref().map(Vec::len).filter(|count| *count > 0);
        let mut tabs = vec![
            (PanelTab::Details, Tab::icon("work-tab-details", "Details", IconName::Info)),
            (PanelTab::Changes, Tab::icon("work-tab-changes", "Changes", IconName::PlusMinus).count(count)),
            (PanelTab::Checks, self.checks_tab(cx)),
        ];
        tabs.extend(tabbed.app.as_ref().map(|(app, _)| (PanelTab::App, app.read(cx).tab("work-tab-app", cx))));
        let (kinds, tabs): (Vec<PanelTab>, Vec<Tab>) = tabs.into_iter().unzip();
        let view = cx.weak_entity();
        let selected = kinds.iter().position(|tab| *tab == shown).unwrap_or_default();
        let tabs = Tabs::new("work-tabs", tabbed.focus.clone(), tabs, selected, move |index, window, cx| {
            let _ = view.update(cx, |this, cx| {
                if let On::Page(tabbed, _) | On::Ticket(tabbed, _) = &mut this.on {
                    tabbed.tab = kinds[index];
                    tabbed.page.focus(window, cx);
                }
                cx.notify();
            });
        });
        // What's done to the tab shown, or its sum, ends its row.
        let end = match shown {
            PanelTab::Details => None,
            PanelTab::App => tabbed.app.as_ref().map(|(app, _)| {
                h_flex().flex_none().gap(space::XS).children(AppPanel::actions(app, cx)).into_any_element()
            }),
            PanelTab::Changes => files.and_then(|files| {
                let (added, removed) = totals(&files);
                let words = SharedString::from(format!("+{added} -{removed}"));
                // They give way first: the tabs stay whole.
                let fits = |width| width - TABS_ROOM >= text_width(&words, Type::Meta, window, cx);
                self.width.is_none_or(fits).then(|| line_counts(added, removed, cx).into_any_element())
            }),
            PanelTab::Checks => self.render_run_again(cx).map(IntoElement::into_any_element),
        };
        let pad = if shown == PanelTab::Changes { space::L } else { space::S };
        h_flex().flex_none().h(BAR).pl(space::S).pr(pad).gap(space::S).child(tabs).child(div().flex_1()).children(end)
    }

    /// What the work changed: what the pull request's page shows, or for a ticket what its pull request does or what's
    /// in its agent's folder. None until that's read.
    fn changes(&self, cx: &App) -> Option<Cow<'_, ChangeList>> {
        let ticket = match &self.on {
            On::Page(_, files) => return files.list.as_ref().map(Cow::Borrowed),
            On::Ticket(_, ticket) => ticket,
            On::Chat(_) => return None,
        };
        if let Some(id) = self.id {
            return self.reviews.read(cx).git(id).map(ChangeList::of_pull_request).map(Cow::Owned);
        }
        let changes = &ticket.folder.as_ref()?.0.read(cx).changes;
        Some(Cow::Owned(ChangeList::of_folder(changes.work_files(), changes)))
    }

    fn render_changes(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(changes) = self.changes(cx) else { return gpui::Empty.into_any_element() };
        let view = cx.weak_entity();
        let pick: Pick = match &self.on {
            On::Page(_, files) => files.pick.clone(),
            On::Ticket(..) | On::Chat(_) => Rc::new(move |path: &str, window: &mut Window, cx: &mut App| {
                let _ = view.update(cx, |this, cx| this.open_change(path, window, cx));
            }),
        };
        match changes.render(move |path, window, cx| pick(path, window, cx), window, cx) {
            Some(list) => list.px(space::S).pb(space::S).into_any_element(),
            None => no_changes(None, cx).h(EMPTY).into_any_element(),
        }
    }

    /// Opens the file at `path` the ticket's work changed: in the pull request, or as it is in the agent's folder.
    fn open_change(&self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let On::Ticket(_, ticket) = &self.on else { return };
        if let Some(id) = self.id {
            open_review(id, Some(path.to_owned()), window, cx);
        } else if let Some(((folder, _), at)) = ticket.folder.as_ref().zip(ticket.branch.as_ref()) {
            let absolute = folder.read(cx).path().join(path);
            if super::attachments::is_image(&absolute) && absolute.is_file() {
                super::lightbox::open_file(&absolute, &[], window, cx);
            } else {
                let file = PageStep::File { chat: trail::chat_ref(&at.thread), path: path.to_owned() };
                open_page(file, window, cx);
            }
        }
    }

    /// Does `act`, if it's still offered.
    fn run(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let Some(work) = self.work(cx) else { return };
        let offered = work.next.iter().chain(&work.more).any(|offer| offer.act == act && offer.off.is_none());
        if !offered {
            return;
        }
        let Some((id, key)) = self.review(cx).map(|review| (review.id, review.key())) else {
            if act == Act::CreatePullRequest {
                self.ask_for_one(cx);
            }
            return;
        };
        let hosted = self.hosted(cx);
        let yours = self.seen(cx).is_some_and(|seen| seen.yours);
        match act {
            Act::Merge if hosted && yours => super::github_sync::land(id, true, cx),
            Act::Merge if !hosted => self.answer(Verdict::Approved, cx),
            // Someone else's code, and what the gate stops, are asked about.
            Act::Merge | Act::MergeAnyway => self.ask_to_merge(act == Act::MergeAnyway, window, cx),
            Act::Approve => self.answer(Verdict::Approved, cx),
            Act::Review => open_review(id, None, window, cx),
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
                let chat = match &self.on {
                    On::Chat(chat) => Some(chat.thread(cx)),
                    // It always says whose it is, or that it's nobody's.
                    On::Page(..) | On::Ticket(..) => None,
                };
                self.reviews.update(cx, |_, cx| PullRequests::ask(id, act, chat, cx));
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

    /// Has the agent open a pull request for its work.
    fn ask_for_one(&self, cx: &mut Context<Self>) {
        let (thread, folder) = match &self.on {
            On::Page(..) => return,
            On::Chat(chat) => (chat.thread(cx), &chat.folder),
            On::Ticket(_, ticket) => {
                let Some(((folder, _), at)) = ticket.folder.as_ref().zip(ticket.branch.as_ref()) else { return };
                (at.thread.clone(), folder)
            }
        };
        let text = work::create_message(&folder.read(cx).info);
        self.reviews.update(cx, |_, cx| PullRequests::ask_for_one(thread, text, cx));
    }

    fn answer(&self, verdict: Verdict, cx: &mut Context<Self>) {
        let Some(id) = self.id else { return };
        self.reviews.update(cx, |reviews, cx| reviews.answer(id, verdict, cx));
    }

    /// Asks before it's merged, which can't be taken back.
    fn ask_to_merge(&self, anyway: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review(cx) else { return };
        let into = self.seen(cx).and_then(|seen| seen.base);
        let question = Question {
            id: "merge",
            glyph: IconName::GitMerge,
            title: merge_question(&review.key(), into.as_deref(), anyway).into(),
            text: review.title.clone().into(),
            yes: if anyway { "Merge anyway" } else { "Merge" },
        };
        let (id, reviews) = (review.id, self.reviews.clone());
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
        let bar = self.work(cx).filter(|_| !self.stacked).map(|work| self.render_bar(&work, cx));
        let panel = v_flex().id("work-panel").role(gpui::Role::Group).aria_label("Work").w_full();
        self.follow_app(window, cx);
        let (On::Page(tabbed, _) | On::Ticket(tabbed, _)) = &self.on else {
            return bar.map_or_else(|| gpui::Empty.into_any_element(), |bar| panel.child(bar).into_any_element());
        };
        let app = tabbed.app.as_ref().map(|(app, _)| app);
        // One with nothing to run has nothing to show.
        let app = app.filter(|app| tabbed.tab == PanelTab::App && app.read(cx).waits(cx).is_none()).cloned();
        let shown = if tabbed.tab == PanelTab::App && app.is_none() { PanelTab::Details } else { tabbed.tab };
        let content = match shown {
            PanelTab::App => gpui::Empty.into_any_element(),
            PanelTab::Details => (tabbed.details)(window, cx),
            PanelTab::Changes => self.render_changes(window, cx),
            PanelTab::Checks => self.render_checks(cx),
        };
        let tabs = self.render_tabs(tabbed, shown, window, cx);
        if self.stacked {
            // Its output scrolls in a height of its own.
            let app = app.map(|app| div().w_full().h(APP).child(app));
            return panel.child(tabs).child(content).children(app).into_any_element();
        }
        if let Some(app) = app {
            // It scrolls itself.
            return panel
                .h_full()
                .children(bar)
                .child(tabs)
                .child(div().flex_1().min_h_0().child(app))
                .into_any_element();
        }
        panel
            .h_full()
            .children(bar)
            .child(tabs)
            // Each tab keeps its own place.
            .child(
                div()
                    .id(("work-tab", shown as usize))
                    .flex_1()
                    .min_h_0()
                    .child(div().size_full().overflow_y_scrollbar().child(content)),
            )
            .into_any_element()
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
