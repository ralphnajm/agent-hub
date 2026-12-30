//! A page of settings: the app's, a repo's and a bot's. One column, whose title, headings, rows and
//! fields start and end at the same two edges, with the name of a setting on the left and its control
//! on the right.

use std::path::Path;

use gpui::{
    AnyElement, App, ClipboardItem, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::ui::outcomes::{Outcome, say};
use crate::ui::sizes::{RowHeight, SizeExt as _, Text, Type, space};

/// The widest a page of settings reads.
const COLUMN: Pixels = px(720.);
/// The least room a name keeps beside its control, which goes under it instead: a field does once
/// the page is narrower than 560.
const NAME: Pixels = px(220.);
/// The most letters of a path that show.
const PATH: usize = 40;

/// The column, with the margins around it.
fn column() -> Div {
    div().w_full().max_w(COLUMN + space::XL * 2.).mx_auto().px(space::XL)
}

/// One thing of a page whose parts scroll one by one, in the column they share.
pub fn settings_line(child: impl IntoElement) -> Div {
    column().child(child)
}

/// The column of a page drawn as a whole.
pub fn settings_page(cx: &App) -> Div {
    column().flex().flex_col().pt(space::XXL).pb(space::XXXL).typeset(Type::Body, cx)
}

/// What the page is about.
pub fn settings_title(title: impl Into<SharedString>, cx: &App) -> Div {
    div().pb(space::S).typeset(Type::Title, cx).child(title.into())
}

/// The heading of a group: its mark where it has one, and at its end what adds to it.
pub fn settings_heading(
    title: impl Into<SharedString>,
    mark: Option<AnyElement>,
    action: Option<AnyElement>,
    cx: &App,
) -> Div {
    let title = title.into();
    let above = if crate::ui::settings::prefs(cx).compact() { space::L } else { space::XXL };
    div().pt(above).child(
        h_flex()
            .min_h(RowHeight::Heading.px(cx))
            .gap(space::S)
            .typeset(Type::ProseSection, cx)
            .children(mark)
            .child(
                div()
                    .id(SharedString::from(format!("settings-heading-{title}")))
                    .role(Role::Heading)
                    .aria_label(title.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(title),
            )
            .children(action),
    )
}

/// A group of rows under its heading. One with nothing in it shows only when `action` can add to it.
pub fn settings_group(
    title: impl Into<SharedString>,
    action: Option<AnyElement>,
    rows: Vec<AnyElement>,
    cx: &App,
) -> Option<AnyElement> {
    if rows.is_empty() && action.is_none() {
        return None;
    }
    Some(v_flex().child(settings_heading(title, None, action, cx)).children(rows).into_any_element())
}

/// What's worth knowing about a whole group, under its rows.
pub fn settings_note(note: impl Into<SharedString>, cx: &App) -> Div {
    div().typeset(Type::Meta, cx).text_color(cx.theme().muted_foreground).child(note.into())
}

/// A setting: its name, and its control at the page's right edge.
#[must_use]
pub struct SettingRow {
    id: SharedString,
    label: SharedString,
    mark: Option<AnyElement>,
    beside: Option<AnyElement>,
    details: Vec<AnyElement>,
    hint: Option<SharedString>,
    hint_color: Option<Hsla>,
    one_line: bool,
    controls: Vec<AnyElement>,
    below: Vec<AnyElement>,
}

impl SettingRow {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            mark: None,
            beside: None,
            details: Vec::new(),
            hint: None,
            hint_color: None,
            one_line: false,
            controls: Vec::new(),
            below: Vec::new(),
        }
    }

    /// The logo, avatar or icon it's known by, before its name.
    pub fn mark(mut self, mark: impl IntoElement) -> Self {
        self.mark = Some(mark.into_any_element());
        self
    }

    /// A small button right after its name, there only at times: nothing moves as it comes and goes.
    pub fn beside(mut self, button: Option<impl IntoElement>) -> Self {
        self.beside = button.map(IntoElement::into_any_element);
        self
    }

    /// What it is or holds, muted after its name, and the first to be cut short.
    pub fn detail(mut self, detail: impl IntoElement) -> Self {
        self.details.push(detail.into_any_element());
        self
    }

    /// A line under the name. Only for what changes what the user would choose, or how it stands.
    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into()).filter(|hint: &SharedString| !hint.is_empty());
        self
    }

    /// The color of a hint that's a warning or an error.
    pub fn hint_color(mut self, color: Hsla) -> Self {
        self.hint_color = Some(color);
        self
    }

    /// Cuts the hint short, for one that changes by itself: the row keeps its height.
    pub fn one_line(mut self) -> Self {
        self.one_line = true;
        self
    }

    /// Its control; several end at the page's edge together.
    pub fn control(mut self, control: impl IntoElement) -> Self {
        self.controls.push(control.into_any_element());
        self
    }

    /// What needs the page's whole width, under the name and control.
    pub fn below(mut self, below: impl IntoElement) -> Self {
        self.below.push(below.into_any_element());
        self
    }

    /// The row, for its click and state. Its fill reaches past its text on both sides, so that the
    /// text stays on the page's edges.
    pub fn build(self, cx: &App) -> Stateful<Div> {
        let muted = cx.theme().muted_foreground;
        let height = if self.hint.is_some() { RowHeight::SettingHint } else { RowHeight::Setting };
        let hint = self.hint.map(|hint| {
            div()
                .id(SharedString::from(format!("hint-{}", self.id)))
                .role(Role::Label)
                .aria_value(SharedString::from(format!("{} · {hint}", self.label)))
                .typeset(Type::Meta, cx)
                .text_color(self.hint_color.unwrap_or(muted))
                .when(self.one_line, gpui::Styled::truncate)
                .child(hint)
        });
        let name = h_flex()
            .gap(space::S)
            .min_w_0()
            .typeset(Type::Body, cx)
            .child(div().flex_none().max_w_full().truncate().child(self.label))
            .children(self.beside.map(|button| h_flex().flex_none().h(Text::Sm.line(cx)).child(button)))
            .when(!self.details.is_empty(), |name| {
                name.child(h_flex().flex_1().min_w_0().gap(space::S).text_color(muted).children(self.details))
            });
        let text = h_flex()
            .flex_1()
            .flex_basis(NAME)
            .min_w_0()
            .gap(space::M)
            .children(self.mark.map(|mark| div().flex_none().child(mark)))
            .child(v_flex().flex_1().min_w_0().gap(space::XS).child(name).children(hint));
        let line = h_flex()
            .flex_wrap()
            .w_full()
            .gap_x(space::L)
            .gap_y(space::S)
            .child(text)
            .when(!self.controls.is_empty(), |line| {
                line.child(h_flex().flex_none().max_w_full().gap(space::S).children(self.controls))
            });
        v_flex()
            .id(self.id)
            .flex_none()
            .mx(-space::S)
            .px(space::S)
            .py(space::S)
            .gap(space::S)
            .min_h(height.px(cx))
            .justify_center()
            .rounded(cx.theme().radius)
            .child(line)
            .children(self.below)
    }
}

/// `path` in at most `most` letters: from home where it's in it, and with its middle left out rather
/// than its last folder.
fn short_path(path: &Path, home: Option<&Path>, most: usize) -> String {
    let full = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    };
    if full.chars().count() <= most {
        return full;
    }
    let separator = std::path::MAIN_SEPARATOR;
    let Some((folders, last)) = full.rsplit_once(['/', separator]) else { return full };
    let mut start = String::new();
    for folder in folders.split_inclusive(['/', separator]) {
        if start.chars().count() + folder.chars().count() + last.chars().count() + 2 > most {
            break;
        }
        start.push_str(folder);
    }
    format!("{start}…/{last}")
}

/// Where something is, muted and short, for the end of a row. Its tooltip has all of it, and a click
/// copies that.
pub fn path_text(id: impl Into<SharedString>, path: &Path, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let full = SharedString::from(path.display().to_string());
    let (shown, copied, color) = (full.clone(), full.to_string(), theme.foreground);
    div()
        .id(id.into())
        .role(Role::Button)
        .aria_label(SharedString::from(format!("Copy {full}")))
        .tab_index(0)
        .min_w_0()
        .truncate()
        .cursor_pointer()
        .font_family(theme.mono_font_family.clone())
        .text_color(theme.muted_foreground)
        .hover(move |style| style.text_color(color))
        .focus_visible(|style| style.shadow(super::state::ring(cx)))
        .tooltip(move |window, cx| Tooltip::new(shown.clone()).build(window, cx))
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
            say(Outcome::success("Path copied"), cx);
        })
        .child(short_path(path, std::env::home_dir().as_deref(), PATH))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_path_is_cut_in_its_middle_and_keeps_its_last_folder() {
        let short = |path: &str, most| short_path(Path::new(path), Some(Path::new("/home/ada")), most);
        assert_eq!(short("/home/ada/.config/agent-hub", 44), "~/.config/agent-hub");
        assert_eq!(short("/home/ada", 44), "~");
        assert_eq!(short("/srv/work/clients/acme/site", 20), "/srv/work/…/site");
        assert_eq!(short("/home/ada/work/clients/acme/site", 20), "~/work/…/site");
        // The last folder shows whole, however long.
        assert_eq!(short("/srv/a-very-long-name-for-a-folder", 20), "…/a-very-long-name-for-a-folder");
    }
}
