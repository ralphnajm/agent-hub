//! What isn't committed in a repo, in the panel beside its graph: the files
//! in conflict, staged and changed since, each opening its diff in a tab. It
//! also has the `git_working` connector (`ar_store::git_working`) read them
//! again as files change, only while the graph or one of those diffs is on
//! screen. Nothing here runs git, or changes the repo.

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window, div, px,
    uniform_list,
};
use gpui_component::menu::ContextMenuExt as _;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::files::{Folder, Touched, history_item};
use super::repo_commit::{file_row, files_words, more_row, totals};
use super::repo_history::note;
use crate::data::Live;
use crate::ui::sizes::{SizeExt as _, Text};
use ar_data::{Actor, Entity as _};
use ar_repo::working::Working;
use ar_store::git_working::{self, OpenFile, WorkingAction, WorkingRequest, WorkingTree};
use ar_store::ui_state::WorkArea;

/// What the panel tells whoever shows it.
pub enum WorkingEvent {
    /// The user picked a file.
    Open(WorkArea, String),
    /// The user wants a file's history.
    History(WorkArea, String),
}

/// What `area` is called.
pub fn area_name(area: WorkArea) -> &'static str {
    match area {
        WorkArea::Conflicted => "Conflicted",
        WorkArea::Staged => "Staged",
        WorkArea::Unstaged => "Unstaged",
    }
}

/// What's on screen of a repo's uncommitted changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Showing {
    #[default]
    Nothing,
    /// The graph, with their row.
    Graph,
    /// What changed in one file.
    Diff(OpenFile),
}

/// A row of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Section(WorkArea),
    /// A file, by its place in the section's list.
    File(WorkArea, usize),
    /// How many more there are.
    More(WorkArea),
}

fn listed(working: &Working, area: WorkArea) -> &ar_repo::commit::Listed {
    match area {
        WorkArea::Conflicted => &working.conflicted,
        WorkArea::Staged => &working.staged,
        WorkArea::Unstaged => &working.unstaged,
    }
}

fn rows(working: &Working) -> Vec<Row> {
    let mut rows = Vec::new();
    for area in [WorkArea::Conflicted, WorkArea::Staged, WorkArea::Unstaged] {
        let listed = listed(working, area);
        if listed.count() > 0 {
            rows.push(Row::Section(area));
            rows.extend((0..listed.files.len()).map(|index| Row::File(area, index)));
            rows.extend((listed.more > 0).then_some(Row::More(area)));
        }
    }
    rows
}

/// The uncommitted changes of one repo.
pub struct RepoWorking {
    root: PathBuf,
    tree: Entity<Live<Option<WorkingTree>>>,
    request: Entity<Live<Option<WorkingRequest>>>,
    showing: Showing,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<WorkingEvent> for RepoWorking {}

impl RepoWorking {
    pub fn new(root: PathBuf, folder: &Entity<Folder>, cx: &mut Context<Self>) -> Self {
        let at = root.clone();
        let tree = Live::new(&[WorkingTree::KIND], move |read| git_working::tree(read, &at), cx);
        let at = root.clone();
        let request = Live::new(&[WorkingRequest::KIND], move |read| git_working::request(read, &at), cx);
        cx.observe(&tree, |_, _, cx| cx.notify()).detach();
        cx.observe(&request, |_, _, cx| cx.notify()).detach();
        cx.subscribe(folder, |this, _, _: &Touched, cx| this.ask(cx)).detach();
        Self { root, tree, request, showing: Showing::Nothing, scroll: UniformListScrollHandle::new() }
    }

    /// Says what's on screen, and has it read when that's new.
    pub fn set_showing(&mut self, showing: Showing, cx: &mut Context<Self>) {
        if self.showing != showing {
            self.showing = showing;
            self.ask(cx);
        }
    }

    fn ask(&self, cx: &mut Context<Self>) {
        let file = match &self.showing {
            Showing::Nothing => return,
            Showing::Graph => None,
            Showing::Diff(file) => Some(file.clone()),
        };
        crate::data::apply(Actor::App, WorkingAction::Ask { root: self.root.clone(), file }, cx);
    }

    fn render_row(working: &Working, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        match row {
            Row::Section(area) => {
                let text = SharedString::from(format!("{} ({})", area_name(area), listed(working, area).count()));
                h_flex()
                    .id(area_name(area))
                    .role(gpui::Role::Label)
                    .aria_value(text.clone())
                    .h_7()
                    .px_3()
                    .text(Text::Xs, cx)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if area == WorkArea::Conflicted { theme.warning } else { theme.muted_foreground })
                    .child(text)
                    .into_any_element()
            }
            Row::More(area) => more_row(listed(working, area).more, cx),
            Row::File(area, index) => {
                let Some(file) = listed(working, area).files.get(index) else { return div().into_any_element() };
                let (path, of, view) = (file.path.clone(), file.path.clone(), cx.weak_entity());
                let id = SharedString::from(format!("{}-{index}", area_name(area)));
                file_row(id, file, Some(area_name(area)), cx)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(WorkingEvent::Open(area, path.clone()))))
                    .context_menu(move |menu, _, _| {
                        let (view, path) = (view.clone(), of.clone());
                        menu.item(history_item(move |cx| {
                            let _ = view.update(cx, |_, cx| cx.emit(WorkingEvent::History(area, path.clone())));
                        }))
                    })
                    .into_any_element()
            }
        }
    }
}

impl Render for RepoWorking {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let failed = self.request.read(cx).get().as_ref().and_then(|request| request.failed.clone());
        let panel = v_flex().size_full();
        if let Some(failed) = failed {
            return panel.child(note(format!("Couldn't read the uncommitted changes: {failed}"), cx));
        }
        let Some(working) = self.tree.read(cx).get().as_ref().map(|tree| tree.working.clone()) else { return panel };
        if working.files == 0 {
            return panel.child(note("No uncommitted changes".to_owned(), cx));
        }
        let title = format!("Uncommitted changes · {}", files_words(working.files));
        let header = div()
            .flex_none()
            .px_3()
            .py_2p5()
            .border_b_1()
            .border_color(theme.border)
            .text(Text::Sm, cx)
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                div()
                    .id("working-title")
                    .role(gpui::Role::Label)
                    .aria_value(SharedString::from(title))
                    .child("Uncommitted changes"),
            );
        let totals = totals(working.files, &[&working.staged, &working.unstaged], cx);
        let rows = rows(&working);
        let list = uniform_list(
            "working-files",
            rows.len(),
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                range.map(|index| Self::render_row(&working, rows[index], cx)).collect()
            }),
        )
        .track_scroll(&self.scroll)
        .pb(px(4.))
        .size_full();
        panel.child(header).child(totals).child(div().flex_1().min_h_0().child(list))
    }
}

#[cfg(test)]
mod tests {
    use ar_repo::changes::ChangeKind;
    use ar_repo::commit::{FileStat, Listed};

    use super::*;

    #[test]
    fn sections_with_nothing_in_them_are_left_out() {
        let file = FileStat { path: "a".into(), from: None, kind: ChangeKind::Modified, lines: None };
        let working = Working {
            files: 1,
            staged: Listed { files: vec![file.clone()], more: 0 },
            unstaged: Listed { files: vec![file], more: 3 },
            ..Working::default()
        };
        let (staged, unstaged) = (WorkArea::Staged, WorkArea::Unstaged);
        assert_eq!(
            rows(&working),
            [
                Row::Section(staged),
                Row::File(staged, 0),
                Row::Section(unstaged),
                Row::File(unstaged, 0),
                Row::More(unstaged)
            ]
        );
        assert_eq!(rows(&Working::default()), []);
    }
}
