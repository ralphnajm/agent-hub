//! Added and removed files in one column over the diff's whole width, in either layout: side by
//! side, one half would be empty and the other cut its lines short.
//!
//! The diff viewer has one column only for a file without changes, so that's what it's given for
//! these: their text alone, with its lines tinted and what became of the file said in its header
//! here. It takes all their lines as the new side's, which a removed file's aren't: every line
//! going into the viewer or coming out of it is [`turned`](OneColumn::turned).

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    ParentElement as _, Pixels, SharedString, Styled as _, Window, div, point, px,
};
use gpui_component::diff::{DiffDecoration, DiffFile, DiffFileStatus, DiffLinePosition, DiffLineRange, DiffSide};
use gpui_component::{ActiveTheme as _, h_flex};

use crate::ui::sizes::{SizeExt as _, Text};

/// A file that's all on one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Whole {
    /// The side its lines are on: old for a removed file.
    side: DiffSide,
    lines: usize,
}

/// The files shown in one column, by path.
#[derive(Debug, Default)]
pub(super) struct OneColumn(HashMap<SharedString, Whole>);

impl OneColumn {
    /// `files`, parsed from `patch`, as the viewer is to be given them, and which of them have one column.
    pub(super) fn of(patch: &str, files: Vec<DiffFile>) -> (Vec<DiffFile>, Self) {
        let sections = sections(patch);
        if sections.len() != files.len() {
            return (files, Self::default());
        }
        let mut whole = HashMap::new();
        let files = files
            .into_iter()
            .zip(sections)
            .map(|(file, section)| {
                let (side, sign) = match file.status() {
                    DiffFileStatus::Added => (DiffSide::Modified, '+'),
                    DiffFileStatus::Deleted => (DiffSide::Original, '-'),
                    _ => return file,
                };
                // An empty or binary one has no lines: the viewer says so itself.
                let lines = file.additions() + file.deletions();
                if lines == 0 {
                    return file;
                }
                whole.insert(file.path().clone(), Whole { side, lines });
                DiffFile::unchanged(file.path().clone(), &text(section, sign))
            })
            .collect();
        (files, Self(whole))
    }

    pub(super) fn has(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }

    /// Whether all of `files` have one column, so nothing is side by side.
    pub(super) fn all(&self, files: &[DiffFile]) -> bool {
        !files.is_empty() && files.iter().all(|file| self.has(file.path()))
    }

    fn turns(&self, path: &str) -> bool {
        self.0.get(path).is_some_and(|whole| whole.side == DiffSide::Original)
    }

    /// The line the viewer has for `line` of the changes, and the other way round.
    pub(super) fn turned(&self, line: &DiffLinePosition) -> DiffLinePosition {
        if !self.turns(line.path()) {
            return line.clone();
        }
        DiffLinePosition::new(line.path().clone(), other(line.side()), line.line())
    }

    /// As [`turned`](Self::turned), for the lines of `range`.
    pub(super) fn turned_range(&self, range: &DiffLineRange) -> DiffLineRange {
        if !self.turns(range.path()) {
            return range.clone();
        }
        DiffLineRange::new(range.path().clone(), other(range.side()), range.start(), range.end())
            .with_end_side(other(range.end_side()))
    }

    /// Their lines' tint, as the viewer has for lines added and removed.
    pub(super) fn tints(&self, cx: &App) -> Vec<DiffDecoration> {
        let theme = cx.theme();
        self.0
            .iter()
            .map(|(path, whole)| {
                let color = if whole.side == DiffSide::Original { theme.danger } else { theme.success };
                let lines = DiffLineRange::new(path.clone(), DiffSide::Modified, 1, whole.lines);
                DiffDecoration::new(lines).with_background(color.opacity(0.12))
            })
            .collect()
    }

    /// What the header of the file at `path` says of it, as the viewer does for the others.
    pub(super) fn said(&self, path: &str, cx: &App) -> Option<impl IntoElement + use<>> {
        let whole = self.0.get(path)?;
        let (counts, status) = match whole.side {
            DiffSide::Original => (format!("+0 −{}", whole.lines), "Deleted file"),
            DiffSide::Modified => (format!("+{} −0", whole.lines), "Added file"),
        };
        Some(
            h_flex()
                .flex_none()
                .gap_2()
                .text(Text::Xs, cx)
                .text_color(cx.theme().muted_foreground)
                .child(counts)
                .child(status),
        )
    }
}

fn other(side: DiffSide) -> DiffSide {
    match side {
        DiffSide::Original => DiffSide::Modified,
        DiffSide::Modified => DiffSide::Original,
    }
}

/// `patch` cut into its files' parts. A line of a file starts with its sign, never with Git's header.
fn sections(patch: &str) -> Vec<&str> {
    let mut starts = Vec::new();
    let mut at = 0;
    for line in patch.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            starts.push(at);
        }
        at += line.len();
    }
    let ends = starts.iter().skip(1).copied().chain([patch.len()]);
    starts.iter().zip(ends).map(|(start, end)| &patch[*start..end]).collect()
}

/// The text of the lines with `sign` in a file's part of a patch, its line endings as they are.
fn text(section: &str, sign: char) -> String {
    let mut text = String::new();
    for line in section.split_inclusive('\n').skip_while(|line| !line.starts_with("@@")) {
        if let Some(line) = line.strip_prefix(sign) {
            text.push_str(line);
        } else if line.starts_with('\\') && text.ends_with('\n') {
            // "\ No newline at end of file"
            text.pop();
        }
    }
    text
}

/// A comment's card under a line of a file in one column. Side by side, the viewer gives it the
/// width of the longest line and scrolls it sideways with the code: it's kept to what's in `view`.
pub(super) fn in_view(child: impl IntoElement, view: &Rc<Cell<Bounds<Pixels>>>, window: &Window) -> impl IntoElement {
    // The viewer's border, and its margin beside a card.
    let margin = px(1.) + window.rem_size() * 0.75;
    let view = view.get();
    let child = div().flex_none().w((view.size.width - margin * 2.).max(px(0.))).child(child);
    InView { child: child.into_any_element(), left: view.left() + margin }
}

struct InView {
    child: AnyElement,
    left: Pixels,
}

impl Element for InView {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_offset(point(self.left - bounds.left(), px(0.)), |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use gpui::AppContext as _;

    use super::super::Target;
    use super::*;

    const PATCH: &str = "diff --git a/gone.rs b/gone.rs\ndeleted file mode 100644\n--- a/gone.rs\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-diff --git a b\n-last\n\\ No newline at end of file\ndiff --git a/kept.rs b/kept.rs\n--- a/kept.rs\n+++ b/kept.rs\n@@ -1 +1,2 @@\n one\n+two\ndiff --git a/new.rs b/new.rs\nnew file mode 100644\n--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1,3 @@\n+fn a() {\n+++b;\n+}\ndiff --git a/none.rs b/none.rs\nnew file mode 100644\n";

    fn shown() -> (Vec<DiffFile>, OneColumn) {
        OneColumn::of(PATCH, DiffFile::parse(PATCH).unwrap())
    }

    #[test]
    fn only_added_and_removed_files_with_lines_have_one_column() {
        let (files, columns) = shown();
        let one: Vec<_> = files.iter().map(|file| (file.path().to_string(), columns.has(file.path()))).collect();
        let expected = [("gone.rs", true), ("kept.rs", false), ("new.rs", true), ("none.rs", false)];
        assert_eq!(one, expected.map(|(path, one)| (path.to_owned(), one)));
        let lines = |file: &DiffFile| {
            file.source_lines().map(|(line, text)| (line.line(), text.to_string())).collect::<Vec<_>>()
        };
        assert_eq!(lines(&files[0]), [(1, "diff --git a b".to_owned()), (2, "last".to_owned())]);
        assert_eq!(lines(&files[2]), [(1, "fn a() {".to_owned()), (2, "++b;".to_owned()), (3, "}".to_owned())]);
        assert!(!columns.all(&files));
        assert!(columns.all(&files[..1]));
        assert!(!columns.all(&[]));
    }

    #[test]
    fn a_line_keeps_its_line_ending_or_its_lack_of_one() {
        let section = "diff --git a/a b/a\n--- /dev/null\n+++ b/a\n@@ -0,0 +1,2 @@\n+a\r\n+b\n";
        assert_eq!(text(section, '+'), "a\r\nb\n");
        assert_eq!(text(&format!("{section}\\ No newline at end of file\n"), '+'), "a\r\nb");
    }

    /// What's picked in the viewer is a comment on the file's own line, which shows under it there.
    #[test]
    fn a_comment_is_on_its_files_own_line_and_shows_under_it() {
        let mut cx = gpui::TestAppContext::single();
        cx.update(gpui_component::init);
        let (files, columns) = shown();
        let diff = cx.new(|cx| gpui_component::diff::DiffState::new(files, cx));
        for (path, label) in [("gone.rs", "Comment on lines L1–L2"), ("new.rs", "Comment on lines R1–R2")] {
            let picked = DiffLineRange::new(path, DiffSide::Modified, 1, 2);
            let target = Target::of_range(&columns.turned_range(&picked));
            assert_eq!(target.label(), label);
            let line = columns.turned(&target.position().unwrap());
            assert_eq!(line, DiffLinePosition::new(path, DiffSide::Modified, 2));
            assert!(diff.read_with(&cx, |diff, _| diff.has_line(&line)));
            let marked = columns.turned_range(&target.ranges(None)[0]);
            assert_eq!((marked.side(), marked.start(), marked.end()), (DiffSide::Modified, 1, 2));
            assert_eq!(marked.end_side(), DiffSide::Modified);
        }
        // A removed file has no new lines, nor an added one old ones.
        for (path, side) in [("gone.rs", DiffSide::Modified), ("new.rs", DiffSide::Original)] {
            let line = columns.turned(&DiffLinePosition::new(path, side, 1));
            assert!(!diff.read_with(&cx, |diff, _| diff.has_line(&line)));
        }
        // The other files are side by side as they were.
        let line = DiffLinePosition::new("kept.rs", DiffSide::Original, 1);
        assert_eq!(columns.turned(&line), line);
    }
}
