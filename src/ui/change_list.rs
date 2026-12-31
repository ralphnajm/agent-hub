//! What a piece of work changed, as a list: each file with what became of it, then the commits on their line. A chat's
//! files panel shows it of its folder (`ui::files`), and a ticket's work panel of its pull request or its agent's folder
//! (`ui::work_panel`). On a pull request's own page it's what's read there, so each file also has whether it was
//! viewed and its open comments.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{
    App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, Icon, h_flex, v_flex};

use crate::ui::avatar::Who;
use crate::ui::empty::empty_state;
use crate::ui::files::{kind_color, split_path};
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{Selectable as _, text_width};
use crate::ui::sizes::{IconSize, RowHeight, SizeExt as _, Type, space};
use ar_repo::changes::ChangeKind;
use ar_repo::files::{Changes, FileChange};
use ar_store::threads::relative_time;
use ar_tasks::pull_request_git::PullRequestGit;

/// The dot of a file that isn't committed or changed since it was viewed, and of a commit.
const DOT: Pixels = px(6.);
/// How a viewed file looks, but for what's still open on it.
const VIEWED: f32 = 0.5;

/// Opens the file at a path.
type Pick = Rc<dyn Fn(&str, &mut Window, &mut App)>;

#[derive(Clone)]
struct CommitLine {
    subject: SharedString,
    author: String,
    email: String,
    short_id: String,
    time: i64,
}

impl CommitLine {
    fn new(subject: &str, (author, email): (&str, &str), short_id: &str, time: i64) -> Self {
        Self {
            subject: SharedString::from(subject.to_owned()),
            author: author.to_owned(),
            email: email.to_owned(),
            short_id: short_id.to_owned(),
            time,
        }
    }
}

/// How far a file is reviewed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reading {
    pub viewed: bool,
    /// It was viewed, and changed since.
    pub changed: bool,
    /// The comments not sent yet and the threads still open.
    pub comments: usize,
}

impl Reading {
    /// What screen readers hear of it after the file.
    fn words(self) -> String {
        let viewed = if self.viewed { ", viewed" } else { "" };
        match self.comments {
            0 => viewed.into(),
            count => format!("{viewed}, {}", comments(count)),
        }
    }
}

fn comments(count: usize) -> String {
    format!("{count} open comment{}", if count == 1 { "" } else { "s" })
}

#[derive(Clone, Default)]
pub struct ChangeList {
    files: Vec<FileChange>,
    /// The paths of those that aren't committed.
    uncommitted: HashSet<String>,
    /// How far each is reviewed, by path, where that's done.
    reading: Option<HashMap<String, Reading>>,
    /// Newest first.
    commits: Vec<CommitLine>,
    /// The path of the one that's open.
    pub open: Option<String>,
}

impl ChangeList {
    /// `files` of a folder where `changes` were made.
    pub fn of_folder(files: &[FileChange], changes: &Changes) -> Self {
        let commits = changes.commits.iter().map(|commit| {
            CommitLine::new(&commit.subject, (&commit.author, &commit.email), commit.short_id(), commit.time)
        });
        let uncommitted = files.iter().filter(|file| changes.is_uncommitted(&file.path));
        Self {
            files: files.to_vec(),
            uncommitted: uncommitted.map(|file| file.path.clone()).collect(),
            commits: commits.collect(),
            ..Self::default()
        }
    }

    /// `files` as they're reviewed, by path. Their commits are on the page itself.
    pub fn to_review(files: Vec<FileChange>, reading: HashMap<String, Reading>, open: Option<String>) -> Self {
        Self { files, reading: Some(reading), open, ..Self::default() }
    }

    /// What a pull request shows, which is all committed.
    pub fn of_pull_request(git: &PullRequestGit) -> Self {
        let commits = git.commits.iter().map(|commit| {
            CommitLine::new(&commit.subject, (&commit.author, &commit.email), commit.short_id(), commit.time)
        });
        Self { files: git.changes(), commits: commits.collect(), ..Self::default() }
    }

    pub fn files(&self) -> &[FileChange] {
        &self.files
    }

    /// The list, whose rows open their file with `pick`; none when nothing changed.
    pub fn render(
        &self,
        pick: impl Fn(&str, &mut Window, &mut App) + 'static,
        window: &Window,
        cx: &App,
    ) -> Option<Stateful<gpui::Div>> {
        if self.files.is_empty() && self.commits.is_empty() {
            return None;
        }
        let pick: Pick = Rc::new(pick);
        let line = !self.files.is_empty() && !self.commits.is_empty();
        let border = cx.theme().border;
        let lines = Columns::of_all(&self.files, window, cx);
        let rows = self.files.iter().enumerate().map(|(index, file)| self.render_file(index, file, lines, &pick, cx));
        Some(
            v_flex()
                .id("changes")
                .typeset(Type::Body, cx)
                .when(!self.files.is_empty(), |list| {
                    list.child(
                        v_flex().id("changed-files").role(gpui::Role::List).aria_label("Changed files").children(rows),
                    )
                })
                .when(line, |list| list.child(div().flex_none().h(px(1.)).mx(space::S).my(space::M).bg(border)))
                .children(self.render_commits(cx)),
        )
    }

    /// The commits on the line they make.
    fn render_commits(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let theme = cx.theme();
        let (last, now) = (self.commits.len().checked_sub(1)?, crate::clock::now());
        let rows = self.commits.iter().enumerate().map(|(index, commit)| {
            let subject = commit.subject.clone();
            let name = crate::ui::avatar::name(Who::commit(&commit.author, &commit.email), cx);
            let name = if name.is_empty() { String::new() } else { format!("{name} · ") };
            let tip = SharedString::from(format!("{subject}\n{name}{}", commit.short_id));
            let line = |shown: bool| div().w(px(1.)).flex_1().when(shown, |line| line.bg(theme.primary));
            h_flex()
                .id(("work-commit", index))
                .role(gpui::Role::ListItem)
                .aria_label(subject.clone())
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .h(RowHeight::Heading.px(cx))
                .px(space::S)
                .gap(space::S)
                .child(
                    v_flex()
                        .flex_none()
                        .w(IconSize::Md.px())
                        .h_full()
                        .items_center()
                        .child(line(index > 0))
                        .child(div().flex_none().size(DOT).rounded_full().bg(theme.primary))
                        .child(line(index < last)),
                )
                .child(div().flex_1().min_w_0().truncate().child(subject))
                .child(
                    div()
                        .flex_none()
                        .typeset(Type::Meta, cx)
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(relative_time(now, commit.time))),
                )
        });
        Some(v_flex().id("work-commits").role(gpui::Role::List).aria_label("Commits").children(rows))
    }

    /// A changed file: what became of it by its icon, its name and folder, its open comments, a dot while it isn't
    /// committed or changed since it was viewed, and its lines.
    fn render_file(
        &self,
        index: usize,
        file: &FileChange,
        lines: Columns,
        pick: &Pick,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let (dir, name) = split_path(&file.path);
        let uncommitted = self.uncommitted.contains(&file.path);
        let reading = self.reading.as_ref().map(|reading| reading.get(&file.path).copied().unwrap_or_default());
        let Reading { viewed, changed, comments: count } = reading.unwrap_or_default();
        let kind = file.kind.label();
        let label = format!("{}, {}", file.path, kind.to_lowercase());
        let label = if uncommitted { format!("{label}, not committed") } else { label };
        let label = format!("{label}{}", reading.unwrap_or_default().words());
        let tip = SharedString::from(match reading {
            None => kind.to_owned(),
            Some(_) if viewed => format!("{kind} · viewed"),
            Some(_) => format!("{kind} · press v once viewed"),
        });
        let full = SharedString::from(file.path.clone());
        let faded = |part: gpui::Div| part.when(viewed, |part| part.opacity(VIEWED));
        let (path, pick) = (file.path.clone(), pick.clone());
        let dot = div().id(("uncommitted", index)).flex_none().size(DOT).when(uncommitted, |dot| {
            dot.rounded_full().bg(theme.warning).tooltip(|window, cx| Tooltip::new("Not committed").build(window, cx))
        });
        let dot = dot.when(changed, |dot| {
            let words = "Changed since you viewed";
            dot.role(gpui::Role::Status)
                .aria_label(words)
                .rounded_full()
                .bg(theme.primary)
                .tooltip(move |window, cx| Tooltip::new(words).build(window, cx))
        });
        let open = (count > 0).then(|| {
            let words = SharedString::from(comments(count));
            h_flex()
                .id(("open-comments", index))
                .flex_none()
                .gap(space::XS)
                .typeset(Type::Meta, cx)
                .text_color(theme.muted_foreground)
                .tooltip(move |window, cx| Tooltip::new(words.clone()).build(window, cx))
                .child(icon(IconName::Chat, IconSize::Sm))
                .child(SharedString::from(count.to_string()))
        });
        h_flex()
            .id(("change", index))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(label))
            .h(RowHeight::Heading.px(cx))
            .px(space::S)
            .gap(space::S)
            .rounded(theme.radius)
            .cursor_pointer()
            .selectable(self.open.as_deref() == Some(file.path.as_str()), cx)
            .on_click(move |_, window, cx| pick(&path, window, cx))
            .child(
                faded(div().flex_none())
                    .id(("change-kind", index))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(change_icon(file.kind, cx)),
            )
            .child(
                faded(h_flex().flex_1().min_w_0().gap(space::S))
                    .id(("change-name", index))
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    .child(div().flex_shrink_0().max_w_full().truncate().child(SharedString::from(name)))
                    .child(
                        div().min_w_0().truncate().text_color(theme.muted_foreground).child(SharedString::from(dir)),
                    ),
            )
            .children(open)
            .child(dot)
            .child(faded(div().flex_none()).child(lines.render(file, cx)))
    }
}

/// What became of a file, as its icon.
pub fn change_icon(kind: ChangeKind, cx: &App) -> Icon {
    let glyph = match kind {
        ChangeKind::Added => IconName::FilePlus,
        ChangeKind::Deleted => IconName::FileMinus,
        ChangeKind::Modified | ChangeKind::Renamed => IconName::File,
    };
    icon(glyph, IconSize::Md).flex_none().text_color(kind_color(kind, cx))
}

/// What stands in the list's place, over the `branch` it's of, while nothing changed.
pub fn no_changes(branch: Option<String>, cx: &App) -> Stateful<gpui::Div> {
    let empty = empty_state(IconName::PlusMinus, "No changes", None, branch, cx);
    div().id("no-changes").role(gpui::Role::Status).aria_label("No changes").child(empty)
}

/// The lines added and removed in all of `files`.
pub fn totals(files: &[FileChange]) -> (u32, u32) {
    files.iter().fold((0, 0), |(added, removed), file| (added + file.additions, removed + file.deletions))
}

/// How wide the lines added and removed are in a list of files, so that they line up: as the widest of each.
#[derive(Clone, Copy)]
struct Columns {
    added: Pixels,
    removed: Pixels,
}

impl Columns {
    fn of_all(files: &[FileChange], window: &Window, cx: &App) -> Self {
        let widest = |most: Option<u32>, sign: &str| {
            let most = most.filter(|most| *most > 0);
            // As wide as any number of so many digits: the largest may be narrower than another.
            let widest = |digits: usize| {
                let numbers = ('0'..='9').map(|digit| format!("{sign}{}", digit.to_string().repeat(digits)));
                numbers.map(|number| text_width(&number.into(), Type::Meta, window, cx)).fold(px(0.), Pixels::max)
            };
            most.map_or(px(0.), |most| widest(most.to_string().len()))
        };
        Self {
            added: widest(files.iter().map(|file| file.additions).max(), "+"),
            removed: widest(files.iter().map(|file| file.deletions).max(), "-"),
        }
    }

    /// The place of a file's added or removed lines, empty where there are none.
    fn cell(width: Pixels, count: u32, sign: &str, color: Hsla, cx: &App) -> gpui::Div {
        let cell = div().flex_none().w(width).text_right().typeset(Type::Meta, cx).text_color(color);
        cell.when(count > 0, |cell| cell.child(SharedString::from(format!("{sign}{count}"))))
    }

    fn render(self, file: &FileChange, cx: &App) -> impl IntoElement + use<> {
        let (theme, none) = (cx.theme(), px(0.));
        let added = Self::cell(self.added, file.additions, "+", theme.success, cx);
        let removed = Self::cell(self.removed, file.deletions, "-", theme.danger, cx);
        h_flex()
            .flex_none()
            .gap(space::S)
            .children((self.added > none).then_some(added))
            .children((self.removed > none).then_some(removed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_says_how_far_it_is_reviewed() {
        let read = |viewed, comments| Reading { viewed, changed: false, comments }.words();
        assert_eq!(read(false, 0), "");
        assert_eq!(read(true, 0), ", viewed");
        assert_eq!(read(false, 1), ", 1 open comment");
        assert_eq!(read(true, 2), ", viewed, 2 open comments");
    }
}
