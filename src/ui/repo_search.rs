//! Searching a repo's commits, over its graph: a field that finds them by
//! message, author or id, or with **Path** by the files they changed. What it
//! finds takes the graph's place as a flat list, as a match can be far below
//! what's read of the graph. Picking one shows it in the panel beside; leaving
//! the search goes to it in the graph. It asks the `git_graph` connector
//! (`ar_store::git_search`) and shows only an answer to what's typed now.

use std::ops::Range;
use std::time::Duration;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};

use super::empty::empty_state;
use super::repo_graph::{Pick, RepoGraph};
use super::repo_history::commit_row;
use crate::clock::now;
use crate::data::Live;
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_data::app_usage::{Command, How};
use ar_data::{Actor, Entity as _};
use ar_repo::search::By;
use ar_store::git_history::HistoryCommit;
use ar_store::git_search::{self, Found, GitSearch, LIMIT, SearchAction};
use ar_store::threads::relative_time;
use ar_store::ui_state::{RepoSearch, RepoView};

/// How long after the last key it searches.
const TYPING_PAUSE: Duration = Duration::from_millis(150);

/// The search over one repo's graph.
pub(super) struct Search {
    /// As it's typed.
    text: String,
    by: By,
    /// Whether the field shows where it's narrow, over what the branch checked out says.
    open: bool,
    /// Made when it's first drawn.
    input: Option<Entity<InputState>>,
    /// Whether the field has yet to take `text`, changed from elsewhere.
    stale: bool,
    /// What the connector was asked, and found.
    asked: Entity<Live<Option<GitSearch>>>,
    typing: Task<()>,
    /// Whether the commit picked was picked from what's found, so that leaving goes to it.
    picked: bool,
    scroll: UniformListScrollHandle,
    /// Where the keys go once the field is left.
    rest: FocusHandle,
}

/// How far a search is, to show.
enum Standing<'a> {
    Searching,
    Failed(&'a str),
    Found(&'a Found),
}

impl Search {
    pub(super) fn new(root: std::path::PathBuf, view: &RepoView, cx: &mut Context<RepoGraph>) -> Self {
        let asked = Live::new(&[GitSearch::KIND], move |read| git_search::search(read, &root), cx);
        cx.observe(&asked, |_, _, cx| cx.notify()).detach();
        let left = view.search.clone().unwrap_or_default();
        Self {
            picked: !left.text.is_empty(),
            text: left.text,
            by: if left.by_path { By::Path } else { By::Text },
            open: false,
            input: None,
            stale: false,
            asked,
            typing: Task::ready(()),
            scroll: UniformListScrollHandle::new(),
            rest: cx.focus_handle(),
        }
    }

    /// What's searched for; nothing without a word typed.
    fn query(&self) -> &str {
        self.text.trim()
    }

    /// Whether what it found shows in the graph's place.
    pub(super) fn is_on(&self) -> bool {
        !self.query().is_empty()
    }

    /// Folds the field away, where it's narrow.
    pub(super) fn close(&mut self) {
        self.open = false;
    }

    pub(super) fn note(&self) -> Option<RepoSearch> {
        let by_path = self.by == By::Path;
        (self.is_on() || by_path).then(|| RepoSearch { text: self.text.clone(), by_path })
    }

    /// The connector's search, if it's of what's typed now: an answer to anything else never shows.
    fn current<'a>(&self, cx: &'a gpui::App) -> Option<&'a GitSearch> {
        self.asked.read(cx).get().as_ref().filter(|asked| asked.is_of(self.query(), self.by))
    }

    fn standing<'a>(&self, cx: &'a gpui::App) -> Standing<'a> {
        let Some(asked) = self.current(cx) else { return Standing::Searching };
        match (&asked.found, &asked.failed) {
            (_, Some(failed)) => Standing::Failed(failed),
            (Some(found), None) => Standing::Found(found),
            (None, None) => Standing::Searching,
        }
    }

    fn found<'a>(&self, cx: &'a gpui::App) -> &'a [HistoryCommit] {
        match self.standing(cx) {
            Standing::Found(found) => &found.commits,
            _ => &[],
        }
    }

    /// Commit `id`, where it's among those found.
    pub(super) fn commit<'a>(&self, id: &str, cx: &'a gpui::App) -> Option<&'a HistoryCommit> {
        self.found(cx).iter().find(|commit| commit.id == id)
    }
}

/// How many commits were found, in the field.
fn count(found: &Found) -> String {
    match found.commits.len() {
        0 => String::new(),
        1 => "1 commit".to_owned(),
        some if found.more => format!("{some}+ commits"),
        some => format!("{some} commits"),
    }
}

impl RepoGraph {
    /// Asks for what's typed in the commits there are now, while it's on screen.
    pub(super) fn ask_search(&self, cx: &mut Context<Self>) {
        let Some(tips) = self.refs(cx).map(|refs| refs.tips.clone()).filter(|_| self.on_screen) else { return };
        if self.search.is_on() {
            let (query, by) = (self.search.query().to_owned(), self.search.by);
            let ask = SearchAction::Ask { root: self.root.clone(), query, by, tips };
            crate::data::apply(Actor::App, ask, cx);
        }
    }

    /// Ends a search that still runs, as nobody sees it.
    pub(super) fn rest_search(&mut self, cx: &mut Context<Self>) {
        self.search.typing = Task::ready(());
        if self.search.asked.read(cx).get().as_ref().is_some_and(|asked| asked.waiting) {
            self.stop_search(cx);
        }
    }

    fn stop_search(&self, cx: &mut Context<Self>) {
        crate::data::apply(Actor::App, SearchAction::Stop { root: self.root.clone() }, cx);
    }

    /// What's searched for changed: it's asked for after `pause`.
    fn search_changed(&mut self, pause: Duration, cx: &mut Context<Self>) {
        self.search.scroll.scroll_to_item(0, ScrollStrategy::Top);
        if self.search.is_on() {
            self.search.typing = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(pause).await;
                let _ = this.update(cx, |this, cx| this.ask_search(cx));
            });
        } else {
            self.leave_search(cx);
        }
        cx.notify();
    }

    /// Puts the graph back, at the commit picked from what was found.
    fn leave_search(&mut self, cx: &mut Context<Self>) {
        let picked = std::mem::take(&mut self.search.picked);
        self.forget_search(cx);
        if let (true, Some(Pick::Commit(commit))) = (picked, self.picked.clone()) {
            self.go_to(commit, None, cx);
        }
    }

    /// Puts the graph back where it was.
    pub(super) fn forget_search(&mut self, cx: &mut Context<Self>) {
        self.search.picked = false;
        self.search.typing = Task::ready(());
        if !self.search.text.is_empty() {
            self.search.text.clear();
            self.search.stale = true;
        }
        if self.search.asked.read(cx).get().is_some() {
            self.stop_search(cx);
        }
        cx.notify();
    }

    /// Leaves the search (Escape); false where there's none to leave.
    pub(super) fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let typing = self
            .search
            .input
            .as_ref()
            .is_some_and(|input| gpui::Focusable::focus_handle(input.read(cx), cx).is_focused(window));
        if !typing && !self.search.open && self.search.text.is_empty() {
            return false;
        }
        self.search.close();
        self.leave_search(cx);
        self.search.rest.focus(window, cx);
        true
    }

    /// Goes to the field, `how` saying from where.
    pub(super) fn open_search(&mut self, how: How, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_search() {
            return;
        }
        crate::app_usage::ran(Command::SearchCommits, how);
        self.search.open = true;
        self.search_input(window, cx).update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Whether there are commits to search, as far as it's known.
    fn can_search(&self) -> bool {
        self.shown.as_ref().is_none_or(|graph| graph.commits > 0)
    }

    fn search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = self.search.input.clone() {
            if std::mem::take(&mut self.search.stale) {
                let text = self.search.text.clone();
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
            return input;
        }
        let text = self.search.text.clone();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search commits").default_value(text));
        cx.subscribe(&input, |this, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                if this.search.text != text && !this.search.stale {
                    let before = this.search.query().to_owned();
                    this.search.text = text;
                    if this.search.query() != before {
                        this.search_changed(TYPING_PAUSE, cx);
                    }
                }
            }
            InputEvent::PressEnter { .. } => this.step_search(0, cx),
            _ => {}
        })
        .detach();
        self.search.stale = false;
        self.search.input = Some(input.clone());
        input
    }

    /// Picks the commit `delta` places down from the one picked; the first where that isn't among those found.
    fn step_search(&mut self, delta: isize, cx: &mut Context<Self>) {
        let found = self.search.found(cx);
        let at = match &self.picked {
            Some(Pick::Commit(id)) => found.iter().position(|commit| commit.id == *id),
            _ => None,
        };
        let next = at.map_or(Some(0), |at| at.checked_add_signed(delta));
        let Some((next, id)) = next.and_then(|next| Some((next, found.get(next)?.id.clone()))) else { return };
        self.search.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        self.pick_found(id, cx);
    }

    fn pick_found(&mut self, id: String, cx: &mut Context<Self>) {
        self.search.picked = true;
        self.pick(Pick::Commit(id), cx);
    }

    /// The button that opens the field where it's `narrow`.
    pub(super) fn render_search_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.can_search().then(|| {
            Button::new("search-commits")
                .icon(icon(IconName::Search, IconSize::Sm))
                .ghost()
                .small()
                .accessibility_label("Search commits")
                .tooltip("Search commits")
                .on_click(cx.listener(|this, _, window, cx| this.open_search(How::Button, window, cx)))
                .into_any_element()
        })
    }

    /// Whether the field takes the place of what's over the graph, where it's narrow.
    pub(super) fn search_is_open(&self) -> bool {
        self.can_search() && (self.search.open || self.search.is_on())
    }

    /// The field, with how many it found, and the switch to search by path. Where it's `narrow`
    /// it can be closed.
    pub(super) fn render_search(
        &mut self,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.can_search() {
            return None;
        }
        let input = self.search_input(window, cx);
        let muted = cx.theme().muted_foreground;
        let count = match self.search.standing(cx) {
            Standing::Found(found) if self.search.is_on() => count(found),
            _ => String::new(),
        };
        let by_path = self.search.by == By::Path;
        let count = (!count.is_empty()).then(|| {
            div()
                .id("search-count")
                .role(gpui::Role::Status)
                .aria_label(SharedString::from(count.clone()))
                .flex_none()
                .text(Text::Xs, cx)
                .text_color(muted)
                .child(SharedString::from(count))
        });
        let field = Input::new(&input)
            .small()
            .cleanable(!narrow)
            .aria_label("Search commits")
            .prefix(icon(IconName::Search, IconSize::Sm).text_color(muted))
            .when_some(count, Input::suffix);
        let path = Button::new("search-by-path")
            .label("Path")
            .ghost()
            .small()
            .selected(by_path)
            .toggled(by_path)
            .tooltip("Search the paths of changed files")
            .on_click(cx.listener(|this, _, window, cx| {
                this.search.by = if this.search.by == By::Path { By::Text } else { By::Path };
                if this.search.is_on() {
                    this.search_changed(Duration::ZERO, cx);
                }
                this.search_input(window, cx).update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }));
        let close = narrow.then(|| {
            Button::new("close-search")
                .icon(icon(IconName::X, IconSize::Sm))
                .ghost()
                .small()
                .accessibility_label("Close search")
                .tooltip("Close")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_search(window, cx);
                }))
        });
        Some(
            h_flex()
                .flex_none()
                .h(px(36.))
                .px_2()
                .gap_1()
                .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                    cx.stop_propagation();
                    this.step_search(-1, cx);
                }))
                .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                    cx.stop_propagation();
                    this.step_search(1, cx);
                }))
                // Also where Stop Turn, which leaves it from elsewhere, has other keys.
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    cx.stop_propagation();
                    this.close_search(window, cx);
                }))
                .child(div().flex_1().min_w_0().child(field))
                .child(path)
                .children(close)
                .into_any_element(),
        )
    }

    /// Where the keys rest once the field is left: a child nothing can click.
    pub(super) fn render_search_rest(&self) -> impl IntoElement + use<> {
        div().absolute().size_0().track_focus(&self.search.rest)
    }

    /// What was found, in the graph's place, or why there's nothing.
    pub(super) fn render_found(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = |text: SharedString, body: AnyElement| {
            div().id("search-state").role(gpui::Role::Status).aria_label(text).size_full().child(body)
        };
        let said = |text: SharedString| {
            let words = div().max_w_full().text_center().child(text);
            let muted = cx.theme().muted_foreground;
            let body = v_flex().size_full().items_center().justify_center().px_4();
            body.text(Text::Sm, cx).text_color(muted).child(words).into_any_element()
        };
        match self.search.standing(cx) {
            Standing::Searching => state("Searching…".into(), said("Searching…".into())).into_any_element(),
            Standing::Failed(failed) => {
                let text = SharedString::from(format!("Couldn't search the commits: {failed}"));
                state(text.clone(), said(text)).into_any_element()
            }
            Standing::Found(found) if found.commits.is_empty() => {
                let hint = match self.search.by {
                    By::Text => "Try a word of the message, an author or an id.",
                    By::Path => "Try a part of a file's path.",
                };
                let empty = empty_state(IconName::Search, "No commits found", hint, None, cx).into_any_element();
                state("No commits found".into(), empty).into_any_element()
            }
            Standing::Found(found) => {
                let rows = found.commits.len() + usize::from(found.more);
                uniform_list(
                    "found-commits",
                    rows,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range.map(|index| this.render_found_row(index, cx)).collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.search.scroll)
                .size_full()
                .into_any_element()
            }
        }
    }

    fn render_found_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(commit) = self.search.found(cx).get(index).cloned() else {
            let text = SharedString::from(format!("Only the first {LIMIT} are listed"));
            return h_flex()
                .id("search-limit")
                .role(gpui::Role::Label)
                .aria_value(text.clone())
                .h(px(48.))
                .px_3()
                .text(Text::Sm, cx)
                .text_color(cx.theme().muted_foreground)
                .child(text)
                .into_any_element();
        };
        let picked = matches!(&self.picked, Some(Pick::Commit(id)) if *id == commit.id);
        let made = format!("{} · {} · {}", commit.author, relative_time(now(), commit.time), commit.short_id());
        let by_path = !commit.path.is_empty();
        let details = if by_path { format!("{} · {made}", commit.path) } else { made };
        let (id, path) = (commit.id.clone(), SharedString::from(commit.path.clone()));
        commit_row(("found-commit", index), &commit, details, picked, cx)
            .when(by_path, |row| row.tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx)))
            .on_click(cx.listener(move |this, _, _, cx| this.pick_found(id.clone(), cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_field_says_how_many_were_found_and_when_there_are_more() {
        let commit = HistoryCommit {
            id: "ab".into(),
            author: "Ada".into(),
            email: String::new(),
            time: 1,
            subject: "Fix".into(),
            path: String::new(),
        };
        let found = |many, more| count(&Found { commits: vec![commit.clone(); many], more });
        assert_eq!(found(0, false), "");
        assert_eq!(found(1, false), "1 commit");
        assert_eq!(found(500, false), "500 commits");
        assert_eq!(found(500, true), "500+ commits");
    }
}
