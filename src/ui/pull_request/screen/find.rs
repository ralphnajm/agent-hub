//! Finding text in the changes (Ctrl+F in Files): in every line of every
//! file of the diff, also those folded or in a collapsed file, which open
//! when the search gets to them. An unchanged line counts once, however the
//! diff is laid out. The lines are searched off the UI thread, when what's
//! looked for or the diff changes.

use std::ops::Range;

use gpui::{
    AppContext as _, Bounds, Context, Entity, Pixels, PlatformInput, ScrollDelta, ScrollEvent, SharedString,
    Subscription, Task, TextRun, TouchPhase, Window, point, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::diff::{DiffFile, DiffLinePosition, DiffMode, DiffSpanHighlight};
use regex::Regex;

use super::{PullRequestScreen, ScreenTab};
use crate::ui::find_bar::{FindBar, FindEvent, mark, matcher};

/// The most matches marked on each side of the one the search is at: marks
/// are given to the diff each time it draws.
const MARKED: usize = 5_000;
/// How far a wheel turns to be sure to be back at the lines' start.
const FAR: Pixels = px(100_000.);
/// The room left beside a match the lines were scrolled sideways to.
const BESIDE: Pixels = px(48.);

/// Where the text is in the diff.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Match {
    line: DiffLinePosition,
    /// The line's text, and the bytes of it that match.
    text: SharedString,
    span: Range<usize>,
}

pub(super) struct Find {
    bar: Entity<FindBar>,
    matches: Vec<Match>,
    current: usize,
    /// What's looked for is new: its first match is gone to once found.
    fresh: bool,
    /// The match the lines are to be scrolled sideways to, once the diff is drawn at it.
    sideways: Option<Match>,
    search: Task<()>,
    _events: Subscription,
}

/// The matches in `files`, in the order a unified diff shows them.
fn matches_in(files: &[DiffFile], wanted: &Regex) -> Vec<Match> {
    let mut matches = Vec::new();
    for file in files {
        for (line, text) in file.source_lines() {
            matches.extend(wanted.find_iter(text).map(|found| Match {
                line: line.clone(),
                text: text.clone(),
                span: found.range(),
            }));
        }
    }
    matches
}

/// Which of `matches` stands for the one that was at `index`, `before` the diff changed:
/// the nearest in its file, else the one in its place.
fn kept(matches: &[Match], before: Option<&Match>, index: usize) -> usize {
    let nearest = before.and_then(|before| {
        matches
            .iter()
            .enumerate()
            .filter(|(_, found)| found.line.path() == before.line.path())
            .min_by_key(|(_, found)| {
                (
                    found.line.line().abs_diff(before.line.line()),
                    found.line.side() != before.line.side(),
                    found.span.start.abs_diff(before.span.start),
                )
            })
            .map(|(index, _)| index)
    });
    nearest.unwrap_or_else(|| index.min(matches.len().saturating_sub(1)))
}

/// `text` as the diff draws it: a tab goes to the next fourth column.
fn drawn(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut column = 0;
    for ch in text.chars() {
        let spaces = if ch == '\t' { 4 - column % 4 } else { 0 };
        if spaces == 0 {
            shown.push(ch);
        }
        shown.extend(std::iter::repeat_n(' ', spaces));
        column += spaces.max(1);
    }
    shown
}

/// How far to scroll lines that show `view` of their width from `at` on, to have `from..to` in sight.
fn sideways_to(from: Pixels, to: Pixels, at: Pixels, view: Pixels) -> Pixels {
    if from >= at && to <= at + view {
        at
    } else if to + BESIDE <= view {
        px(0.)
    } else {
        // Its start stays in sight, however long it is.
        (to + BESIDE - view).min(from).max(px(0.))
    }
}

impl PullRequestScreen {
    /// Opens the bar that finds text in the changes, or goes to it; false but in Files.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.tab != ScreenTab::Files {
            return false;
        }
        if let Some(find) = &self.find {
            FindBar::focus(&find.bar, window, cx);
            return true;
        }
        let bar = FindBar::open("Find in changes", window, cx);
        let events = cx.subscribe_in(&bar, window, |this, _, event, window, cx| match event {
            FindEvent::Changed => this.find_in_changes(true, cx),
            FindEvent::Next => this.step_find(1, cx),
            FindEvent::Previous => this.step_find(-1, cx),
            FindEvent::Close => {
                this.close_find(window, cx);
            }
        });
        self.find = Some(Find {
            bar,
            matches: Vec::new(),
            current: 0,
            fresh: false,
            sideways: None,
            search: Task::ready(()),
            _events: events,
        });
        cx.notify();
        true
    }

    /// Closes the bar and gives the keyboard back; false if it wasn't open.
    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(find) = self.find.take() else { return false };
        if !FindBar::give_back(&find.bar, window, cx) {
            self.focus.focus(window, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn find_bar(&self) -> Option<Entity<FindBar>> {
        self.find.as_ref().map(|find| find.bar.clone())
    }

    /// Looks for the bar's text in the diff as it is now: `fresh`, it goes to the first match,
    /// else it stays where it was.
    pub(super) fn find_in_changes(&mut self, fresh: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        find.fresh |= fresh;
        let matcher = matcher(&find.bar.read(cx).query(cx));
        let loading = self.loaded.is_none();
        let Some(matcher) = matcher.filter(|_| !loading) else {
            // Nothing to look for, or nowhere to look for it yet.
            find.search = Task::ready(());
            find.matches.clear();
            find.current = 0;
            find.sideways = None;
            find.bar.update(cx, |bar, cx| bar.show(None, cx));
            cx.notify();
            return;
        };
        let files = match &self.loaded {
            Some(Ok(loaded)) if !loaded.files.is_empty() => self.diff.read(cx).files().to_vec(),
            _ => Vec::new(),
        };
        let found = cx.background_spawn(async move { matches_in(&files, &matcher) });
        find.search = cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| this.found_in_changes(found, cx));
        });
    }

    fn found_in_changes(&mut self, found: Vec<Match>, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let before = find.matches.get(find.current).cloned();
        let fresh = std::mem::take(&mut find.fresh);
        find.current = if fresh { 0 } else { kept(&found, before.as_ref(), find.current) };
        find.matches = found;
        let place = (find.current, find.matches.len());
        find.bar.update(cx, |bar, cx| bar.show(Some(place), cx));
        self.show_match(fresh, cx);
    }

    /// Goes `by` matches on (or back), around.
    fn step_find(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let count = find.matches.len();
        if count == 0 {
            return;
        }
        find.current = find.current.checked_add_signed(by).map_or(count - 1, |next| next % count);
        let place = (find.current, count);
        find.bar.update(cx, |bar, cx| bar.show(Some(place), cx));
        self.show_match(true, cx);
    }

    /// Marks the match the search is at, and with `scroll` brings its match into view, opening its
    /// file and the lines folded around it.
    pub(super) fn show_match(&mut self, scroll: bool, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        if scroll && let Some(found) = find.matches.get(find.current).cloned() {
            // The list of files is at its file, as if it was picked there.
            self.selected = Some(found.line.path().to_string());
            self.scroll_selection.held.replace(Some(Vec::new()));
            self.scroll_selection.input.set(false);
            self.diff.update(cx, |diff, cx| diff.scroll_to_line(found.line.clone(), cx));
            find.sideways = Some(found);
        }
        cx.notify();
    }

    /// The matches as the diff marks them, the one the search is at more strongly.
    pub(super) fn find_marks(&self, cx: &Context<Self>) -> Vec<DiffSpanHighlight> {
        let Some(find) = &self.find else { return Vec::new() };
        let from = find.current.saturating_sub(MARKED);
        let to = find.matches.len().min(find.current + MARKED);
        (from..to)
            .map(|index| {
                let found = &find.matches[index];
                DiffSpanHighlight::new(found.line.clone(), found.span.clone())
                    .with_background(mark(index == find.current, cx))
            })
            .collect()
    }

    /// Scrolls the lines sideways to the match just gone to, where it's past their edge. The diff,
    /// drawn in `bounds`, scrolls sideways only by the wheel, so it's given a turn of it.
    pub(super) fn scroll_sideways(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.scroll_selection.painted.get()
            && let Some(found) = self.find.as_mut().and_then(|find| find.sideways.take())
        {
            let view = self.code_width(found.line.path(), bounds.size.width, window, cx);
            let theme = cx.theme();
            let (size, font) = (theme.mono_font_size, gpui::font(theme.mono_font_family.clone()));
            let width = |text: &str| {
                let text = SharedString::from(drawn(text));
                let run = TextRun {
                    len: text.len(),
                    font: font.clone(),
                    color: theme.foreground,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window.text_system().shape_line(text, size, &[run], None).width
            };
            let (from, to) = (width(&found.text[..found.span.start]), width(&found.text[..found.span.end]));
            window.defer(cx, move |window, cx| {
                let pointer = window.mouse_position();
                let mut turn = |position, x: Pixels| {
                    let delta = ScrollDelta::Pixels(point(x, px(0.)));
                    let event = ScrollEvent { position, delta, touch_phase: TouchPhase::Started, ..Default::default() };
                    window.dispatch_event(PlatformInput::Scroll(event), cx);
                };
                // Back to the lines' start, which tells how far from it they were, then to the match.
                let before = gpui_base::last_horizontal_scroll_claim().map(|claim| claim.at());
                turn(bounds.center(), FAR);
                let back = gpui_base::last_horizontal_scroll_claim().filter(|claim| Some(claim.at()) != before);
                let at = back.map_or(px(0.), |claim| claim.delta_x());
                turn(bounds.center(), -FAR + at - sideways_to(from, to, at, view));
                // The wheel takes the pointer with it.
                turn(pointer, px(0.));
            });
        }
    }

    /// How much of a line's width shows of the file at `path`, in a diff `width` wide.
    fn code_width(&self, path: &str, width: Pixels, window: &Window, cx: &Context<Self>) -> Pixels {
        let longest = self.files().iter().filter_map(|file| self.file_diff(&file.path)).flat_map(|diff| {
            diff.hunks.iter().filter_map(|hunk| hunk.lines.last()).filter_map(|line| line.new_no.max(line.old_no))
        });
        let digits = longest.max().unwrap_or(1).to_string().len();
        // As the diff lays a line out: its number (both sides', unified), then the code between its margins.
        #[expect(clippy::cast_precision_loss, reason = "a line number has few digits")]
        let gutter = cx.theme().mono_font_size * 0.7 * digits as f32 + window.rem_size();
        let (column, gutters) = match self.mode {
            _ if self.one_column.has(path) => (width, gutter),
            DiffMode::Split => (width / 2., gutter),
            _ => (width, gutter * 2.),
        };
        (column - gutters - window.rem_size() * 2.).max(px(0.))
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use gpui_component::diff::DiffSide;

    use super::*;

    const PATCH: &str = "diff --git a/one.rs b/one.rs\n--- a/one.rs\n+++ b/one.rs\n@@ -1,3 +1,3 @@\n fn Main() {\n-\told main\n+\tnew main, main\n }\ndiff --git a/two.rs b/two.rs\n--- a/two.rs\n+++ b/two.rs\n@@ -1,2 +1,2 @@\n-a\n+b\n // main\n";

    fn found(query: &str) -> Vec<(String, bool, usize, Range<usize>)> {
        let files = DiffFile::parse(PATCH).unwrap();
        matches_in(&files, &matcher(query).unwrap())
            .into_iter()
            .map(|found| {
                (found.line.path().to_string(), found.line.side() == DiffSide::Original, found.line.line(), found.span)
            })
            .collect()
    }

    #[test]
    fn finds_changed_and_unchanged_lines_of_every_file_once() {
        let one = |old, line, span| ("one.rs".to_owned(), old, line, span);
        let expected = [
            one(false, 1, 3..7),
            one(true, 2, 5..9),
            one(false, 2, 5..9),
            one(false, 2, 11..15),
            ("two.rs".to_owned(), false, 2, 3..7),
        ];
        assert_eq!(found("main"), expected);
        assert_eq!(found("MAIN,"), [one(false, 2, 5..10)]);
        assert_eq!(found("m.in").len(), 0);
    }

    #[test]
    fn a_match_is_gone_to_in_both_layouts_and_opens_its_file() {
        let mut cx = TestAppContext::single();
        cx.update(gpui_component::init);
        for mode in [DiffMode::Split, DiffMode::Unified] {
            let files = DiffFile::parse(PATCH).unwrap();
            let last = matches_in(&files, &matcher("main").unwrap()).pop().unwrap();
            let diff = cx.new(|cx| gpui_component::diff::DiffState::new(files, cx).with_mode(mode));
            diff.update(&mut cx, |diff, cx| {
                diff.set_file_collapsed("two.rs", true, cx);
                assert_eq!(matches_in(diff.files(), &matcher("main").unwrap()).len(), 5);
                diff.scroll_to_line(last.line.clone(), cx);
                assert!(!diff.is_file_collapsed("two.rs"));
            });
        }
    }

    #[test]
    fn it_stays_by_its_match_when_the_diff_changes() {
        let at = |path: &str, line| Match {
            line: DiffLinePosition::new(path.to_owned(), DiffSide::Modified, line),
            text: "main".into(),
            span: 0..4,
        };
        let matches = [at("a", 1), at("b", 3), at("b", 12), at("c", 1)];
        assert_eq!(kept(&matches, Some(&at("b", 10)), 1), 2);
        // Its file is gone, or it was at none.
        assert_eq!(kept(&matches, Some(&at("d", 1)), 9), 3);
        assert_eq!(kept(&matches, None, 0), 0);
        assert_eq!(kept(&[], Some(&at("a", 1)), 2), 0);
    }

    #[test]
    fn lines_scroll_sideways_only_to_a_match_out_of_sight() {
        let to = |from, to, at| sideways_to(px(from), px(to), px(at), px(400.));
        assert_eq!(to(10., 60., 0.), px(0.));
        assert_eq!(to(500., 550., 0.), px(198.));
        assert_eq!(to(500., 550., 300.), px(300.));
        assert_eq!(to(10., 60., 300.), px(0.));
        assert_eq!(to(500., 1500., 0.), px(500.));
        assert_eq!(drawn("a\tb\t"), "a   b   ");
    }
}
