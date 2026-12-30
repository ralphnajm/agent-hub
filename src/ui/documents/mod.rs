//! Documents: the app-wide library of rich-text documents, in folders. The sidebar is the folder
//! tree; the main area is the open document, edited in place (`ui::doc_editor`) with its history
//! and the tickets that link it beside it.
//!
//! The library is read from the local data layer through a [`Live`] query, so what an agent's
//! tools write shows without asking. Everything the user changes goes through [`DocAction`].
//! Edits are saved as versions by a debounced autosave: a burst of typing makes one version.

mod page;
mod pane;
mod sidebar;

pub use page::DocPage;
pub use pane::{DocPane, DocPaneEvent, flush_all};
use pane::{apply as apply_op, done};

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Subscription, Window};
use gpui_component::input::{InputEvent, InputState};

use crate::data::{self, Live};
use crate::quick_open::FoundDocument;
use ar_data::{Error, Hub, Reader};
use ar_store::ui_state::{SidebarGroup, SidebarState};
use ar_tasks::connection::{Connection, connection};
use ar_tasks::documents::{self, Applied, DocId, DocState, Document, Folder, FolderFilter, FolderId, Op, Place};
use ar_tasks::{Host, ProjectId, projects};

/// The kinds of entity the tree shows: the library, and where in Linear a document can be made.
const KINDS: &[&str] = &["doc_folder", "document", "project", "connection"];

/// Every folder and document, as last committed.
#[derive(Debug, Clone, Default)]
pub struct Library {
    folders: Vec<Folder>,
    docs: Vec<Document>,
    /// The connection to Linear, when it's on.
    linear: Option<Connection>,
    /// The open projects that are in Linear, for a new document.
    projects: Vec<(ProjectId, String)>,
}

fn read_library(read: &Reader<'_>) -> Result<Library, Error> {
    let linear = connection(read, Host::Linear)?.filter(|connection| connection.on);
    let mut open = projects::list(read, false)?;
    open.retain(|project| {
        // One whose creation wasn't answered yet can't have documents.
        let made = project.remote.as_ref().is_some_and(|remote| remote.remote_updated.is_some());
        made && !project.status.is_closed() && linear.as_ref().is_some_and(|on| project.is_on(Host::Linear, &on.id))
    });
    Ok(Library {
        folders: documents::folders(read)?,
        docs: documents::list(read, FolderFilter::All, true, "")?,
        linear,
        projects: open.into_iter().map(|project| (project.id, project.name)).collect(),
    })
}

/// What Documents tells the window.
pub enum DocumentsEvent {
    /// A document was picked in the library, the one open perhaps.
    Picked,
}

/// A folder being renamed in the tree.
struct Renaming {
    id: FolderId,
    input: Entity<InputState>,
    _events: Subscription,
}

pub struct Documents {
    hub: Arc<Hub>,
    /// The library's query, which keeps being followed while it's held.
    query: Entity<Live<Library>>,
    library: Library,
    expanded: BTreeSet<SidebarGroup>,
    /// The page of the document open.
    page: Entity<DocPage>,
    /// Its document, edited in place.
    pub(crate) pane: Entity<DocPane>,
    renaming: Option<Renaming>,
    /// The folder new documents and folders go in.
    target: Option<FolderId>,
    _pane_events: Subscription,
    _live: Subscription,
}

impl EventEmitter<DocumentsEvent> for Documents {}

impl Documents {
    pub fn new(sidebar: &SidebarState, cx: &mut Context<Self>) -> Self {
        let hub = data::hub(cx);
        let live = Live::new(KINDS, read_library, cx);
        let library = live.read(cx).get().clone();
        let shown = cx.new(DocPage::new);
        let pane = shown.read(cx).pane.clone();
        let pane_events = cx.observe(&pane, |_, _, cx| cx.notify());
        let live_events = cx.observe(&live, |this, live, cx| {
            this.library = live.read(cx).get().clone();
            cx.notify();
        });
        let expanded =
            sidebar.expanded.iter().filter(|group| matches!(group, SidebarGroup::DocFolder(_))).cloned().collect();
        let mut this = Self {
            hub,
            query: live,
            library,
            expanded,
            page: shown,
            pane,
            renaming: None,
            target: None,
            _pane_events: pane_events,
            _live: live_events,
        };
        if let Some(key) = sidebar.document.as_deref().and_then(|key| key.parse().ok()) {
            this.open_document(key, cx);
        }
        this
    }

    /// Notes in `sidebar` what's open here, to keep with the rest of the window's state.
    pub fn note(&self, sidebar: &mut SidebarState, cx: &App) {
        sidebar.expanded.retain(|group| !matches!(group, SidebarGroup::DocFolder(_) | SidebarGroup::DocsArchived));
        sidebar.expanded.extend(self.expanded.iter().cloned());
        sidebar.document = self.open(cx).map(DocId::key);
    }

    /// The document open.
    pub(crate) fn open(&self, cx: &App) -> Option<DocId> {
        self.pane.read(cx).key
    }

    /// Whether the library has document `key`, archived or not.
    pub(crate) fn has(&self, key: DocId) -> bool {
        // One just made isn't in the library as last read.
        self.library.docs.iter().any(|doc| doc.id == key)
            || self.hub.read(|read| documents::document(read, key)).is_ok_and(|doc| doc.is_some())
    }

    /// What a link's card says of document `key`: its title, where it is, and whether it's archived.
    pub(crate) fn summary(&self, key: DocId) -> Option<(String, String, bool)> {
        let doc = self.library.docs.iter().find(|doc| doc.id == key)?;
        let place = doc.folder.map_or_else(|| "Library".to_owned(), |folder| self.folder_path(folder));
        Some((doc.title.clone(), place, doc.state == DocState::Archived))
    }

    fn is_open(&self, group: &SidebarGroup) -> bool {
        self.expanded.contains(group)
    }

    fn toggle(&mut self, group: SidebarGroup, cx: &mut Context<Self>) {
        if !self.expanded.remove(&group) {
            self.expanded.insert(group);
        }
        cx.notify();
    }

    // ---- writing ----

    /// Applies `op` as the user. A refusal or a failure is said in the status bar.
    fn apply(&self, op: Op, cx: &mut App) -> Option<Applied> {
        apply_op(&self.hub, op, cx)
    }

    /// The documents, archived ones too, newest first, with the folders holding each
    /// (`Guides/Releases`), for finding them from anywhere.
    pub fn for_search(&self) -> Vec<FoundDocument> {
        let folder_path = |mut at: Option<FolderId>| {
            let mut names = Vec::new();
            // Folders are never deep, and a loop in the data mustn't hang the app.
            while let Some(folder) = at.and_then(|id| self.library.folders.iter().find(|folder| folder.id == id)) {
                names.push(folder.name.as_str());
                at = folder.parent;
                if names.len() > 32 {
                    break;
                }
            }
            names.reverse();
            names.join("/")
        };
        let mut docs: Vec<&Document> = self.library.docs.iter().collect();
        docs.sort_by_key(|doc| std::cmp::Reverse(doc.updated));
        docs.into_iter()
            .map(|doc| FoundDocument {
                id: doc.id,
                title: doc.title.clone(),
                folder: folder_path(doc.folder),
                archived: doc.state == DocState::Archived,
                host: doc.remote.as_ref().map(|remote| remote.host),
            })
            .collect()
    }

    // ---- opening ----

    pub fn open_document(&mut self, key: DocId, cx: &mut Context<Self>) {
        self.pane.update(cx, |pane, cx| pane.open(key, cx));
        if let Some(detail) = &self.pane.read(cx).detail {
            self.target = detail.doc.folder;
        }
        cx.notify();
    }

    /// Opens document `key` from the library.
    fn pick(&mut self, key: DocId, cx: &mut Context<Self>) {
        self.open_document(key, cx);
        cx.emit(DocumentsEvent::Picked);
    }

    /// Closes the document open, back to the library alone.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.pane.update(cx, DocPane::close);
        cx.notify();
    }

    /// Saves the edits waiting in the open document, as on leaving the screen.
    pub fn flush(&mut self, cx: &mut Context<Self>) {
        self.pane.update(cx, DocPane::flush);
    }

    /// Makes a document here, in `folder`; at the library's root when that's one the sync keeps.
    pub fn new_document(&mut self, folder: Option<FolderId>, window: &mut Window, cx: &mut Context<Self>) {
        self.create_document(Place::Folder(self.own_folder(folder)), window, cx);
    }

    /// Makes a document in Linear, in `project`.
    fn new_linear_document(&mut self, project: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        self.create_document(Place::Linear(project), window, cx);
    }

    /// `folder`, unless the sync keeps it.
    fn own_folder(&self, folder: Option<FolderId>) -> Option<FolderId> {
        folder.filter(|id| !self.library.folders.iter().any(|folder| folder.id == *id && folder.is_kept()))
    }

    fn create_document(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let op = Op::Create { title: "Untitled".into(), place, text: String::new(), ticket: None };
        let Some(Applied::Document { key, .. }) = self.apply(op, cx) else { return };
        // The folder of a project, which may have been made for it, and the one that's in.
        let path = self.hub.read(|read| {
            let mut at = documents::document(read, key)?.and_then(|doc| doc.folder);
            let folders = documents::folders(read)?;
            let mut path = Vec::new();
            while let Some(folder) = at.filter(|id| !path.contains(id)) {
                path.push(folder);
                at = folders.iter().find(|found| found.id == folder).and_then(|found| found.parent);
            }
            Ok(path)
        });
        self.expanded.extend(path.unwrap_or_default().into_iter().map(|folder| SidebarGroup::DocFolder(folder.0)));
        self.pick(key, cx);
        self.pane.update(cx, |pane, cx| pane.start_title(window, cx));
    }

    pub fn new_folder(&mut self, parent: Option<FolderId>, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.own_folder(parent);
        let Some(Applied::Folder(id)) = self.apply(Op::CreateFolder { name: "New folder".into(), parent }, cx) else {
            return;
        };
        if let Some(parent) = parent {
            self.expanded.insert(SidebarGroup::DocFolder(parent.0));
        }
        self.target = Some(id);
        // Its row has to be in the next frame: a name box that isn't drawn loses the keys.
        self.query.update(cx, Live::read_again);
        self.start_rename(id, "New folder", window, cx);
    }

    fn set_archived(&mut self, key: DocId, archived: bool, cx: &mut Context<Self>) {
        if self.open(cx) == Some(key) {
            self.flush(cx);
        }
        let op = if archived { Op::Archive { key } } else { Op::Restore { key } };
        if self.apply(op, cx).is_some() {
            done(if archived { format!("Archived {key}") } else { format!("Restored {key}") }, cx);
        }
    }

    fn move_document(&mut self, key: DocId, folder: Option<FolderId>, cx: &mut Context<Self>) {
        if self.apply(Op::Move { key, folder }, cx).is_some() {
            let place = folder.map_or_else(|| "the library".to_owned(), |id| self.folder_path(id));
            done(format!("Moved {key} to {place}"), cx);
        }
    }

    fn move_folder(&mut self, id: FolderId, parent: Option<FolderId>, cx: &mut Context<Self>) {
        if self.apply(Op::MoveFolder { id, parent }, cx).is_some() {
            if let Some(parent) = parent {
                self.expanded.insert(SidebarGroup::DocFolder(parent.0));
            }
            done("Moved the folder", cx);
        }
    }

    fn delete_folder(&mut self, id: FolderId, cx: &mut Context<Self>) {
        if self.apply(Op::DeleteFolder { id }, cx).is_some() {
            self.expanded.remove(&SidebarGroup::DocFolder(id.0));
            if self.target == Some(id) {
                self.target = None;
            }
            done("Deleted the folder", cx);
        }
    }

    // ---- folders ----

    /// `id`'s name with its parents', such as `Guides / Release`.
    fn folder_path(&self, id: FolderId) -> String {
        let mut names = Vec::new();
        let mut at = Some(id);
        while let Some(current) = at {
            let Some(folder) = self.library.folders.iter().find(|folder| folder.id == current) else { break };
            names.push(folder.name.clone());
            at = folder.parent;
            if names.len() > self.library.folders.len() {
                break;
            }
        }
        names.reverse();
        names.join(" / ")
    }

    /// Whether `id` is `of` or inside it.
    fn within(&self, id: FolderId, of: FolderId) -> bool {
        let mut at = Some(id);
        for _ in 0..=self.library.folders.len() {
            match at {
                Some(current) if current == of => return true,
                Some(current) => {
                    at = self
                        .library
                        .folders
                        .iter()
                        .find(|folder| folder.id == current)
                        .and_then(|folder| folder.parent);
                }
                None => return false,
            }
        }
        false
    }

    fn start_rename(&mut self, id: FolderId, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let name = name.to_owned();
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_value(name, window, cx);
            input
        });
        let events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit_rename(cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.renaming = Some(Renaming { id, input, _events: events });
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else { return };
        let name = renaming.input.read(cx).value().trim().to_owned();
        let changed = self.library.folders.iter().any(|folder| folder.id == renaming.id && folder.name != name);
        if !name.is_empty() && changed {
            self.apply(Op::RenameFolder { id: renaming.id, name }, cx);
        }
        cx.notify();
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            cx.notify();
        }
    }
}
