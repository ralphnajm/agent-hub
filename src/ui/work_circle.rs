//! The working state: the status circle, whose outline slowly changes shape while an agent works
//! and settles into the icon of what came of it.

use std::collections::HashSet;
use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ElementId, EntityId, Global, Hsla, IntoElement, ParentElement as _, PathBuilder, Pixels, Point,
    RenderOnce, Rgba, Styled as _, Window, canvas, div, point, prelude::FluentBuilder as _,
};
use gpui_component::ActiveTheme as _;

use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::IconSize;

/// What a [`WorkCircle`] shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Look {
    /// The agent works: the outline moves.
    Working,
    /// It waits for the user: the still circle in the warning color.
    Waiting,
    /// It doesn't work: the icon of where it stands, in its color.
    Settled(IconName, Hsla),
}

impl Look {
    /// The icon it shows when nothing moves, and its color.
    fn still(self, cx: &App) -> (IconName, Hsla) {
        match self {
            // The sign for work under way: an empty circle would read as "to do".
            Self::Working => (IconName::CircleHalf, cx.theme().primary),
            Self::Waiting => (IconName::Circle, cx.theme().warning),
            Self::Settled(glyph, color) => (glyph, color),
        }
    }
}

/// The status circle of an agent's work, as large as the status icons.
#[derive(IntoElement)]
pub struct WorkCircle {
    id: ElementId,
    size: IconSize,
    look: Look,
}

/// The circle of work that looks like `look`. `id` keeps its movement across frames, so it must be
/// unique among those on screen, and the same once the work ends for it to settle.
pub fn work_circle(id: impl Into<ElementId>, size: IconSize, look: Look) -> WorkCircle {
    WorkCircle { id: id.into(), size, look }
}

/// The time between two frames. Each redraws the whole window, so the circle doesn't follow the
/// display's rate: it moves slowly enough not to show it.
const FRAME: Duration = Duration::from_millis(33);

/// How long the outline takes from a circle to a shape and back.
const BREATH: f32 = 2.4;

/// How long it takes to settle into an icon.
const SETTLE: Duration = Duration::from_millis(200);

/// How fast the shapes turn, in radians a second.
const TURN: f32 = 0.45;

/// The shapes it takes in turn, an oval, a rounded triangle and a rounded square: how many bulges
/// each has, and how far they reach as a share of the radius.
const SHAPES: [(f32, f32); 3] = [(2., 0.2), (3., 0.15), (4., 0.11)];

/// The middle of the outline and its width, as shares of the size: those of the icons' circles
/// (96 and 16 of Phosphor's 256).
const RADIUS: f32 = 96. / 256.;
const STROKE: f32 = 16. / 256.;

/// How many points the outline is drawn through.
const POINTS: u8 = 24;

/// The outline's distance from the middle in the direction `angle`, as a share of the circle's
/// radius, `t` seconds into the work; `keep` is how much is left of its shape while it settles.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn reach(angle: f32, t: f32, keep: f32) -> f32 {
    let breath = t / BREATH;
    let (bulges, height) = SHAPES[breath as usize % SHAPES.len()];
    let grown = (breath.fract() * TAU / 2.).sin().powi(2);
    1. + keep * grown * height * (bulges * (angle - t * TURN)).cos()
}

/// Where a circle's movement is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Pose {
    /// Working, this many seconds in.
    Moving(f32),
    /// Ended that far in, and this much (0 to 1) of the way to its icon.
    Settling(f32, f32),
    Still,
}

/// The movement of one circle, kept between its frames.
#[derive(Debug, Default)]
enum Motion {
    #[default]
    Still,
    /// How long it moved before `since`, from when it moves again unless it's held.
    Moving {
        before: Duration,
        since: Option<Instant>,
    },
    Settling {
        t: f32,
        since: Instant,
    },
}

impl Motion {
    /// The pose at `now`. `held`: the window is in the background, where nothing moves.
    fn pose(&mut self, working: bool, held: bool, now: Instant) -> Pose {
        let moved = match *self {
            Self::Moving { before, since } => before + since.map_or(Duration::ZERO, |since| now - since),
            Self::Still | Self::Settling { .. } => Duration::ZERO,
        };
        if working {
            *self = Self::Moving { before: moved, since: (!held).then_some(now) };
            return Pose::Moving(moved.as_secs_f32());
        }
        if matches!(self, Self::Moving { .. }) {
            *self = Self::Settling { t: moved.as_secs_f32(), since: now };
        }
        if let Self::Settling { t, since } = *self
            && !held
            && now - since < SETTLE
        {
            return Pose::Settling(t, (now - since).as_secs_f32() / SETTLE.as_secs_f32());
        }
        *self = Self::Still;
        Pose::Still
    }
}

/// The views with a circle's next frame already on its way, so the circles of a view share one.
#[derive(Default)]
struct Pending(HashSet<EntityId>);

impl Global for Pending {}

/// Draws the current view again in [`FRAME`].
fn next_frame(window: &Window, cx: &mut App) {
    let view = window.current_view();
    if !cx.default_global::<Pending>().0.insert(view) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FRAME).await;
        cx.update(|cx| {
            cx.default_global::<Pending>().0.remove(&view);
            cx.notify(view);
        });
    })
    .detach();
}

impl RenderOnce for WorkCircle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (glyph, color) = self.look.still(cx);
        let working = self.look == Look::Working;
        let held = !window.is_window_active();
        // The system's reduced motion, or the Animations setting off, keeps it still.
        let pose = if cx.reduce_motion() || !crate::ui::settings::prefs(cx).animations {
            Pose::Still
        } else {
            let motion = window.use_keyed_state(self.id, cx, |_, _| Motion::default());
            motion.update(cx, |motion, _| motion.pose(working, held, Instant::now()))
        };
        let accent = cx.theme().primary;
        // The outline is a circle again before the icon takes its place, over the second half.
        let (outline, shown) = match pose {
            Pose::Moving(t) => (Some((t, 1., accent)), 0.),
            Pose::Settling(t, done) => {
                let round = (done * 2.).min(1.);
                let shown = (done * 2. - 1.).max(0.);
                let ink = mix(accent, color, round).opacity(1. - shown * shown);
                (Some((t, (1. - round).powi(2), ink)), shown)
            }
            Pose::Still => (None, 1.),
        };
        div()
            .relative()
            .flex_none()
            .size(self.size.px())
            .when(shown > 0., |this| this.child(icon(glyph, self.size).text_color(color.opacity(shown))))
            .when_some(outline, |this, (t, keep, ink)| {
                let outline = canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        // Out of sight, it's neither drawn nor drawn again.
                        if !bounds.intersects(&window.content_mask().bounds) {
                            return;
                        }
                        paint(bounds, t, keep, ink, window);
                        if !held {
                            next_frame(window, cx);
                        }
                    },
                );
                this.child(outline.absolute().inset_0())
            })
    }
}

/// `from` with `share` of `to` in it.
fn mix(from: Hsla, to: Hsla, share: f32) -> Hsla {
    let (from, to) = (from.to_rgb(), to.to_rgb());
    let at = |from: f32, to: f32| from + (to - from) * share;
    Rgba { r: at(from.r, to.r), g: at(from.g, to.g), b: at(from.b, to.b), a: at(from.a, to.a) }.into()
}

/// Paints the outline in `bounds`: a smooth closed line through [`POINTS`] points.
fn paint(bounds: Bounds<Pixels>, t: f32, keep: f32, ink: Hsla, window: &mut Window) {
    let size = bounds.size.width;
    let center = bounds.center();
    let step = TAU / f32::from(POINTS);
    let at = |index: u8| {
        let angle = f32::from(index % POINTS) * step;
        let radius = size * (RADIUS * reach(angle, t, keep));
        center + point(radius * angle.cos(), radius * angle.sin())
    };
    // A sixth of the way between a point's neighbours, as a Catmull-Rom spline has it.
    let slope = |index: u8| -> Point<Pixels> { (at(index + 1) - at(index + POINTS - 1)) * (1. / 6.) };
    let mut path = PathBuilder::stroke(size * STROKE);
    path.move_to(at(0));
    for index in 0..POINTS {
        path.cubic_bezier_to(at(index + 1), at(index) + slope(index), at(index + 1) - slope(index + 1));
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    /// The least and the most the outline reaches at `t`.
    fn extent(t: f32, keep: f32) -> (f32, f32) {
        (0..90u8)
            .map(|angle| reach(f32::from(angle) * TAU / 90., t, keep))
            .fold((f32::MAX, f32::MIN), |(least, most), r| (least.min(r), most.max(r)))
    }

    #[test]
    fn the_outline_leaves_the_circle_for_each_shape_and_comes_back() {
        for (turn, (_, height)) in SHAPES.into_iter().enumerate() {
            let start = f32::from(u8::try_from(turn).unwrap()) * BREATH;
            let (least, most) = extent(start, 1.);
            assert!(most - least < 0.01, "{turn}: {least} to {most}");
            let (least, most) = extent(start + BREATH / 2., 1.);
            assert!(most - least > 1.9 * height, "{turn}: {least} to {most}");
            // Settled, it's the circle whatever shape it had.
            let (least, most) = extent(start + BREATH / 2., 0.);
            assert!(most - least < 0.01, "{turn}: {least} to {most}");
        }
    }

    #[test]
    fn the_outline_stays_in_the_icons_square() {
        for tenth in 0..200u8 {
            let (_, most) = extent(f32::from(tenth) / 10., 1.);
            assert!(RADIUS * most + STROKE / 2. <= 0.5, "{most} at {tenth}");
        }
    }

    #[test]
    fn work_moves_from_the_circle_and_settles_once_it_ends() {
        let start = Instant::now();
        let mut motion = Motion::default();
        assert_eq!(motion.pose(true, false, start), Pose::Moving(0.));
        assert_eq!(motion.pose(true, false, after(start, 500)), Pose::Moving(0.5));
        assert_eq!(motion.pose(false, false, after(start, 1000)), Pose::Settling(1., 0.));
        assert_eq!(motion.pose(false, false, after(start, 1100)), Pose::Settling(1., 0.5));
        assert_eq!(motion.pose(false, false, after(start, 1200)), Pose::Still);
        assert_eq!(motion.pose(false, false, after(start, 1300)), Pose::Still);
        assert_eq!(motion.pose(true, false, after(start, 1400)), Pose::Moving(0.));
    }

    #[test]
    fn what_never_worked_is_still_from_the_start() {
        assert_eq!(Motion::default().pose(false, false, Instant::now()), Pose::Still);
    }

    #[test]
    fn it_holds_its_shape_while_the_window_is_in_the_background() {
        let start = Instant::now();
        let mut motion = Motion::default();
        motion.pose(true, false, start);
        assert_eq!(motion.pose(true, true, after(start, 500)), Pose::Moving(0.5));
        assert_eq!(motion.pose(true, true, after(start, 5000)), Pose::Moving(0.5));
        assert_eq!(motion.pose(true, false, after(start, 6000)), Pose::Moving(0.5));
        assert_eq!(motion.pose(true, false, after(start, 6500)), Pose::Moving(1.));
        // What ends there is the icon at once.
        assert_eq!(motion.pose(false, true, after(start, 7000)), Pose::Still);
    }

    #[gpui::test]
    fn still_and_waiting_have_forms_of_their_own(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            let theme = cx.theme();
            let (accent, warning, muted) = (theme.primary, theme.warning, theme.muted_foreground);
            assert_eq!(Look::Waiting.still(cx), (IconName::Circle, warning));
            let still = Look::Working.still(cx);
            assert_eq!(still, (IconName::CircleHalf, accent));
            // Told from "to do" by its shape, not only its color.
            assert_ne!(still.0, crate::ui::board::status_icon(ar_tasks::Status::ToDo, cx).0);
            let done = Look::Settled(IconName::CircleCheck, muted);
            assert_eq!(done.still(cx), (IconName::CircleCheck, muted));
        });
    }
}
