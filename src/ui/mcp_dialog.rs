//! The dialog that adds an MCP server, or changes one: first how to add it
//! (by hand, or from the agents' own files), then the form or the import in
//! its place. A click on a server in the list opens the form alone.

use std::collections::BTreeMap;
use std::path::PathBuf;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::notification::Notification;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};

use crate::data::{self, Live};
use crate::ui::icons::{IconName, icon};
use crate::ui::mcp_import::{self, Choice};
use crate::ui::notifications::toast;
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_agents::mcp::RemoteKind;
use ar_store::mcp::{self as store, McpServer, Transport};

/// The import's list keeps its height as it's filtered.
const LIST: f32 = 320.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// How to add a server.
    Ways,
    Form,
    Import,
}

pub struct McpDialog {
    view: View,
    servers: Entity<Live<Vec<McpServer>>>,
    form: Form,
    /// What the import found; none while it looks.
    choices: Option<Vec<Choice>>,
    search: Entity<InputState>,
    /// The first view's two rows.
    ways: [FocusHandle; 2],
    _subscriptions: Vec<Subscription>,
}

/// The fields of a server.
struct Form {
    /// The server being changed; none for a new one.
    original: Option<McpServer>,
    name: Entity<InputState>,
    /// At a URL, rather than a command.
    remote: bool,
    /// The program, quoted when it has a space; a whole command line is taken apart.
    command: Entity<InputState>,
    /// What the command last held: more than a letter longer now was pasted.
    typed: String,
    args: Entity<InputState>,
    url: Entity<InputState>,
    env: Vec<ValueRow>,
    headers: Vec<ValueRow>,
    /// Whether the rest of the options show.
    more: bool,
    /// The folder a command starts in.
    folder: Entity<InputState>,
    /// Whether every thread of the app's own agent has the one connection to it.
    shared: bool,
}

/// An environment variable or a header.
struct ValueRow {
    name: Entity<InputState>,
    /// Hidden as typed; empty keeps the value the name had.
    value: Entity<InputState>,
}

impl ValueRow {
    fn new(name: String, kept: bool, window: &mut Window, cx: &mut App) -> Self {
        let placeholder = if kept { "Unchanged" } else { "Value" };
        Self {
            name: field("Name", name, window, cx),
            value: cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(true)),
        }
    }
}

fn field(placeholder: &'static str, value: String, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder(placeholder);
        if !value.is_empty() {
            input.set_value(value, window, cx);
        }
        input
    })
}

impl Form {
    fn new(original: Option<McpServer>, window: &mut Window, cx: &mut App) -> Self {
        let kept = original.as_ref().map_or_default(|server| crate::mcp::valued(&server.id));
        let (mut command, mut args, mut url, mut folder): (String, String, String, String) = Default::default();
        let (mut env, mut headers) = (Vec::new(), Vec::new());
        let rows = |names: &[String], window: &mut Window, cx: &mut App| -> Vec<ValueRow> {
            names.iter().map(|name| ValueRow::new(name.clone(), kept.contains(name), window, cx)).collect()
        };
        match original.as_ref().map(|server| &server.transport) {
            Some(Transport::Stdio { command: program, args: given, env: names, cwd }) => {
                command = join_words(std::slice::from_ref(program));
                args = join_words(given);
                folder = cwd.as_ref().map_or_default(|cwd| cwd.display().to_string());
                env = rows(names, window, cx);
            }
            Some(Transport::Remote { url: at, headers: names, .. }) => {
                url.clone_from(at);
                headers = rows(names, window, cx);
            }
            None => {}
        }
        let shared = original.as_ref().is_some_and(|server| server.shared);
        Self {
            name: field("notes", original.as_ref().map_or_default(|server| server.name.clone()), window, cx),
            remote: !url.is_empty(),
            typed: command.clone(),
            command: field("npx", command, window, cx),
            args: field("-y notes-mcp", args, window, cx),
            url: field("https://example.com/mcp", url, window, cx),
            env,
            headers,
            // Open for a server that uses one of them.
            more: shared || !folder.is_empty(),
            folder: field("The thread's folder", folder, window, cx),
            shared,
            original,
        }
    }

    fn values(&self) -> &[ValueRow] {
        if self.remote { &self.headers } else { &self.env }
    }

    fn values_mut(&mut self) -> &mut Vec<ValueRow> {
        if self.remote { &mut self.headers } else { &mut self.env }
    }

    /// Whether one of its fields has the focus.
    fn focused(&self, window: &Window, cx: &App) -> bool {
        let fields = [&self.name, &self.command, &self.args, &self.url, &self.folder];
        let values = self.values().iter().flat_map(|row| [&row.name, &row.value]);
        fields.into_iter().chain(values).any(|input| input.read(cx).focus_handle(cx).is_focused(window))
    }

    /// The server as filled in, and the values given.
    fn server(&self, cx: &App) -> (McpServer, BTreeMap<String, String>) {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let (mut names, mut values) = (Vec::new(), BTreeMap::new());
        for row in self.values() {
            let (name, value) = (text(&row.name), row.value.read(cx).value().to_string());
            if name.is_empty() && value.is_empty() {
                continue;
            }
            // Pasted with its name, as an `.env` file has it.
            let value = value.trim().strip_prefix(&format!("{name}=")).map(str::to_owned).unwrap_or(value);
            if !value.is_empty() {
                values.insert(name.clone(), value);
            }
            names.push(name);
        }
        let original = self.original.as_ref();
        let transport = if self.remote {
            remote(&text(&self.url), names, original)
        } else {
            program(&text(&self.command), &text(&self.args), names, &text(&self.folder))
        };
        let server = McpServer {
            id: original.map_or_else(store::new_id, |server| server.id.clone()),
            name: text(&self.name),
            transport,
            enabled: original.is_none_or(|server| server.enabled),
            shared: self.shared,
            created: original.map_or_else(crate::clock::now, |server| server.created),
            imported_from: original.and_then(|server| server.imported_from),
        };
        (server, values)
    }
}

/// The repos whose agents' files are read: every repo's.
pub(super) fn repos() -> Vec<PathBuf> {
    data::settings().read(|settings| settings.repos.clone())
}

impl McpDialog {
    /// Opens it to add a server.
    pub fn add(window: &mut Window, cx: &mut App) {
        let dialog = cx.new(|cx| Self::new(None, window, cx));
        dialog.update(cx, |dialog, cx| dialog.show_ways(window, cx));
        Self::open(dialog, window, cx);
    }

    /// Opens the form of `server`.
    pub fn edit(server: McpServer, window: &mut Window, cx: &mut App) {
        let dialog = cx.new(|cx| Self::new(Some(server), window, cx));
        Self::open(dialog, window, cx);
    }

    fn open(dialog: Entity<Self>, window: &mut Window, cx: &mut App) {
        window.open_dialog(cx, move |dialog_window, _, cx| {
            let entered = dialog.clone();
            dialog_window
                .title(dialog.read(cx).title())
                .w(px(560.))
                // Enter in a field saves, and presses what else has the focus; it never closes the dialog itself.
                .on_ok(move |_, window, cx| {
                    entered.update(cx, |dialog, cx| {
                        if dialog.view == View::Form && dialog.form.focused(window, cx) {
                            dialog.save(window, cx);
                        } else {
                            cx.propagate();
                        }
                    });
                    false
                })
                .child(dialog.clone())
        });
    }

    fn new(original: Option<McpServer>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let servers = Live::new(store::KINDS, store::all, cx);
        let found = crate::mcp::changes(cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let form = Form::new(original, window, cx);
        let subscriptions = vec![
            cx.observe(&servers, |_, _, cx| cx.notify()),
            cx.observe(&found, |_, _, cx| cx.notify()),
            cx.observe(&search, |_, _, cx| cx.notify()),
            cx.subscribe_in(&form.command, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.command_changed(window, cx);
                }
            }),
        ];
        Self {
            view: View::Form,
            servers,
            form,
            choices: None,
            search,
            ways: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            _subscriptions: subscriptions,
        }
    }

    fn title(&self) -> SharedString {
        match (self.view, &self.form.original) {
            (View::Ways, _) => "Add MCP".into(),
            (View::Form, None) => "Add manually".into(),
            (View::Form, Some(server)) => format!("Edit {}", server.name).into(),
            (View::Import, _) => "Import from local settings".into(),
        }
    }

    fn show_ways(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = View::Ways;
        self.ways[0].focus(window, cx);
        cx.notify();
    }

    fn show_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = View::Form;
        self.form.name.update(cx, |name, cx| name.focus(window, cx));
        cx.notify();
    }

    /// Looks in the agents' files for what could come in.
    fn show_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = View::Import;
        self.choices = None;
        self.search.update(cx, |search, cx| {
            search.set_value("", window, cx);
            search.focus(window, cx);
        });
        cx.notify();
        let found = crate::mcp::candidates(repos(), cx);
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.choices = Some(mcp_import::choices(found));
                cx.notify();
            });
        })
        .detach();
    }

    /// A command line pasted as the command fills in its arguments too, and a URL goes where URLs do.
    fn command_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = &mut self.form;
        let now = form.command.read(cx).value().to_string();
        let was_pasted = now.chars().count() > form.typed.chars().count() + 1;
        form.typed = now;
        if !was_pasted {
            return;
        }
        match pasted(&form.typed) {
            Some(Pasted::Url(url)) => {
                form.typed.clear();
                form.command.update(cx, |command, cx| command.set_value("", window, cx));
                form.remote = true;
                form.url.update(cx, |input, cx| {
                    input.set_value(url, window, cx);
                    input.focus(window, cx);
                });
            }
            Some(Pasted::Line { command, args }) => {
                form.typed.clone_from(&command);
                form.command.update(cx, |input, cx| input.set_value(command, window, cx));
                form.args.update(cx, |input, cx| input.set_value(args, window, cx));
            }
            None => {}
        }
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (server, values) = self.form.server(cx);
        if let Err(err) = store::validate(&server, self.servers.read(cx).get()) {
            toast(Notification::error(err), cx);
            return;
        }
        let said = if self.form.original.is_some() { "Saved" } else { "Added" };
        toast(Notification::success(format!("{said} {}", server.name)), cx);
        crate::mcp::save(server, values, cx);
        window.close_dialog(cx);
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = &self.form.original else { return };
        crate::mcp::delete(&server.id, cx);
        toast(Notification::success(format!("Deleted {}", server.name)), cx);
        window.close_dialog(cx);
    }

    fn toggle_choice(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(choice) = self.choices.as_mut().and_then(|choices| choices.get_mut(index))
            && !choice.candidate.listed
        {
            choice.chosen = !choice.chosen;
            cx.notify();
        }
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choices) = self.choices.take() else { return };
        let (chosen, shown) = mcp_import::chosen(&choices);
        crate::mcp::import_chosen(&chosen, &shown, &repos(), cx);
        let said = if chosen.len() == 1 { "1 server".to_owned() } else { format!("{} servers", chosen.len()) };
        toast(Notification::success(format!("Imported {said}")), cx);
        window.close_dialog(cx);
    }

    /// A way to add a server: a row that opens it.
    fn way(
        &self,
        index: usize,
        mark: IconName,
        (title, line): (&'static str, String),
        go: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        h_flex()
            .id(("mcp-way", index))
            .role(gpui::Role::Button)
            .aria_label(title)
            .aria_description(SharedString::from(line.clone()))
            .track_focus(&self.ways[index])
            .gap_3()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.opacity(0.35))
            .cursor_pointer()
            .hover(|style| style.bg(theme.secondary))
            .focus(|style| style.border_color(theme.ring))
            .active(|style| style.bg(theme.secondary_active))
            .on_click(cx.listener(move |this, _, window, cx| go(this, window, cx)))
            .child(icon(mark, IconSize::Lg).text_color(theme.muted_foreground))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(div().text(Text::Xs, cx).text_color(theme.muted_foreground).child(SharedString::from(line))),
            )
            .child(icon(IconName::ChevronRight, IconSize::Sm).text_color(theme.muted_foreground))
            .into_any_element()
    }

    fn render_ways(&self, cx: &mut Context<Self>) -> AnyElement {
        let new = crate::mcp::found_new(self.servers.read(cx).get());
        let from = match new {
            0 => "Claude Code and Codex".to_owned(),
            new => format!("Claude Code and Codex · {new} new"),
        };
        v_flex()
            .gap_2()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let to = match event.keystroke.key.as_str() {
                    "up" => 0,
                    "down" => 1,
                    _ => return,
                };
                this.ways[to].focus(window, cx);
                cx.stop_propagation();
            }))
            .child(self.way(
                0,
                IconName::Pencil,
                ("Add manually", "A command or a URL".to_owned()),
                Self::show_form,
                cx,
            ))
            .child(self.way(1, IconName::Download, ("Import from local settings", from), Self::show_import, cx))
            .into_any_element()
    }

    fn render_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let form = &self.form;
        let remote = form.remote;
        let kind = |to: bool, text: &'static str, id: &'static str| {
            Button::new(id).label(text).small().outline().selected(remote == to).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.form.remote = to;
                    let input = if to { &this.form.url } else { &this.form.command };
                    input.update(cx, |input, cx| input.focus(window, cx));
                    cx.notify();
                },
            ))
        };
        let kinds =
            h_flex().gap_1().child(kind(false, "Command", "mcp-kind-command")).child(kind(true, "URL", "mcp-kind-url"));
        // The choice names the field under it.
        let reached = v_flex().gap_2().child(kinds).child(if remote {
            Input::new(&form.url).aria_label("Server URL")
        } else {
            Input::new(&form.command).aria_label("Program")
        });
        let more = Button::new("mcp-more")
            .label("More options")
            .icon(icon(if form.more { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm))
            .small()
            .ghost()
            .on_click(cx.listener(|this, _, _, cx| {
                this.form.more = !this.form.more;
                cx.notify();
            }));
        let share = Switch::new("share-server").label("Share between threads").checked(form.shared).on_click(
            cx.listener(|this, on: &bool, _, cx| {
                this.form.shared = *on;
                cx.notify();
            }),
        );
        v_flex()
            .gap_4()
            .child(labeled("Name", Input::new(&form.name).aria_label("Name")))
            .child(reached)
            .when(!remote, |this| this.child(labeled("Arguments", Input::new(&form.args).aria_label("Arguments"))))
            .child(self.render_values(cx))
            .child(h_flex().child(more))
            .when(form.more, |this| {
                this.when(!remote, |this| {
                    this.child(labeled("Start folder", Input::new(&form.folder).aria_label("Start folder")))
                })
                .child(h_flex().child(share))
            })
            .into_any_element()
    }

    /// The environment variables, or the headers.
    fn render_values(&self, cx: &mut Context<Self>) -> AnyElement {
        let (title, add, named) = if self.form.remote {
            ("Headers", "Header", "Header name")
        } else {
            ("Environment variables", "Variable", "Variable name")
        };
        let rows = self.form.values().iter().enumerate().map(|(index, row)| {
            h_flex()
                .gap_2()
                .child(div().w(px(200.)).flex_none().child(Input::new(&row.name).aria_label(named)))
                .child(div().flex_1().child(Input::new(&row.value).aria_label("Value")))
                .child(
                    Button::new(("remove-value", index))
                        .icon(icon(IconName::X, IconSize::Sm))
                        .ghost()
                        .small()
                        .tooltip("Remove")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let values = this.form.values_mut();
                            if index < values.len() {
                                values.remove(index);
                            }
                            cx.notify();
                        })),
                )
        });
        v_flex()
            .gap_2()
            .child(h_flex().child(div().flex_1().font_weight(FontWeight::MEDIUM).child(title)).child(
                Button::new("add-value").icon(icon(IconName::Plus, IconSize::Sm)).label(add).ghost().small().on_click(
                    cx.listener(|this, _, window, cx| {
                        let row = ValueRow::new(String::new(), false, window, cx);
                        row.name.update(cx, |name, cx| name.focus(window, cx));
                        this.form.values_mut().push(row);
                        cx.notify();
                    }),
                ),
            ))
            .children(rows)
            .into_any_element()
    }

    fn render_import(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let query = self.search.read(cx).value().to_string();
        let said = |text: &'static str| {
            vec![div().px_3().py_2p5().text_color(theme.muted_foreground).child(text).into_any_element()]
        };
        let rows = match &self.choices {
            // Still looking.
            None => Vec::new(),
            Some(choices) if choices.is_empty() => said("No MCP servers in Claude Code or Codex"),
            Some(choices) => {
                let rows = mcp_import::rows(choices, &query, Self::toggle_choice, cx);
                if rows.is_empty() { said("No servers match") } else { rows }
            }
        };
        v_flex()
            .gap_3()
            .child(
                Input::new(&self.search)
                    .aria_label("Search servers")
                    .prefix(icon(IconName::Search, IconSize::Sm).text_color(theme.muted_foreground)),
            )
            .child(div().h(px(LIST)).rounded(theme.radius_lg).border_1().border_color(theme.border).child(
                v_flex().size_full().overflow_y_scrollbar().children(
                    rows.into_iter().map(|row| div().border_b_1().border_color(theme.border.opacity(0.5)).child(row)),
                ),
            ))
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editing = self.form.original.is_some();
        let choices = self.choices.as_deref().unwrap_or_default();
        // Found some, and every one is in Agent Hub already: nothing to import.
        let all_in = self.view == View::Import && !choices.is_empty() && !mcp_import::any_new(choices);
        let primary = match self.view {
            View::Ways => return None,
            View::Form => Some(
                Button::new("save-server")
                    .label(if editing { "Save" } else { "Add" })
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            ),
            View::Import if all_in => None,
            View::Import => {
                let count = choices.iter().filter(|choice| choice.chosen).count();
                Some(
                    Button::new("import-chosen")
                        .label(if count > 0 { format!("Import {count}") } else { "Import".to_owned() })
                        .disabled(count == 0)
                        .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
                )
            }
        };
        let lead = if editing {
            Button::new("delete-server")
                .icon(icon(IconName::Trash, IconSize::Sm))
                .label("Delete")
                .danger()
                .ghost()
                .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx)))
        } else {
            Button::new("mcp-back")
                .icon(icon(IconName::ArrowLeft, IconSize::Sm))
                .label("Back")
                .ghost()
                .on_click(cx.listener(|this, _, window, cx| this.show_ways(window, cx)))
        };
        let note = div()
            .flex_1()
            .min_w_0()
            .text(Text::Xs, cx)
            .text_color(cx.theme().muted_foreground)
            .when(all_in, |this| this.child("Everything here is already in Agent Hub"));
        Some(
            h_flex()
                .gap_2()
                .child(lead.small())
                .child(note)
                .child(
                    Button::new("cancel-server")
                        .label(if all_in { "Close" } else { "Cancel" })
                        .small()
                        .outline()
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .children(primary.map(|button| button.small().primary()))
                .into_any_element(),
        )
    }
}

/// A field under its label.
fn labeled(label: &'static str, input: Input) -> AnyElement {
    v_flex().gap_2().child(div().font_weight(FontWeight::MEDIUM).child(label)).child(input).into_any_element()
}

impl Render for McpDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.view {
            View::Ways => self.render_ways(cx),
            View::Form => {
                // What the title and the buttons leave of the window.
                let room = (window.viewport_size().height - px(260.)).min(px(600.));
                v_flex()
                    .max_h(room)
                    .overflow_y_scrollbar()
                    // The fields' focus rings are drawn outside them.
                    .child(div().p_0p5().child(self.render_form(cx)))
                    .into_any_element()
            }
            View::Import => self.render_import(cx),
        };
        v_flex().gap_4().text(Text::Sm, cx).child(body).children(self.footer(cx))
    }
}

fn is_url(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://")
}

/// What was pasted as a command, when it's more than a program.
#[derive(Debug, PartialEq, Eq)]
enum Pasted {
    Url(String),
    Line { command: String, args: String },
}

fn pasted(text: &str) -> Option<Pasted> {
    let text = text.trim();
    if is_url(text) {
        return Some(Pasted::Url(text.to_owned()));
    }
    let words = split_words(text);
    let (command, args) = words.split_first().filter(|(_, args)| !args.is_empty())?;
    Some(Pasted::Line { command: join_words(std::slice::from_ref(command)), args: join_words(args) })
}

/// The program `command` with `args`, as typed: split on spaces, quotes kept together. Words after the program in
/// `command` are arguments too.
fn program(command: &str, args: &str, env: Vec<String>, folder: &str) -> Transport {
    let mut words = split_words(command).into_iter();
    Transport::Stdio {
        command: words.next().unwrap_or_default(),
        args: words.chain(split_words(args)).collect(),
        env,
        cwd: Some(folder).filter(|folder| !folder.is_empty()).map(PathBuf::from),
    }
}

fn remote(url: &str, headers: Vec<String>, original: Option<&McpServer>) -> Transport {
    // The kind it had, unless it's another server now.
    let kind = match original.map(|server| &server.transport) {
        Some(Transport::Remote { kind, url: before, .. }) if before == url => *kind,
        _ => RemoteKind::of_url(url),
    };
    Transport::Remote { kind, url: url.to_owned(), headers }
}

/// `text` split on whitespace, with quoted parts kept whole.
fn split_words(text: &str) -> Vec<String> {
    let (mut words, mut word, mut quote, mut started) = (Vec::new(), String::new(), None, false);
    for c in text.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (_, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// `words` as one line [`split_words`] reads back: one with a space or a quote is quoted.
fn join_words(words: &[String]) -> String {
    words
        .iter()
        .map(|word| {
            if word.is_empty() || word.contains(char::is_whitespace) || word.contains(['"', '\'']) {
                let quote = if word.contains('"') { '\'' } else { '"' };
                format!("{quote}{word}{quote}")
            } else {
                word.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_makes_a_server() {
        let made = Transport::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "docs mcp".into()],
            env: vec!["TOKEN".into()],
            cwd: Some("/work".into()),
        };
        assert_eq!(program("npx", "-y \"docs mcp\"", vec!["TOKEN".into()], "/work"), made);
        // The whole line typed as the command is the same server.
        assert_eq!(program("npx -y \"docs mcp\"", "", vec!["TOKEN".into()], "/work"), made);
        assert_eq!(
            remote("https://docs.example.com/sse", vec!["Authorization".into()], None),
            Transport::Remote {
                kind: RemoteKind::Sse,
                url: "https://docs.example.com/sse".into(),
                headers: vec!["Authorization".into()],
            }
        );
    }

    #[test]
    fn a_pasted_command_line_is_taken_apart() {
        let line = |command: &str, args: &str| Some(Pasted::Line { command: command.into(), args: args.into() });
        assert_eq!(pasted("npx -y \"docs mcp\" --root=/work\n"), line("npx", "-y \"docs mcp\" --root=/work"));
        assert_eq!(pasted("\"/opt/My tools/mcp\" serve"), line("\"/opt/My tools/mcp\"", "serve"));
        assert_eq!(pasted(" https://docs.example.com/mcp "), Some(Pasted::Url("https://docs.example.com/mcp".into())));
        assert_eq!(pasted("/usr/bin/docs-mcp"), None);
        assert_eq!(pasted(" "), None);
    }

    #[test]
    fn a_changed_server_reads_back_as_it_was() {
        let words: Vec<String> = ["npx", "-y", "docs mcp", "say \"hi\"", ""].map(String::from).to_vec();
        assert_eq!(split_words(&join_words(&words)), words);
        // A remote server keeps how it's spoken to while its URL stays.
        let server = McpServer {
            id: "m1".into(),
            name: "docs".into(),
            transport: Transport::Remote {
                kind: RemoteKind::Sse,
                url: "https://docs.example.com/mcp".into(),
                headers: Vec::new(),
            },
            enabled: true,
            shared: false,
            created: 0,
            imported_from: None,
        };
        let same = remote("https://docs.example.com/mcp", Vec::new(), Some(&server));
        assert!(matches!(same, Transport::Remote { kind: RemoteKind::Sse, .. }));
        let moved = remote("https://other.example.com/mcp", Vec::new(), Some(&server));
        assert!(matches!(moved, Transport::Remote { kind: RemoteKind::Http, .. }));
    }
}
