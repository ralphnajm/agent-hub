//! Who someone is on screen: one way to a name ([`name`]) and one to a face
//! ([`face`]), for whoever a ticket or pull request names and for the author
//! of a commit, known by their address, so a person is the same everywhere. A
//! face is a person's picture, or their initials on a color of the theme's
//! while it loads or without one; or a bot's tile ([`BotAvatar`]). Also the
//! marks of who did something (the operator, an agent, a bot, the app).
//! People are round and bots are rounded squares.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, FontWeight, Global, Hsla, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Window, canvas, div, fill, img, point, prelude::FluentBuilder as _, px, size,
};
use gpui_component::menu::PopupMenuItem;
use gpui_component::{ActiveTheme as _, h_flex};

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_profiles::{Avatar, CommitAuthor, Profile, UNKNOWN};
use ar_store::bot_avatar::{self, Look};
use ar_store::bots::{Bot, BotStore};
use ar_tasks::model::OPERATOR;
use ar_tasks::people::{Former, Person, address};
use ar_tasks::{Actor, GitAuthor, Party};

/// What the operator is called, wherever a person is named.
pub const YOU: &str = "You";

/// Someone to name or draw.
#[derive(Debug, Clone, Copy)]
pub enum Who<'a> {
    /// Someone a ticket or pull request names.
    Party(&'a Party),
    /// The author of a commit, as Git has them.
    Commit { name: &'a str, email: &'a str },
}

impl<'a> From<&'a Party> for Who<'a> {
    fn from(party: &'a Party) -> Self {
        Self::Party(party)
    }
}

impl<'a> Who<'a> {
    pub fn commit(name: &'a str, email: &'a str) -> Self {
        Self::Commit { name, email }
    }
}

/// The people the app knows: who the operator is in each repo and who makes
/// commits, as the profile connector resolved them
/// (`ar_profiles::data`), and the people of the tickets. Kept by the workspace
/// from its live queries.
#[derive(Default)]
pub struct People {
    operators: HashMap<PathBuf, Profile>,
    /// Who makes commits, by address.
    authors: HashMap<String, GitAuthor>,
    /// When the author with an address was last asked for in a repo, whether or not there was an answer.
    asked: HashMap<(PathBuf, String), Instant>,
    /// The people of the tickets, by id.
    by_id: HashMap<String, Person>,
    /// Who has gone by an id that isn't theirs any more, which a comment may still mention.
    former: Former,
    /// Whose id each address is.
    by_address: HashMap<String, String>,
}

impl Global for People {}

/// How long an author who couldn't be looked up, such as offline, isn't asked for again.
const ASK_AGAIN: Duration = Duration::from_hours(1);

/// What a person's face shows.
#[derive(Debug, PartialEq)]
struct Portrait {
    picture: Option<PathBuf>,
    /// Their initials and the color behind them; none for nobody known.
    initials: Option<Avatar>,
    /// Whether their host has deactivated them.
    deactivated: bool,
}

impl People {
    pub fn set_operator(&mut self, repo: &Path, profile: Profile) {
        self.operators.insert(repo.to_path_buf(), profile);
        self.index();
    }

    /// Takes everyone known to make commits.
    pub fn set_authors(&mut self, authors: &[GitAuthor]) {
        self.authors = authors.iter().map(|author| (author.email.clone(), author.clone())).collect();
    }

    /// Those of `commits` of `repo` to ask about: one for each author who's due to be looked up at
    /// `now` (Unix seconds) and wasn't just asked for.
    fn due(&mut self, repo: &Path, commits: impl IntoIterator<Item = CommitAuthor>, now: i64) -> Vec<CommitAuthor> {
        let mut due = ar_profiles::one_each(commits);
        due.retain(|commit| {
            let Some(email) = address(&commit.email) else { return false };
            if self.authors.get(&email).is_some_and(|author| !author.is_due(now)) {
                return false;
            }
            let asked = self.asked.entry((repo.to_path_buf(), email));
            match asked {
                Entry::Occupied(at) if at.get().elapsed() < ASK_AGAIN => false,
                asked => {
                    asked.insert_entry(Instant::now());
                    true
                }
            }
        });
        due
    }

    pub fn set_people(&mut self, people: &[Person]) {
        self.former = Former::of(people);
        self.by_id = people.iter().map(|person| (person.id.clone(), person.clone())).collect();
        self.index();
    }

    /// The operator as their Git config in `repo` names them.
    pub fn operator_in(&self, repo: &Path) -> Option<&Profile> {
        self.operators.get(repo)
    }

    /// Finds whose each address is. One two people have is the operator's, else that of
    /// whoever is still active, so it doesn't change from one start to the next.
    fn index(&mut self) {
        let mut people: Vec<&Person> = self.by_id.values().collect();
        people.sort_by_key(|person| (person.is_operator(), person.active, std::cmp::Reverse(&person.id)));
        let theirs = people
            .into_iter()
            .flat_map(|person| person.emails.iter().map(|email| (email.as_str(), person.id.as_str())));
        let mine = self.operators.values().filter_map(|profile| Some((profile.email.as_deref()?, OPERATOR)));
        // The last of an address stays.
        self.by_address = theirs.chain(mine).filter_map(|(email, id)| Some((address(email)?, id.to_owned()))).collect();
    }

    /// The operator: the same wherever they're shown, so one repo's profile stands for all,
    /// one with a picture before others.
    fn operator(&self) -> Option<&Profile> {
        let worse = |profile: &Profile| (!matches!(profile.avatar, Avatar::Image(_)), profile.name == UNKNOWN);
        self.operators.iter().min_by_key(|(repo, profile)| (worse(profile), *repo)).map(|(_, profile)| profile)
    }

    /// The id of the person who makes commits with `email`, when it's known whose it is.
    fn person_of_commit(&self, email: &str) -> Option<&str> {
        self.by_address.get(&address(email)?).map(String::as_str)
    }

    /// The person `who` is; none for a bot and for a commit's author nobody knows.
    fn person<'a>(&'a self, who: Who<'a>) -> Option<&'a str> {
        match who {
            Who::Party(Party::Person { id }) => Some(self.former.current(id)),
            Who::Party(Party::Bot { .. }) => None,
            Who::Commit { email, .. } => self.person_of_commit(email),
        }
    }

    fn name(&self, who: Who<'_>) -> String {
        match (self.person(who), who) {
            (Some(id), _) => person_name(id, self.by_id.get(id)),
            (None, Who::Party(Party::Bot { id } | Party::Person { id })) => id.clone(),
            (None, Who::Commit { name, .. }) => name.to_owned(),
        }
    }

    /// The operator's name, where `who` is them.
    fn full_name(&self, who: Who<'_>) -> Option<&str> {
        let operator = self.person(who).is_some_and(|id| id == OPERATOR);
        let name = self.operator().map(|profile| profile.name.as_str()).filter(|_| operator)?;
        (!name.is_empty() && name != UNKNOWN).then_some(name)
    }

    fn portrait(&self, who: Who<'_>) -> Portrait {
        let of_address = |email: &str| self.authors.get(&address(email)?)?.picture.clone();
        let Some(id) = self.person(who) else {
            // Nobody known: as Git has them, a person icon where it has no name.
            let Who::Commit { name, email } = who else {
                return Portrait { picture: None, initials: None, deactivated: false };
            };
            let key = address(email).unwrap_or_else(|| name.to_owned());
            let initials = (!name.trim().is_empty()).then(|| ar_profiles::initials(name, &key));
            return Portrait { picture: of_address(email), initials, deactivated: false };
        };
        // The color goes by who they are, so it's the same whatever they're known by.
        if id == OPERATOR {
            let operator = self.operator();
            let picture = operator.and_then(|profile| match &profile.avatar {
                Avatar::Image(path) => Some(path.clone()),
                Avatar::Initials { .. } => None,
            });
            // The picture of their accounts, where GitHub's own sign-in here gave none.
            let picture = picture.or_else(|| self.by_id.get(id)?.picture().map(Path::to_path_buf));
            let initials = operator.map(|profile| ar_profiles::initials(&profile.name, id));
            return Portrait { picture, initials, deactivated: false };
        }
        let Some(person) = self.by_id.get(id) else {
            return Portrait { picture: None, initials: None, deactivated: false };
        };
        let picture = person
            .picture()
            .map(Path::to_path_buf)
            .or_else(|| person.emails.iter().find_map(|email| of_address(email)));
        Portrait { picture, initials: Some(ar_profiles::initials(&person.name, id)), deactivated: !person.active }
    }
}

/// What the person `id` is called: "You" for the operator.
pub fn person_name(id: &str, person: Option<&Person>) -> String {
    match person {
        _ if id == OPERATOR => YOU.to_owned(),
        Some(person) => person.name.clone(),
        None => id.to_owned(),
    }
}

/// What `who` is called, everywhere: "You" for the operator, also on their commits; a
/// person's or bot's name; for a commit's author nobody knows, the name Git has.
pub fn name<'a>(who: impl Into<Who<'a>>, cx: &App) -> String {
    let who = who.into();
    if let Who::Party(Party::Bot { id }) = who {
        return bot_name(id, cx);
    }
    cx.try_global::<People>().map_or_else(|| People::default().name(who), |people| people.name(who))
}

/// The same with the operator's own name after it, for a hover card or a tooltip.
pub fn name_in_full<'a>(who: impl Into<Who<'a>>, cx: &App) -> String {
    let who = who.into();
    let name = name(who, cx);
    match cx.try_global::<People>().and_then(|people| people.full_name(who)) {
        Some(full) => format!("{name} ({full})"),
        None => name,
    }
}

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

/// The operator's name as Git has it in `repo`, for what's written for others to read.
pub fn git_name(repo: &Path, cx: &App) -> Option<String> {
    let people = cx.try_global::<People>()?;
    let profile = people.operator_in(repo).or_else(|| people.operator())?;
    Some(profile.name.clone()).filter(|name| !name.is_empty())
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

/// Asks the profile connector who made `commits` of `repo`, the newest first, for their GitHub
/// pictures: once for each author nothing is known of yet, whatever is on screen. The workspace
/// follows the answers; initials until then.
pub fn look_up_authors(repo: &Path, commits: impl IntoIterator<Item = CommitAuthor>, cx: &mut App) {
    let authors = cx.default_global::<People>().due(repo, commits, crate::clock::now());
    if !authors.is_empty() {
        let ask = ar_profiles::data::Ask::Authors { authors };
        let action = ar_profiles::data::ProfileAction::Ask { repo: repo.to_path_buf(), ask };
        crate::data::apply(ar_data::Actor::App, action, cx);
    }
}

/// All that's known of the person `who` is; none for a bot and for a commit's author nobody knows.
pub fn known<'a>(who: Who<'a>, cx: &'a App) -> Option<&'a Person> {
    let people = cx.try_global::<People>()?;
    people.by_id.get(people.person(who)?)
}

/// The face of `who` at `size`: a bot's tile, or a person's picture, else their initials, else
/// a person icon. Every surface draws people and bots with this. One their host has
/// deactivated is muted, and says so on hover.
pub fn face<'a>(who: impl Into<Who<'a>>, size: IconSize, cx: &App) -> AnyElement {
    let who = who.into();
    let face = face_on_card(who, size, cx);
    let Some(id) = known(who, cx).filter(|person| !person.active && !person.is_operator()).map(|person| &person.id)
    else {
        return face;
    };
    div()
        .id(SharedString::from(format!("person-face-{id}")))
        .flex_none()
        .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Deactivated").build(window, cx))
        .child(face)
        .into_any_element()
}

/// [`face`] without anything of its own on hover, where their card says it all.
pub fn face_on_card<'a>(who: impl Into<Who<'a>>, size: IconSize, cx: &App) -> AnyElement {
    let who = who.into();
    if let Who::Party(Party::Bot { id }) = who {
        return BotAvatar::new(id.clone(), size.px()).into_any_element();
    }
    let portrait =
        cx.try_global::<People>().map_or_else(|| People::default().portrait(who), |people| people.portrait(who));
    let drawn = initials(portrait.initials.as_ref(), size, cx);
    let face = match portrait.picture {
        Some(path) => {
            let (loading, missing) = (drawn.clone(), drawn);
            img(path)
                .size(size.px())
                .flex_none()
                .rounded_full()
                .object_fit(ObjectFit::Cover)
                .with_loading(move || loading.clone().into_any_element())
                .with_fallback(move || missing.clone().into_any_element())
                .into_any_element()
        }
        None => drawn.into_any_element(),
    };
    if !portrait.deactivated {
        return face;
    }
    div().flex_none().opacity(0.45).child(face).into_any_element()
}

/// Someone's initials in a circle, or a person icon without any.
#[derive(Clone, IntoElement)]
struct Initials {
    text: String,
    size: IconSize,
    background: Hsla,
    foreground: Hsla,
}

fn initials(of: Option<&Avatar>, size: IconSize, cx: &App) -> Initials {
    let theme = cx.theme();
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
    let Some(Avatar::Initials { text, color_index }) = of else {
        let (background, foreground) = (theme.sidebar_accent, theme.sidebar_accent_foreground);
        return Initials { text: String::new(), size, background, foreground };
    };
    // Two letters fit a face of 20px and up; a smaller one shows the first.
    let most = if matches!(size, IconSize::Sm | IconSize::Md) { 1 } else { usize::MAX };
    let background = palette[usize::from(*color_index) % palette.len()];
    Initials { text: text.chars().take(most).collect(), size, background, foreground: theme.background }
}

impl RenderOnce for Initials {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .size(self.size.px())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(self.background)
            .text_color(self.foreground)
            .text(Text::Xs, cx)
            .font_weight(FontWeight::SEMIBOLD)
            .map(|face| {
                if self.text.is_empty() {
                    face.child(icon(IconName::CircleUser, self.size))
                } else {
                    face.child(SharedString::from(self.text))
                }
            })
    }
}

/// A menu entry that picks `party`, named `name`: their face, then the name.
pub fn party_menu_item(party: Party, name: String) -> PopupMenuItem {
    let label = name.clone();
    PopupMenuItem::element(move |_, cx| {
        h_flex().gap_2().child(face(&party, IconSize::Md, cx)).child(SharedString::from(name.clone()))
    })
    .accessibility_label(label)
}

/// Who did something, as a mark at `size`: a person's or bot's face, or the
/// icon of an agent or the app.
pub fn actor_mark(actor: &Actor, size: IconSize, cx: &App) -> AnyElement {
    if let Some(party) = actor.party() {
        return face(&party, size, cx);
    }
    let theme = cx.theme();
    match actor {
        Actor::Operator | Actor::Bot { .. } | Actor::Person { .. } => gpui::Empty.into_any_element(),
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

    fn person(id: &str, name: &str, email: &str) -> Person {
        Person { emails: vec!["old@example.test".into(), email.into()], ..Person::new(id, name) }
    }

    fn profile(name: &str, email: &str, avatar: Avatar) -> Profile {
        Profile {
            name: name.into(),
            email: Some(email.into()),
            github_login: None,
            github_status: ar_profiles::GithubStatus::default(),
            avatar,
        }
    }

    fn known() -> People {
        let mut people = People::default();
        people.set_people(&[
            Person::operator(),
            person("grace", "Grace Hopper", "Grace@Example.test"),
            person("sam", "Sam Lee", "me@work.test"),
        ]);
        let plain = ar_profiles::initials("Ada Lovelace", "me@work.test");
        people.set_operator(Path::new("/b"), profile("Ada Lovelace", "me@work.test", plain));
        people
    }

    fn of(party: &Party) -> Who<'_> {
        party.into()
    }

    #[test]
    fn a_commits_author_is_the_person_whose_address_it_is_in_any_case() {
        let people = known();
        let grace = Party::Person { id: "grace".into() };
        let commit = Who::commit("ghopper", " GRACE@example.TEST");
        assert_eq!(people.name(commit), "Grace Hopper");
        assert_eq!(people.portrait(commit), people.portrait(of(&grace)));
        assert_eq!(people.full_name(commit), None);
    }

    #[test]
    fn an_author_nobody_knows_keeps_gits_name_and_its_initials() {
        let mut people = known();
        let commit = Who::commit("Kay Unknown", "Kay@example.test");
        assert_eq!(people.name(commit), "Kay Unknown");
        let initials = ar_profiles::initials("Kay Unknown", "kay@example.test");
        assert!(matches!(&initials, Avatar::Initials { text, .. } if text == "KU"));
        let portrait = people.portrait(commit);
        assert_eq!((portrait.picture, portrait.initials), (None, Some(initials)));
        // The same person under two names has one color.
        let color = |who| match people.portrait(who).initials {
            Some(Avatar::Initials { color_index, .. }) => color_index,
            _ => panic!("initials"),
        };
        assert_eq!(color(commit), color(Who::commit("kay", "kay@example.test")));
        // No name and no address is nobody, and never whoever has no address either.
        assert_eq!(people.portrait(Who::commit("", "")).initials, None);
        assert_eq!(people.person_of_commit("  "), None);
        // A picture GitHub had for one commit is on all of theirs, and on a person without their own.
        let face = |email: &str, path: &str| GitAuthor { picture: Some(path.into()), ..GitAuthor::new(email).unwrap() };
        people.set_authors(&[face("kay@example.test", "/kay.png"), face("grace@example.test", "/grace.png")]);
        assert_eq!(people.portrait(commit).picture, Some("/kay.png".into()));
        let grace = Party::Person { id: "grace".into() };
        assert_eq!(people.portrait(of(&grace)).picture, Some("/grace.png".into()));
    }

    #[test]
    fn an_author_is_asked_for_once_whatever_shows_their_commits() {
        const NOW: i64 = 1_800_000_000;
        let mut people = known();
        let commit = |sha: &str, email: &str| CommitAuthor { sha: sha.into(), name: "K".into(), email: email.into() };
        let page = [commit("c", "Kay@example.test"), commit("b", ""), commit("a", "kay@example.test")];
        let repo = Path::new("/b");
        assert_eq!(people.due(repo, page.clone(), NOW), [page[2].clone()]);
        // No answer, such as offline: the next page and the next view don't ask again at once.
        assert_eq!(people.due(repo, page.clone(), NOW), []);
        // Known: nowhere, until a day later.
        people.set_authors(&[GitAuthor { asked_at: NOW, ..GitAuthor::new("kay@example.test").unwrap() }]);
        assert_eq!(people.due(Path::new("/c"), page.clone(), NOW), []);
        assert_eq!(people.due(Path::new("/c"), page, NOW + 86_400).len(), 1);
        // A person's address too: GitHub's word on it isn't known.
        assert_eq!(people.due(repo, [commit("d", "grace@example.test")], NOW).len(), 1);
    }

    #[test]
    fn the_operator_is_you_everywhere_with_their_name_in_full() {
        let mut people = known();
        let you = Party::operator();
        // Also where someone else is stored with the same address.
        let commit = Who::commit("ada", "ME@work.test");
        for who in [of(&you), commit] {
            assert_eq!(people.name(who), "You");
            assert_eq!(people.full_name(who), Some("Ada Lovelace"));
            assert_eq!(people.portrait(who).initials, Some(ar_profiles::initials("Ada Lovelace", OPERATOR)));
        }
        // One face for every repo, whatever address each one commits with.
        people.set_operator(Path::new("/c"), profile("Ada", "ada@home.test", Avatar::Image("/ada.png".into())));
        for who in [of(&you), commit, Who::commit("Ada", "ada@home.test")] {
            assert_eq!(people.portrait(who).picture, Some("/ada.png".into()));
        }
        // Not known yet: still you, with no name to add.
        assert_eq!(People::default().name(of(&you)), "You");
        assert_eq!(People::default().full_name(of(&you)), None);
    }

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
