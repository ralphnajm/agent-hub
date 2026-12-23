//! The thinking orb element.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ElementId, EntityId, Global, Hsla, IntoElement, PathBuilder, Pixels, RenderOnce, Rgba, Styled as _,
    Window, canvas, fill, point, px,
};
use gpui_component::ActiveTheme as _;

use ar_orbs::{OrbFrame, OrbSize, OrbState};

/// An animated orb showing what an agent is doing, in the theme's ink.
#[derive(IntoElement)]
pub struct Orb {
    id: ElementId,
    state: OrbState,
    size: OrbSize,
    speed: f32,
    paused: bool,
    tint: Option<Hsla>,
}

/// An orb; `id` keeps its clock across frames, so it must be unique among the
/// orbs on screen.
pub fn orb(id: impl Into<ElementId>, state: OrbState, size: OrbSize) -> Orb {
    Orb { id: id.into(), state, size, speed: 1., paused: false, tint: None }
}

impl Orb {
    /// Multiplies the size's tuned speed.
    pub fn speed(mut self, speed: f32) -> Self {
        self.speed = speed;
        self
    }

    /// Freezes the orb on its current frame; it resumes from there.
    pub fn paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }

    /// Draws the orb in `tint` instead of grayscale, keeping its depth shading.
    pub fn tint(mut self, tint: Hsla) -> Self {
        self.tint = Some(tint);
        self
    }
}

/// The time between an orb's frames. Each frame redraws the whole window, so
/// orbs don't follow the display's rate: they move slowly enough not to show it.
const FRAME: Duration = Duration::from_millis(33);

/// The views with an orb's next frame already on its way, so the orbs of a view share one.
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

/// How long an orb has been animating, not counting the time it was paused.
struct Clock {
    elapsed: f64,
    running_since: Option<Instant>,
}

impl Clock {
    /// The animation time in seconds, starting or stopping the clock to follow `paused`.
    fn time(&mut self, paused: bool) -> f64 {
        match (paused, self.running_since) {
            (true, Some(since)) => {
                self.elapsed += since.elapsed().as_secs_f64();
                self.running_since = None;
            }
            (false, None) => self.running_since = Some(Instant::now()),
            _ => {}
        }
        self.elapsed + self.running_since.map_or(0., |since| since.elapsed().as_secs_f64())
    }
}

impl RenderOnce for Orb {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // The system's reduced motion, or the Animations setting off, keeps orbs still.
        let still = cx.reduce_motion() || !crate::ui::settings::prefs(cx).animations;
        let paused = self.paused || !window.is_window_active();
        let animate = !paused && !still;
        let frame = if still {
            ar_orbs::still(self.state, self.size)
        } else {
            let clock = window.use_keyed_state(self.id, cx, |_, _| Clock { elapsed: 0., running_since: None });
            let t = clock.update(cx, |clock, _| clock.time(paused));
            ar_orbs::frame(self.state, self.size, t, f64::from(self.speed))
        };
        let dark = cx.theme().is_dark();
        // Each channel is clamped to 0..=255 before the cast.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let tint = self.tint.map(|tint| {
            let rgb = tint.to_rgb();
            [rgb.r, rgb.g, rgb.b].map(|c| (c.clamp(0., 1.) * 255.).round() as u8)
        });
        canvas(
            |_, _, _| {},
            move |bounds, (), window, cx| {
                paint(&frame, bounds, dark, tint, window);
                if animate && bounds.intersects(&window.content_mask().bounds) {
                    next_frame(window, cx);
                }
            },
        )
        .size(px(self.size.px()))
        .flex_none()
    }
}

/// Paints `frame` at `bounds`' origin: the lines, then the dots over them.
fn paint(frame: &OrbFrame, bounds: Bounds<Pixels>, dark: bool, tint: Option<[u8; 3]>, window: &mut Window) {
    let color = |white, alpha| {
        let [r, g, b, a] = ar_orbs::ink(white, alpha, dark, tint);
        Rgba { r, g, b, a }
    };
    let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
    for line in &frame.lines {
        let mut path = PathBuilder::stroke(px(line.width));
        path.move_to(at(line.x1, line.y1));
        path.line_to(at(line.x2, line.y2));
        if let Ok(path) = path.build() {
            window.paint_path(path, color(line.white, line.alpha));
        }
    }
    for dot in &frame.dots {
        let dot_bounds = Bounds::new(at(dot.x - dot.r, dot.y - dot.r), gpui::size(px(2. * dot.r), px(2. * dot.r)));
        window.paint_quad(fill(dot_bounds, color(dot.white, dot.alpha)).corner_radii(px(dot.r)));
    }
}
