//! Faces: the operator's and commit authors' GitHub pictures, or their
//! initials on a color of the theme's while they load or offline; bots' tiles
//! ([`BotAvatar`]); and the marks of who did something (the operator, an
//! agent, a bot, the app). People are round and bots are rounded squares.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, Bounds, FontWeight, Global, Hsla, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Window, canvas, div, fill, img, point, prelude::FluentBuilder as _, px, size,
};
use gpui_component::menu::PopupMenuItem;
use gpui_component::{ActiveTheme as _, h_flex};

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_profiles::{Avatar, Profile};
use ar_store::bot_avatar::{self, Look};
use ar_store::bots::{Bot, BotStore};
use ar_tasks::{Actor, Party};

/// Who the operator is in each repo and who made each commit, as the
/// profile connector resolved them (`ar_profiles::data`); kept by the
/// workspace from its live queries.
#[derive(Default)]
pub struct People {
    pub operators: HashMap<PathBuf, Profile>,
    /// By commit.
    pub authors: HashMap<String, Profile>,
    /// The people of the tickets, by id.
    pub by_id: HashMap<String, ar_tasks::people::Person>,
}

impl Global for People {}

/// The bots, deleted ones too (history keeps their faces), by id: what draws
/// them, kept by the workspace from its live query.
#[derive(Default)]
pub(super) struct Bots(HashMap<String, BotFace>);

impl Global for Bots {}

#[derive(PartialEq)]
struct BotFace {
    name: String,
    /// Its own chat.
    thread: String,
    /// Which generated look it shows.
    variant: u32,
    /// Its picture's file, when it has one that's there.
    picture: Option<PathBuf>,
}

/// Follows the bots' avatars as `all` has them; every window repaints when one changed.
pub fn follow_bots(all: &[Bot], store: &BotStore, cx: &mut App) {
    let faces: HashMap<String, BotFace> = all
        .iter()
        .map(|bot| {
            let face = BotFace {
                name: bot.name.clone(),
                thread: bot.thread.clone(),
                variant: bot_avatar::variant(bot.avatar.as_ref()),
                picture: store.avatar_file(bot),
            };
            (bot.id.clone(), face)
        })
        .collect();
    if cx.try_global::<Bots>().is_none_or(|bots| bots.0 != faces) {
        cx.set_global(Bots(faces));
        cx.refresh_windows();
    }
}

/// The name of the bot `id`, its id when no bot has it.
pub fn bot_name(id: &str, cx: &App) -> String {
    let face = cx.try_global::<Bots>().and_then(|bots| bots.0.get(id));
    face.map_or_else(|| id.to_owned(), |face| face.name.clone())
}

/// The bot whose own chat `thread` is.
pub fn bot_of_chat(thread: &str, cx: &App) -> Option<String> {
    let bots = cx.try_global::<Bots>()?;
    bots.0.iter().find(|(_, face)| face.thread == thread).map(|(id, _)| id.clone())
}

/// The corners of a bot's tile of side `size`.
pub fn tile_radius(size: Pixels) -> Pixels {
    size * 0.25
}

/// No bot's tile is smaller than this: its pattern wouldn't read.
const SMALLEST_TILE: f32 = 16.;

/// A bot's avatar: its picture, or its generated tile. An id no bot has draws
/// its own look.
#[derive(IntoElement)]
pub struct BotAvatar {
    id: String,
    size: Pixels,
}

impl BotAvatar {
    pub fn new(id: impl Into<String>, size: Pixels) -> Self {
        Self { id: id.into(), size: size.max(px(SMALLEST_TILE)) }
    }
}

impl RenderOnce for BotAvatar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let face = cx.try_global::<Bots>().and_then(|bots| bots.0.get(&self.id));
        let look = bot_avatar::look(&self.id, face.map_or(0, |face| face.variant));
        tile(look, face.and_then(|face| face.picture.clone()), self.size, cx)
    }
}

/// The tile of side `side` showing `look`, or `picture` over it when there is one.
pub fn tile(look: Look, picture: Option<PathBuf>, side: Pixels, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let colors = [theme.blue, theme.green, theme.yellow, theme.magenta, theme.cyan, theme.red];
    let (color, cells) = (colors[look.color as usize % colors.len()], theme.background);
    let generated = move || pattern(look, side, color, cells);
    match picture {
        Some(path) => img(path)
            .size(side)
            .flex_none()
            .rounded(tile_radius(side))
            .object_fit(ObjectFit::Cover)
            .with_loading(generated)
            .with_fallback(generated)
            .into_any_element(),
        None => generated(),
    }
}

/// A generated tile, painted in whole device pixels so its edges are sharp.
fn pattern(look: Look, side: Pixels, color: Hsla, cells: Hsla) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let scale = window.scale_factor();
            let snap = |at: Pixels| px((f32::from(at) * scale).round() / scale);
            let origin = point(snap(bounds.origin.x), snap(bounds.origin.y));
            // Sizes of the interface at any scale are far inside u32.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let device = (f32::from(side) * scale).round() as u32;
            let cell = bot_avatar::cell_size(device);
            let margin = (device - 3 * cell) / 2;
            #[allow(clippy::cast_precision_loss)]
            let at = |pixels: u32| px(pixels as f32 / scale);
            let tile = Bounds::new(origin, size(at(device), at(device)));
            window.paint_quad(fill(tile, color).corner_radii(tile_radius(at(device))));
            for (row, filled) in (0..).zip(look.cells) {
                for (column, _) in (0..).zip(filled).filter(|(_, filled)| *filled) {
                    let corner = point(origin.x + at(margin + column * cell), origin.y + at(margin + row * cell));
                    window.paint_quad(fill(Bounds::new(corner, size(at(cell), at(cell))), cells));
                }
            }
        },
    )
    .size(side)
    .flex_none()
    .into_any_element()
}

/// The face of a person or bot at `size`: your avatar in `repo`, another
/// person's, or a bot's tile. Every surface draws a party with this.
pub fn party_avatar(party: &Party, repo: Option<&Path>, size: IconSize, cx: &App) -> AnyElement {
    match party {
        Party::Bot { id } => BotAvatar::new(id.clone(), size.px()).into_any_element(),
        Party::Person { .. } if party.is_operator() => avatar(operator(repo, cx).as_ref(), size, cx),
        Party::Person { id } => match cx.try_global::<People>().and_then(|people| people.by_id.get(id)) {
            Some(person) => person_face(person, size, cx),
            None => avatar(None, size, cx),
        },
    }
}

/// The operator in `repo`, or in any repo when it isn't known there yet.
pub fn operator(repo: Option<&Path>, cx: &App) -> Option<Profile> {
    let people = cx.try_global::<People>()?;
    repo.and_then(|repo| people.operators.get(repo)).or_else(|| people.operators.values().next()).cloned()
}

/// Who made commit `sha`, once resolved.
pub fn author(sha: &str, cx: &App) -> Option<Profile> {
    cx.try_global::<People>()?.authors.get(sha).cloned()
}

/// Asks the profile connector who the operator is in `repo` (again now, when `refresh`).
pub fn ask_operator(repo: &Path, refresh: bool, cx: &mut App) {
    let ask = ar_profiles::data::Ask::Operator { refresh };
    crate::data::apply(
        ar_data::Actor::App,
        ar_profiles::data::ProfileAction::Ask { repo: repo.to_path_buf(), ask },
        cx,
    );
}

/// A person's face at `size`: their picture, or their initials on a color of
/// the theme's (a person icon when there's no profile).
pub fn avatar(profile: Option<&Profile>, size: IconSize, cx: &App) -> AnyElement {
    face(profile.map(|profile| &profile.avatar), size, cx)
}

/// The face of a commit's author: their picture or initials once resolved,
/// else their initials from the name git has. Only a commit with no author
/// name at all shows the person icon.
pub fn commit_face(profile: Option<&Profile>, name: &str, email: &str, size: IconSize, cx: &App) -> AnyElement {
    match profile {
        Some(profile) => avatar(Some(profile), size, cx),
        None if name.trim().is_empty() => avatar(None, size, cx),
        None => face(Some(&ar_profiles::initials(name, Some(email).filter(|email| !email.is_empty()))), size, cx),
    }
}

fn face(avatar: Option<&Avatar>, size: IconSize, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let diameter = size.px();
    let (text, color_index) = match avatar {
        Some(Avatar::Image(path)) => {
            return img(path.clone()).size(diameter).rounded_full().flex_none().into_any_element();
        }
        Some(Avatar::Initials { text, color_index }) => (text.clone(), usize::from(*color_index)),
        None => (String::new(), 0),
    };
    let palette = [
        theme.chart_1,
        theme.chart_2,
        theme.chart_3,
        theme.chart_4,
        theme.chart_5,
        theme.blue,
        theme.cyan,
        theme.green,
        theme.magenta,
        theme.red,
        theme.yellow,
        theme.primary,
    ];
    let (background, foreground) = if text.is_empty() {
        (theme.sidebar_accent, theme.sidebar_accent_foreground)
    } else {
        (palette[color_index % palette.len()], theme.background)
    };
    // Two letters fit a face of 20px and up; a smaller one shows the first.
    let text = if matches!(size, IconSize::Sm | IconSize::Md) { text.chars().take(1).collect() } else { text };
    div()
        .size(diameter)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(background)
        .text_color(foreground)
        .text(Text::Xs, cx)
        .font_weight(FontWeight::SEMIBOLD)
        .map(|avatar| {
            if text.is_empty() {
                avatar.child(icon(IconName::CircleUser, size))
            } else {
                avatar.child(SharedString::from(text))
            }
        })
        .into_any_element()
}

/// A person of the app (not the operator, whose face is their profile's): their picture when
/// they have one, else their initials, never a blank. One their host has deactivated is
/// muted, and says so on hover.
pub fn person_face(person: &ar_tasks::people::Person, size: IconSize, cx: &App) -> AnyElement {
    let picture = person.picture().filter(|path| path.is_file()).map(Path::to_path_buf);
    let profile = ar_profiles::person_profile(&person.name, person.email.as_deref(), picture);
    let face = avatar(Some(&profile), size, cx);
    if person.active {
        return face;
    }
    div()
        .id(SharedString::from(format!("person-face-{}", person.id)))
        .flex_none()
        .opacity(0.45)
        .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Deactivated").build(window, cx))
        .child(face)
        .into_any_element()
}

/// A menu entry that picks `party`, named `name`: their face, then the name.
pub fn party_menu_item(party: Party, name: String, repo: Option<PathBuf>) -> PopupMenuItem {
    let label = name.clone();
    PopupMenuItem::element(move |_, cx| {
        h_flex()
            .gap_2()
            .child(party_avatar(&party, repo.as_deref(), IconSize::Md, cx))
            .child(SharedString::from(name.clone()))
    })
    .accessibility_label(label)
}

/// Who did something, as a mark at `size`: a person's or bot's face, or the
/// icon of an agent or the app.
pub fn actor_mark(actor: &Actor, repo: Option<&Path>, size: IconSize, cx: &App) -> AnyElement {
    let theme = cx.theme();
    match actor {
        Actor::Operator => party_avatar(&Party::operator(), repo, size, cx),
        Actor::Bot { id } => party_avatar(&Party::Bot { id: id.clone() }, repo, size, cx),
        Actor::Person { id } => party_avatar(&Party::Person { id: id.clone() }, repo, size, cx),
        Actor::Agent { .. } => icon(IconName::Sparkles, size).text_color(theme.muted_foreground).into_any_element(),
        Actor::App => icon(IconName::CircleDot, size).text_color(theme.muted_foreground).into_any_element(),
        Actor::Host { host } => {
            super::assets::host_icon(*host).size(size.px()).text_color(theme.muted_foreground).into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bots_tile_has_corners_no_person_has() {
        for side in [16., 20., 24., 40.] {
            // A person's face is a circle: its corners are half its side.
            assert_eq!(tile_radius(px(side)), px(side / 4.));
            assert!(tile_radius(px(side)) < px(side / 2.));
        }
        assert_eq!(BotAvatar::new("hubie", IconSize::Sm.px()).size, px(SMALLEST_TILE));
    }
}
