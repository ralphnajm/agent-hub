//! Documents' sidebar: what makes folders and documents, and the folder tree.

use gpui::{
    AnyElement, AppContext as _, Context, ElementId, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::input::Input;
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Sizable as _, v_flex};

use super::Documents;
use crate::ui::icons::{IconName, icon};
use crate::ui::parts::{SidebarRow, heading_button, sidebar_heading, sidebar_note};
use crate::ui::sidebar::chevron;
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_store::ui_state::SidebarGroup;
use ar_tasks::documents::{DocId, DocState, Document, Folder, FolderId};

/// What a row being dragged is.
#[derive(Clone)]
enum Item {
    Document(DocId),
    Folder(FolderId),
}

/// A folder or document row being dragged to a folder.
#[derive(Clone)]
struct Dragged {
    item: Item,
    label: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(theme.ring)
            .bg(theme.popover)
            .shadow_lg()
            .text(Text::Sm, cx)
            .child(self.label.clone())
    }
}

fn row_id(kind: &'static str, id: u64) -> ElementId {
    (kind, usize::try_from(id).unwrap_or_default()).into()
}

/// One row of the tree: how deep it is, and what it shows.
enum Row {
    Folder { folder: Folder, depth: usize },
    Document { doc: Box<Document>, depth: usize },
}

impl Documents {
    /// The section's name above the tree, and what makes a folder or a document.
    pub fn render_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let (this, target) = (cx.weak_entity(), self.target);
        let new = heading_button("documents-new", IconName::Plus, "New")
            .tooltip("New document or folder")
            .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                let (document, folder) = (this.clone(), this.clone());
                menu.item(PopupMenuItem::new("New document").icon(icon(IconName::FilePlus, IconSize::Sm)).on_click(
                    move |_, window, cx| {
                        let _ = document.update(cx, |this, cx| this.new_document(target, window, cx));
                    },
                ))
                .item(
                    PopupMenuItem::new("New folder").icon(icon(IconName::FolderPlus, IconSize::Sm)).on_click(
                        move |_, window, cx| {
                            let _ = folder.update(cx, |this, cx| this.new_folder(target, window, cx));
                        },
                    ),
                )
            });
        sidebar_heading("Documents", Some(new.into_any_element()), cx).into_any_element()
    }

    /// The folders in `parent` with what those opened hold, then the documents there. Archived
    /// documents aren't listed.
    fn folder_rows(&self, parent: Option<FolderId>, depth: usize, rows: &mut Vec<Row>) {
        for folder in self.library.folders.iter().filter(|folder| folder.parent == parent) {
            rows.push(Row::Folder { folder: folder.clone(), depth });
            if self.is_open(&SidebarGroup::DocFolder(folder.id.0)) {
                self.folder_rows(Some(folder.id), depth + 1, rows);
            }
        }
        let mut docs: Vec<&Document> =
            self.library.docs.iter().filter(|doc| doc.folder == parent && doc.state == DocState::Active).collect();
        docs.sort_by_key(|doc| (doc.title.to_lowercase(), doc.id));
        rows.extend(docs.into_iter().map(|doc| Row::Document { doc: Box::new(doc.clone()), depth }));
    }

    /// The folder tree.
    pub fn render_tree(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = Vec::new();
        self.folder_rows(None, 0, &mut rows);
        let empty = rows.is_empty();
        let root = cx.weak_entity();
        let mut list = v_flex();
        for row in rows {
            list = list.child(match row {
                Row::Folder { folder, depth } => self.render_folder(&folder, depth, cx),
                Row::Document { doc, depth } => self.render_document_row(&doc, depth, cx),
            });
        }
        v_flex()
            .id("documents-tree")
            .size_full()
            .min_h_32()
            // Dropped on bare ground, a row goes back to the library's root.
            .drag_over::<Dragged>(|style, _, _, cx| style.bg(cx.theme().sidebar_accent.opacity(0.4)))
            .on_drop(move |dragged: &Dragged, _, cx| {
                let _ = root.update(cx, |this, cx| this.drop_on(&dragged.item, None, cx));
            })
            .child(list)
            .when(empty, |tree| tree.child(sidebar_note("No documents yet", cx)))
            .into_any_element()
    }

    fn drop_on(&mut self, item: &Item, folder: Option<FolderId>, cx: &mut Context<Self>) {
        match *item {
            Item::Document(key) => self.move_document(key, folder, cx),
            Item::Folder(id) if Some(id) != folder => self.move_folder(id, folder, cx),
            Item::Folder(_) => {}
        }
    }

    fn render_folder(&self, folder: &Folder, depth: usize, cx: &mut Context<Self>) -> AnyElement {
        let id = folder.id;
        let group = SidebarGroup::DocFolder(id.0);
        let open = self.is_open(&group);
        // Where a new document goes, unless one is open: that one is marked then.
        let selected = self.target == Some(id) && self.open(cx).is_none();
        let renaming = self.renaming.as_ref().filter(|renaming| renaming.id == id).map(|r| r.input.clone());
        let view = cx.weak_entity();
        let empty = !self.library.docs.iter().any(|doc| doc.folder == Some(id))
            && !self.library.folders.iter().any(|other| other.parent == Some(id));
        let destinations = self.destinations(|dest| dest != id && !self.within(dest, id));
        let dragged = Dragged { item: Item::Folder(id), label: SharedString::from(folder.name.clone()) };
        let toggled = group.clone();
        let mut row = SidebarRow::new(row_id("doc-folder", id.0), folder.name.clone())
            .depth(depth)
            .selected(selected)
            .leading(icon(chevron(open), IconSize::Sm));
        if let Some(input) = renaming {
            let field = div().child(Input::new(&input).small()).on_key_down(cx.listener(
                |this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        this.cancel_rename(cx);
                    }
                },
            ));
            row = row.editing(field);
        }
        row.build(cx)
            .aria_label(SharedString::from(format!("Folder {}", folder.name)))
            .drag_over::<Dragged>(|style, _, _, cx| {
                style.bg(cx.theme().sidebar_accent).border_1().border_color(cx.theme().ring)
            })
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .on_drop({
                let view = view.clone();
                move |dragged: &Dragged, _, cx| {
                    cx.stop_propagation();
                    let _ = view.update(cx, |this, cx| {
                        this.expanded.insert(SidebarGroup::DocFolder(id.0));
                        this.drop_on(&dragged.item, Some(id), cx);
                    });
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.target = Some(id);
                this.toggle(toggled.clone(), cx);
            }))
            .context_menu({
                let name = folder.name.clone();
                move |menu, window, cx| {
                    let (rename, document, subfolder, delete) =
                        (view.clone(), view.clone(), view.clone(), view.clone());
                    let name = name.clone();
                    let menu = menu
                        .item(
                            PopupMenuItem::new("New document here")
                                .icon(icon(IconName::FilePlus, IconSize::Sm))
                                .on_click(move |_, window, cx| {
                                    let _ = document.update(cx, |this, cx| this.new_document(Some(id), window, cx));
                                }),
                        )
                        .item(
                            PopupMenuItem::new("New folder here")
                                .icon(icon(IconName::FolderPlus, IconSize::Sm))
                                .on_click(move |_, window, cx| {
                                    let _ = subfolder.update(cx, |this, cx| this.new_folder(Some(id), window, cx));
                                }),
                        )
                        .item(PopupMenuItem::new("Rename").icon(icon(IconName::Pencil, IconSize::Sm)).on_click(
                            move |_, window, cx| {
                                let _ = rename.update(cx, |this, cx| this.start_rename(id, &name, window, cx));
                            },
                        ));
                    let mover = view.clone();
                    let destinations = destinations.clone();
                    let menu = menu.submenu("Move to…", window, cx, move |menu, _, _| {
                        move_items(menu, &destinations, &[], &mover, move |this, dest, cx| {
                            this.move_folder(id, dest, cx);
                        })
                    });
                    menu.separator().item(
                        PopupMenuItem::new("Delete folder")
                            .icon(icon(IconName::Trash, IconSize::Sm))
                            .danger()
                            .disabled(!empty)
                            .on_click(move |_, _, cx| {
                                let _ = delete.update(cx, |this, cx| this.delete_folder(id, cx));
                            }),
                    )
                }
            })
            .into_any_element()
    }

    fn render_document_row(&self, doc: &Document, depth: usize, cx: &mut Context<Self>) -> AnyElement {
        let key = doc.id;
        let selected = self.open(cx) == Some(key);
        let view = cx.weak_entity();
        let destinations = self.destinations(|_| true);
        let current = doc.folder;
        let dragged = Dragged { item: Item::Document(key), label: SharedString::from(doc.title.clone()) };
        SidebarRow::new(row_id("doc-row", key.0), doc.title.clone())
            .depth(depth)
            .selected(selected)
            .leading(icon(IconName::FileText, IconSize::Md))
            .build(cx)
            .aria_label(SharedString::from(format!("{key} {}", doc.title)))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .on_click(cx.listener(move |this, _, _, cx| this.pick(key, cx)))
            .context_menu({
                move |menu, window, cx| {
                    let (rename, archive, mover) = (view.clone(), view.clone(), view.clone());
                    let destinations = destinations.clone();
                    menu.item(PopupMenuItem::new("Rename").icon(icon(IconName::Pencil, IconSize::Sm)).on_click(
                        move |_, window, cx| {
                            let _ = rename.update(cx, |this, cx| {
                                this.pick(key, cx);
                                this.pane.update(cx, |pane, cx| pane.start_title(window, cx));
                            });
                        },
                    ))
                    .submenu("Move to…", window, cx, move |menu, _, _| {
                        move_items(menu, &destinations, &[current], &mover, move |this, dest, cx| {
                            this.move_document(key, dest, cx);
                        })
                    })
                    .separator()
                    .item(
                        PopupMenuItem::new("Archive").icon(icon(IconName::Archive, IconSize::Sm)).on_click(
                            move |_, _, cx| {
                                let _ = archive.update(cx, |this, cx| this.set_archived(key, true, cx));
                            },
                        ),
                    )
                }
            })
            .into_any_element()
    }

    /// Where something can be moved: the library, then each folder `allowed` says, by path.
    fn destinations(&self, allowed: impl Fn(FolderId) -> bool) -> Vec<(Option<FolderId>, SharedString)> {
        let mut folders: Vec<_> = self
            .library
            .folders
            .iter()
            .filter(|folder| allowed(folder.id))
            .map(|folder| (Some(folder.id), SharedString::from(self.folder_path(folder.id))))
            .collect();
        folders.sort_by_key(|(_, path)| path.to_lowercase());
        std::iter::once((None, SharedString::from("Library"))).chain(folders).collect()
    }
}

/// The items of a "Move to…" submenu: each destination, the current one checked.
fn move_items(
    menu: PopupMenu,
    destinations: &[(Option<FolderId>, SharedString)],
    checked: &[Option<FolderId>],
    view: &WeakEntity<Documents>,
    to: impl Fn(&mut Documents, Option<FolderId>, &mut Context<Documents>) + Clone + 'static,
) -> PopupMenu {
    destinations.iter().fold(menu, |menu, (dest, label)| {
        let (view, to, dest) = (view.clone(), to.clone(), *dest);
        menu.item(PopupMenuItem::new(label.clone()).checked(checked.contains(&dest)).on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| to(this, dest, cx));
        }))
    })
}
