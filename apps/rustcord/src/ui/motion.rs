//! Opening and closing motion for everything that floats: popouts, menus,
//! tooltips, dialogs and their dimmed backdrops.
//!
//! One pass at the end of each frame ([`end_frame`]) eases in every floating
//! layer that has just appeared and, from the copy it keeps of each open
//! layer's last frame, eases out the ones that have gone. Surfaces don't opt
//! in; one whose motion Discord defines says which with [`tag`], and one that
//! is always on screen opts out with [`Motion::Still`].
//!
//! The numbers:
//! - menus, tooltips, popouts and full-window pages run for a fixed time on a
//!   CSS `cubic-bezier` (popouts slide 10 px into place without fading);
//! - modals fade in while growing from 90 % on a spring and leave on a
//!   stiffer one that doesn't bounce, with the backdrop fading along
//!   (Phoenix, Discord's native client).
//!
//! Phoenix moves things on springs ([`Spring`]), worked out from the time
//! since they started rather than stepped frame by frame, so they move the
//! same at any frame rate, and one that turns round halfway (a modal opened
//! again while it closes) carries on from where it is, at the speed it had.
//!
//! Nothing here runs while nothing floats, and frames are only asked for
//! while something is mid-motion. Settings → Accessibility switches it off,
//! and so does Reduced Motion.

use eframe::egui::{
    self,
    emath::TSTransform,
    epaint::{shape_transform::adjust_colors, ClippedShape},
    layers::ShapeIdx,
    Color32, LayerId, Order, Rect, Vec2,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Settings → Accessibility → "Open and close animations".
pub static ENABLED: AtomicBool = AtomicBool::new(true);

/// Held by tests that write egui's global `RUBBER_BAND` (also through `apply_prefs`).
#[cfg(test)]
pub(crate) static RUBBER_BAND_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A layer with more shapes than this isn't copied for a closing animation
/// (a whole settings page): it opens with motion and closes at once.
const MAX_KEPT: usize = 3000;

/// A damped spring: a mass on a spring of `stiffness`, slowed by `damping`.
/// Solved exactly from the time since it started, so it moves the same at any
/// frame rate.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spring {
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
}

/// Settled: this close to its target (in the animated unit), and slower than
/// this many units per radian of the spring's own frequency.
const SETTLE: f32 = 0.002;
/// No spring runs longer than this, whatever its numbers.
const LONGEST: f32 = 1.0;
/// How near a damping ratio of 1 counts as critical damping.
const CRITICAL: f32 = 1e-3;

impl Spring {
    pub const fn new(stiffness: f32, damping: f32) -> Self {
        Self { stiffness, damping, mass: 1.0 }
    }

    /// Critically damped (the fastest that doesn't overshoot) at natural
    /// frequency `omega`: 95 % of the way in 4.74 / `omega` seconds.
    pub const fn critical(omega: f32) -> Self {
        Self::new(omega * omega, 2.0 * omega)
    }

    /// Phoenix's modal card opening: just past its size, then back.
    pub const MODAL_OPEN: Self = Self::new(1000.0, 48.0);
    /// Phoenix's modal card closing: stiffer, and damped past bouncing.
    pub const MODAL_CLOSE: Self = Self::new(1200.0, 80.0);
    /// Fitted to a 60 fps recording of Phoenix (no numbers of its own are
    /// known): the member list sliding in, "Voice Connected" rising, the chat
    /// making room for a message, a new reaction. 95 % there in 0.1 s.
    pub const SLIDE: Self = Self::critical(47.4);
    /// Fitted to the same recording: a new message fading in, 95 % in 0.2 s.
    pub const FADE: Self = Self::critical(23.7);
    /// Phoenix's `press_look` on its buttons (clamped there: it stops at its
    /// target instead of passing it).
    pub const PRESS: Self = Self::new(300.0, 27.0);

    /// Natural frequency (radians per second) and damping ratio.
    fn canonical(self) -> (f32, f32) {
        let (m, k) = (self.mass.max(1e-4), self.stiffness.max(1e-4));
        ((k / m).sqrt(), self.damping / (2.0 * (k * m).sqrt()))
    }

    /// Where the spring is `t` seconds after it started `x0` from its target
    /// moving at `v0` per second: its distance from the target and velocity.
    pub fn solve(self, x0: f32, v0: f32, t: f32) -> (f32, f32) {
        let (w, zeta) = self.canonical();
        if zeta < 1.0 - CRITICAL {
            let a = zeta * w;
            let wd = w * (1.0 - zeta * zeta).sqrt();
            let b = (v0 + a * x0) / wd;
            let e = (-a * t).exp();
            let (sin, cos) = (wd * t).sin_cos();
            (e * (x0 * cos + b * sin), e * ((b * wd - a * x0) * cos - (x0 * wd + a * b) * sin))
        } else if zeta > 1.0 + CRITICAL {
            let root = (zeta * zeta - 1.0).sqrt();
            let (slow, fast) = (-w * (zeta - root), -w * (zeta + root));
            let c_slow = (v0 - fast * x0) / (slow - fast);
            let c_fast = x0 - c_slow;
            let (es, ef) = ((slow * t).exp(), (fast * t).exp());
            (c_slow * es + c_fast * ef, c_slow * slow * es + c_fast * fast * ef)
        } else {
            let e = (-w * t).exp();
            let b = v0 + w * x0;
            (e * (x0 + b * t), e * (b - w * (x0 + b * t)))
        }
    }

    /// Close enough to its target, slowly enough, to stop.
    pub fn settled(self, x: f32, v: f32) -> bool {
        x.abs() <= SETTLE && v.abs() <= SETTLE * self.canonical().0
    }

    /// A spring set off from rest at 0 toward 1, `t` seconds in: where it is
    /// (past 1 while it overshoots) and whether it has settled. Before it
    /// starts (`t` below 0) it waits at 0.
    pub fn progress(self, t: f32) -> (f32, bool) {
        if t <= 0.0 {
            return (0.0, false);
        }
        let (x, v) = self.solve(-1.0, 0.0, t);
        if t >= LONGEST || self.settled(x, v) {
            (1.0, true)
        } else {
            (1.0 + x, false)
        }
    }
}

/// Start the motion kept under `id` (now), for [`timed`].
pub fn start(ctx: &egui::Context, id: egui::Id) {
    if enabled() {
        let now = ctx.input(|i| i.time);
        ctx.data_mut(|d| d.insert_temp(id, now));
    }
}

/// A CSS `cubic-bezier(x1, y1, x2, y2)`.
pub type Curve = [f32; 4];
/// Things that move or change shape in place.
pub const STANDARD: Curve = [0.2, 0.0, 0.0, 1.0];
pub const EASE_OUT: Curve = [0.0, 0.0, 0.2, 1.0];

/// `c` at `x` (0 to 1).
pub fn curve(c: Curve, x: f32) -> f32 {
    cubic_bezier((c[0], c[1]), (c[2], c[3]), x)
}

/// How far the motion [`start`]ed under `id` has come in `secs` along `c`,
/// from 0 to 1 (1 when none is running).
pub fn timed(ctx: &egui::Context, id: egui::Id, secs: f32, c: Curve) -> f32 {
    let Some(since) = ctx.data(|d| d.get_temp::<f64>(id)) else { return 1.0 };
    let x = (ctx.input(|i| i.time) - since) as f32 / secs;
    if x >= 1.0 || !enabled() {
        ctx.data_mut(|d| d.remove::<f64>(id));
        return 1.0;
    }
    ctx.request_repaint();
    curve(c, x)
}

#[derive(Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    since: f64,
    secs: f32,
    curve: Curve,
}

impl Tween {
    /// Its value at `now`, and whether it's still moving.
    fn at(&self, now: f64) -> (f32, bool) {
        let x = (now - self.since) as f32 / self.secs;
        if self.from == self.to || x >= 1.0 {
            (self.to, false)
        } else {
            (self.from + (self.to - self.from) * curve(self.curve, x), true)
        }
    }

    /// Heading for `to` from wherever it is at `now`, so turning round
    /// halfway doesn't jump.
    fn retarget(self, now: f64, to: f32, secs: f32, c: Curve) -> Self {
        if to == self.to {
            self
        } else {
            Self { from: self.at(now).0, to, since: now, secs, curve: c }
        }
    }
}

/// The value kept under `id`, on its way to `target` in `secs` along `c`.
/// It starts at its target, and asks for frames only while it moves.
pub fn eased(ctx: &egui::Context, id: egui::Id, target: f32, secs: f32, c: Curve) -> f32 {
    if !enabled() {
        return target;
    }
    let now = ctx.input(|i| i.time);
    let rest = Tween { from: target, to: target, since: now, secs, curve: c };
    let tween = ctx.data(|d| d.get_temp::<Tween>(id)).unwrap_or(rest).retarget(now, target, secs, c);
    ctx.data_mut(|d| d.insert_temp(id, tween));
    let (value, moving) = tween.at(now);
    if moving {
        ctx.request_repaint();
    }
    value
}

/// How far something that wasn't drawn last frame has arrived, 0 to 1 in
/// `secs`. Call it each frame it shows. Not `fresh`: it's simply there.
pub fn appear(ctx: &egui::Context, id: egui::Id, secs: f32, c: Curve, fresh: bool) -> f32 {
    if !enabled() {
        return 1.0;
    }
    let (pass, now) = (ctx.cumulative_pass_nr(), ctx.input(|i| i.time));
    let since = match ctx.data(|d| d.get_temp::<(u64, f64)>(id)) {
        Some((last, since)) if pass <= last + 1 => since,
        _ if fresh => now,
        _ => f64::NEG_INFINITY,
    };
    ctx.data_mut(|d| d.insert_temp(id, (pass, since)));
    let x = (now - since) as f32 / secs;
    if x >= 1.0 {
        return 1.0;
    }
    ctx.request_repaint();
    curve(c, x)
}

#[derive(Clone, Copy)]
struct Move {
    pass: u64,
    screen: Rect,
    from: Rect,
    to: Rect,
    since: f64,
}

impl Move {
    fn at(&self, now: f64) -> (Rect, bool) {
        let x = (now - self.since) as f32 / 0.2;
        if self.from == self.to || x >= 1.0 {
            return (self.to, false);
        }
        let t = curve(STANDARD, x);
        (Rect::from_min_max(self.from.min + (self.to.min - self.from.min) * t, self.from.max + (self.to.max - self.from.max) * t), true)
    }
}

/// The rect kept under `id` on its way to `to`: from where it was last frame,
/// or from `from` when given. A window resize snaps.
pub fn moved(ctx: &egui::Context, id: egui::Id, to: Rect, from: Option<Rect>) -> Rect {
    let (pass, now, screen) = (ctx.cumulative_pass_nr(), ctx.input(|i| i.time), ctx.screen_rect());
    let old = ctx.data(|d| d.get_temp::<Move>(id)).filter(|m| pass <= m.pass + 1 && m.screen == screen);
    let m = match (from, old) {
        (None, Some(m)) if m.to == to => Move { pass, ..m },
        (None, Some(m)) => Move { pass, screen, from: m.at(now).0, to, since: now },
        _ => Move { pass, screen, from: from.unwrap_or(to), to, since: now },
    };
    ctx.data_mut(|d| d.insert_temp(id, m));
    if !enabled() {
        return to;
    }
    let (rect, moving) = m.at(now);
    if moving {
        ctx.request_repaint();
    }
    rect
}

/// Where [`moved`] last had `id`, if that was this frame or the last, and how
/// many frames ago (0 or 1).
pub fn drawn(ctx: &egui::Context, id: egui::Id) -> Option<(Rect, u64)> {
    let pass = ctx.cumulative_pass_nr();
    let m = ctx.data(|d| d.get_temp::<Move>(id)).filter(|m| pass <= m.pass + 1)?;
    Some((m.at(ctx.input(|i| i.time)).0, pass - m.pass))
}

/// [`eased`] for a colour: hover and selection fills.
pub fn color(ctx: &egui::Context, id: egui::Id, to: Color32, secs: f32) -> Color32 {
    let to = to.to_array();
    let [r, g, b, a] = std::array::from_fn(|i| eased(ctx, id.with(i), f32::from(to[i]), secs, EASE_OUT).round() as u8);
    Color32::from_rgba_premultiplied(r, g, b, a)
}

/// How a floating layer arrives and leaves.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Motion {
    /// Chosen from the layer: a backdrop fades, a centred card over one is a
    /// modal, a tooltip or menu fades in growing slightly.
    Auto,
    /// Discord's popout: slides in from this offset.
    Slide(Vec2),
    /// Discord's modal: fades in growing from 90 %, on springs.
    Modal,
    /// Full-screen settings.
    Page,
    /// Always on screen (a floating panel, a drag ghost): left alone.
    Still,
}

/// How a layer gets from one end to the other.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Run {
    /// For a time, along an easing curve.
    Timed { secs_in: f32, secs_out: f32, curve_in: Curve, curve_out: Curve },
    /// On springs, one each way.
    Springs { open: Spring, close: Spring },
}

/// The numbers behind a [`Motion`].
#[derive(Clone, Copy, PartialEq, Debug)]
struct Spec {
    run: Run,
    /// Size it grows from (and, for modals, shrinks back to).
    scale: f32,
    slide: Vec2,
    fade_in: bool,
    shrink_out: bool,
}

impl Spec {
    /// `dimmed`: a backdrop (a layer covering the window) is up this frame.
    fn of(motion: Motion, order: Order, rect: Rect, screen: Rect, dimmed: bool) -> Self {
        let timed = |secs_in, secs_out, curve_in, curve_out| Run::Timed { secs_in, secs_out, curve_in, curve_out };
        // The context and voice menus' numbers; other untagged popups share them.
        let plain = Self { run: timed(0.15, 0.1, [0.0, 0.0, 0.0, 1.0], [0.3, 0.0, 1.0, 1.0]), scale: 0.95, slide: Vec2::ZERO, fade_in: true, shrink_out: false };
        let springs = Run::Springs { open: Spring::MODAL_OPEN, close: Spring::MODAL_CLOSE };
        let modal = Self { run: springs, scale: 0.9, shrink_out: true, ..plain };
        match motion {
            Motion::Slide(slide) => Self { run: timed(0.18, 0.12, EASE_OUT, EASE_OUT), scale: 1.0, slide, fade_in: false, ..plain },
            Motion::Modal => modal,
            Motion::Page => Self { run: timed(0.3, 0.2, [0.05, 0.7, 0.1, 1.0], [0.3, 0.0, 0.8, 0.15]), scale: 0.95, shrink_out: true, ..plain },
            // A backdrop (or a page as big as the window): no growing, and it
            // fades along with the modal on it.
            _ if covers(rect, screen) => Self { run: springs, scale: 1.0, ..plain },
            // A dialog: centred over a backdrop.
            _ if dimmed && (rect.center().x - screen.center().x).abs() <= 1.5 => modal,
            _ if order == Order::Tooltip => Self { run: timed(0.125, 0.1, EASE_OUT, EASE_OUT), scale: 0.97, ..plain },
            _ => plain,
        }
    }

    /// Where the layer is `t` seconds after it started out from `from` (its
    /// place, 0 gone to 1 in place, and speed): its place, its speed, and
    /// whether it got there. Timed motion always starts from an end.
    fn sample(&self, arriving: bool, from: (f32, f32), t: f32) -> (f32, f32, bool) {
        match self.run {
            Run::Timed { secs_in, secs_out, curve_in, curve_out } => {
                let x = (t / if arriving { secs_in } else { secs_out }).clamp(0.0, 1.0);
                let e = curve(if arriving { curve_in } else { curve_out }, x);
                (if arriving { e } else { 1.0 - e }, 0.0, x >= 1.0)
            }
            Run::Springs { open, close } => {
                let (spring, target) = if arriving { (open, 1.0) } else { (close, 0.0) };
                let (x, v) = spring.solve(from.0 - target, from.1, t);
                if t >= LONGEST || spring.settled(x, v) {
                    (target, 0.0, true)
                } else {
                    (target + x, v, false)
                }
            }
        }
    }

    /// The layer `e` of the way in (1 = in place, a little more while a
    /// spring overshoots): its transform and opacity.
    fn at(&self, e: f32, rect: Rect, arriving: bool) -> (TSTransform, f32) {
        let scale = if arriving || self.shrink_out { self.scale + (1.0 - self.scale) * e } else { 1.0 };
        let slide = if arriving { self.slide * (1.0 - e) } else { Vec2::ZERO };
        let alpha = if arriving && !self.fade_in { 1.0 } else { e.clamp(0.0, 1.0) };
        (TSTransform::new(rect.center().to_vec2() * (1.0 - scale) + slide, scale), alpha)
    }
}

/// Whether `rect` covers (nearly) the whole window.
fn covers(rect: Rect, screen: Rect) -> bool {
    rect.width() >= screen.width() * 0.9 && rect.height() >= screen.height() * 0.9
}

/// A CSS `cubic-bezier(p1, p2)` timing curve at `x` (0 to 1).
pub fn cubic_bezier(p1: (f32, f32), p2: (f32, f32), x: f32) -> f32 {
    let curve = |a: f32, b: f32, s: f32| 3.0 * (1.0 - s) * (1.0 - s) * s * a + 3.0 * (1.0 - s) * s * s * b + s * s * s;
    let slope = |a: f32, b: f32, s: f32| 3.0 * (1.0 - s) * (1.0 - s) * a + 6.0 * (1.0 - s) * s * (b - a) + 3.0 * s * s * (1.0 - b);
    let mut s = x.clamp(0.0, 1.0);
    for _ in 0..8 {
        let d = slope(p1.0, p2.0, s);
        if d.abs() < 1e-6 {
            break;
        }
        s = (s - (curve(p1.0, p2.0, s) - x) / d).clamp(0.0, 1.0);
    }
    curve(p1.1, p2.1, s)
}

/// CSS `ease`: cubic-bezier(0.25, 0.1, 0.25, 1).
pub fn ease(x: f32) -> f32 {
    cubic_bezier((0.25, 0.1), (0.25, 1.0), x)
}

/// CSS `ease-out`: cubic-bezier(0, 0, 0.58, 1).
pub fn ease_out(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let bez = |t: f32, a: f32, b: f32| 3.0 * (1.0 - t) * (1.0 - t) * t * a + 3.0 * (1.0 - t) * t * t * b + t * t * t;
    let (mut lo, mut hi, mut t) = (0.0, 1.0, x);
    for _ in 0..16 {
        let cx = bez(t, 0.0, 0.58);
        if (cx - x).abs() < 1e-4 {
            break;
        }
        if cx < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) / 2.0;
    }
    bez(t, 0.0, 1.0)
}

struct Open {
    spec: Spec,
    key: u64,
    since: f64,
    /// Where it set out from and how fast (0 for a fresh start; a closing
    /// one's place and speed when it came back).
    from: (f32, f32),
    rect: Rect,
    /// Its shapes as last painted, for the way out.
    last: Vec<ClippedShape>,
    pass: u64,
}

struct Ghost {
    layer: LayerId,
    spec: Spec,
    rect: Rect,
    since: f64,
    from: (f32, f32),
    shapes: Vec<ClippedShape>,
}

#[derive(Default)]
struct State {
    /// The picture [`keep`] last took: its layer, shapes and frame.
    kept: Option<(LayerId, Vec<ClippedShape>, u64)>,
    open: HashMap<LayerId, Open>,
    ghosts: Vec<Ghost>,
    /// This frame's [`tag`]s.
    tags: HashMap<LayerId, (Motion, u64)>,
}

thread_local! {
    /// One per window: each ends its own frame, with its own layers.
    static STATE: RefCell<egui::ViewportIdMap<State>> = RefCell::new(Default::default());
}

/// The state of the window being drawn.
fn state<R>(ctx: &egui::Context, f: impl FnOnce(&mut State) -> R) -> R {
    let window = ctx.viewport_id();
    STATE.with(|s| f(s.borrow_mut().entry(window).or_default()))
}

pub fn enabled() -> bool {
    ENABLED.load(Relaxed) && !super::REDUCED_MOTION.load(Relaxed)
}

/// Say how the layer `ui` paints into moves (each frame it's shown). When
/// `key` changes, it arrives again: a popout reused for someone else.
pub fn tag(ui: &egui::Ui, motion: Motion, key: u64) {
    if enabled() {
        let layer = ui.layer_id();
        state(ui.ctx(), |s| s.tags.insert(layer, (motion, key)));
    }
}

fn fade(shape: &mut egui::Shape, alpha: f32) {
    if alpha < 1.0 {
        adjust_colors(shape, move |c| *c = faded(*c, alpha));
    }
}

/// `c` at `alpha` of its strength. Text laid out without a colour carries
/// egui's placeholder, which is swapped for the shape's own (already faded)
/// colour when drawn: changing it would paint the marker itself, in green.
fn faded(c: Color32, alpha: f32) -> Color32 {
    if c == Color32::PLACEHOLDER {
        c
    } else {
        c.gamma_multiply(alpha)
    }
}

/// How far `ui`'s layer has painted: a mark for [`clip_since`] and [`keep`].
pub fn mark(ui: &egui::Ui) -> ShapeIdx {
    ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).next_idx())
}

/// Cuts what `ui`'s layer painted since `from` to `clip`, at `alpha`.
pub fn clip_since(ui: &egui::Ui, from: ShapeIdx, clip: Rect, alpha: f32) {
    ui.ctx().graphics_mut(|g| {
        let list = g.entry(ui.layer_id());
        for i in from.0..list.next_idx().0 {
            list.mutate_shape(ShapeIdx(i), |c| {
                c.clip_rect = c.clip_rect.intersect(clip);
                fade(&mut c.shape, alpha);
            });
        }
    });
}

/// Remembers what `ui`'s layer painted since `from`, for [`release`].
pub fn keep(ui: &egui::Ui, from: ShapeIdx) {
    if !enabled() {
        return;
    }
    let (layer, pass) = (ui.layer_id(), ui.ctx().cumulative_pass_nr());
    let shapes: Vec<ClippedShape> = ui.ctx().graphics_mut(|g| g.entry(layer).all_entries().skip(from.0).cloned().collect());
    state(ui.ctx(), |s| s.kept = (shapes.len() <= MAX_KEPT).then_some((layer, shapes, pass)));
}

/// What [`keep`] last saw, if it was still on screen, fades out over whatever
/// is painted there now.
pub fn release(ctx: &egui::Context) {
    let (now, pass) = (ctx.input(|i| i.time), ctx.cumulative_pass_nr());
    state(ctx, |s| {
        let Some((layer, shapes, _)) = s.kept.take().filter(|k| enabled() && pass <= k.2 + 1) else { return };
        let run = Run::Timed { secs_in: 0.2, secs_out: 0.2, curve_in: EASE_OUT, curve_out: EASE_OUT };
        let spec = Spec { run, scale: 1.0, slide: Vec2::ZERO, fade_in: true, shrink_out: false };
        s.ghosts.push(Ghost { layer, spec, rect: Rect::ZERO, since: now, from: (1.0, 0.0), shapes });
    });
    ctx.request_repaint();
}

/// Run once per frame in each window, after everything in it is drawn.
pub fn end_frame(ctx: &egui::Context) {
    if !enabled() {
        state(ctx, |s| {
            if !s.open.is_empty() || !s.ghosts.is_empty() || !s.tags.is_empty() {
                *s = State::default();
            }
        });
        return;
    }
    let (now, screen, pass) = (ctx.input(|i| i.time), ctx.screen_rect(), ctx.cumulative_pass_nr());
    let textures = ctx.tex_manager();
    // Floating layers drawn this frame or the last, with where they are.
    // (Layers something else is already moving, a drag ghost, are left out.)
    let floating: Vec<(LayerId, Option<Rect>)> = ctx.memory(|m| {
        m.areas()
            .visible_layer_ids()
            .into_iter()
            .filter(|l| matches!(l.order, Order::Middle | Order::Foreground | Order::Tooltip) && !m.layer_transforms.contains_key(l))
            .map(|l| (l, m.area_rect(l.id)))
            .collect()
    });
    // A backdrop is up: a centred card over it is a modal.
    let dimmed = floating.iter().any(|(_, r)| r.is_some_and(|r| covers(r, screen)));
    let moving = state(ctx, |s| {
        if floating.is_empty() && s.open.is_empty() && s.ghosts.is_empty() {
            s.tags.clear();
            return false;
        }
        let mut moving = false;
        ctx.graphics_mut(|g| {
            for (layer, rect) in floating {
                let Some(list) = g.get_mut(layer).filter(|l| !l.is_empty()) else { continue };
                let (motion, key) = s.tags.get(&layer).copied().unwrap_or((Motion::Auto, 0));
                if motion == Motion::Still {
                    s.open.remove(&layer);
                    continue;
                }
                let rect = rect.unwrap_or(screen);
                let spec = Spec::of(motion, layer.order, rect, screen, dimmed);
                let ghosts = &s.ghosts;
                let open = s.open.entry(layer).or_insert_with(|| {
                    // Back while still on its way out: a spring turns round
                    // where it is, keeping its speed.
                    let from = ghosts
                        .iter()
                        .find(|gh| gh.layer == layer && matches!(gh.spec.run, Run::Springs { .. }))
                        .map_or((0.0, 0.0), |gh| {
                            let (x, v, _) = gh.spec.sample(false, gh.from, (now - gh.since) as f32);
                            (x, v)
                        });
                    Open { spec, key, since: now, from, rect, last: Vec::new(), pass }
                });
                if open.key != key {
                    (open.since, open.from) = (now, (0.0, 0.0));
                }
                (open.spec, open.key, open.rect, open.pass) = (spec, key, rect, pass);
                s.ghosts.retain(|gh| gh.layer != layer);
                let count = list.next_idx().0;
                open.last.clear();
                if count <= MAX_KEPT {
                    open.last.extend(list.all_entries().cloned());
                }
                let (e, _, done) = spec.sample(true, open.from, (now - open.since) as f32);
                if !done {
                    let (transform, alpha) = spec.at(e, rect, true);
                    for i in 0..count {
                        list.mutate_shape(ShapeIdx(i), |c| fade(&mut c.shape, alpha));
                    }
                    list.transform(transform);
                    moving = true;
                }
            }
            // The ones that weren't drawn this frame: on their way out, from
            // wherever they had got to.
            let gone: Vec<LayerId> = s.open.iter().filter(|(_, o)| o.pass != pass).map(|(l, _)| *l).collect();
            for layer in gone {
                // (Not one from before the window was last closed or minimised.)
                if let Some(o) = s.open.remove(&layer).filter(|o| !o.last.is_empty() && pass <= o.pass + 1) {
                    let (x, v, _) = o.spec.sample(true, o.from, (now - o.since) as f32);
                    s.ghosts.push(Ghost { layer, spec: o.spec, rect: o.rect, since: now, from: (x, v), shapes: o.last });
                }
            }
            let textures = textures.read();
            s.ghosts.retain(|gh| {
                let (e, _, done) = gh.spec.sample(false, gh.from, (now - gh.since) as f32);
                if done {
                    return false;
                }
                let (transform, alpha) = gh.spec.at(e, gh.rect, false);
                let list = g.entry(gh.layer);
                for c in &gh.shapes {
                    // (Pictures the surface let go of as it closed have no
                    // texture any more.)
                    let texture = c.shape.texture_id();
                    if matches!(texture, egui::TextureId::Managed(_)) && textures.meta(texture).is_none() {
                        continue;
                    }
                    let mut shape = c.shape.clone();
                    fade(&mut shape, alpha);
                    shape.transform(transform);
                    list.add(transform.mul_rect(c.clip_rect), shape);
                }
                moving = true;
                true
            });
        });
        s.tags.clear();
        moving
    });
    if moving {
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tween_turns_round_where_it_is() {
        let rest = Tween { from: 0.0, to: 0.0, since: 0.0, secs: 0.1, curve: STANDARD };
        let up = rest.retarget(1.0, 1.0, 0.1, STANDARD);
        let (half, moving) = up.at(1.05);
        assert!(moving && half > 0.5 && half < 1.0, "{half}");
        let down = up.retarget(1.05, 0.0, 0.1, STANDARD);
        assert_eq!(down.at(1.05).0, half);
        assert_eq!(down.at(1.2), (0.0, false));
        assert_eq!((curve(STANDARD, 0.0), curve(STANDARD, 1.0)), (0.0, 1.0));
    }

    #[test]
    fn ease_out_matches_css() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        // cubic-bezier(0, 0, 0.58, 1) at x = 0.5 is 0.6845 (Chrome).
        assert!((ease_out(0.5) - 0.6845).abs() < 0.005, "{}", ease_out(0.5));
        assert!(ease_out(0.25) < ease_out(0.5) && ease_out(0.5) < ease_out(0.75));
    }

    #[test]
    fn fading_keeps_uncoloured_text_uncoloured() {
        // A label painted with `painter.galley(pos, galley, colour)`: its
        // glyphs hold the placeholder until they're drawn.
        let ctx = egui::Context::default();
        let mut galley = None;
        let _ = ctx.run(Default::default(), |ctx| {
            galley = Some(ctx.fonts(|f| f.layout_no_wrap("Activity".into(), egui::FontId::default(), Color32::PLACEHOLDER)));
        });
        let mut shape = egui::Shape::galley(egui::Pos2::ZERO, galley.unwrap(), Color32::WHITE);
        fade(&mut shape, 0.5);
        let egui::Shape::Text(text) = &shape else { panic!("a text shape") };
        assert_eq!(text.fallback_color, Color32::WHITE.gamma_multiply(0.5));
        let glyphs: Vec<Color32> = text.galley.rows.iter().flat_map(|r| r.visuals.mesh.vertices.iter().map(|v| v.color)).collect();
        assert!(!glyphs.is_empty() && glyphs.iter().all(|c| *c == Color32::PLACEHOLDER), "{:?}", glyphs.first());
    }

    #[test]
    fn popout_slides_without_fading() {
        let rect = Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(300.0, 400.0));
        let spec = Spec::of(Motion::Slide(egui::vec2(10.0, 0.0)), Order::Foreground, rect, Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0)), false);
        let (t, alpha) = spec.at(0.0, rect, true);
        assert_eq!((t.translation, t.scaling, alpha), (egui::vec2(10.0, 0.0), 1.0, 1.0));
        let (t, _) = spec.at(1.0, rect, true);
        assert_eq!(t, TSTransform::IDENTITY);
    }

    #[test]
    fn modal_grows_from_its_centre() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let rect = Rect::from_center_size(screen.center(), egui::vec2(600.0, 400.0));
        let spec = Spec::of(Motion::Modal, Order::Foreground, rect, screen, false);
        let (t, alpha) = spec.at(0.0, rect, true);
        assert_eq!((t.scaling, alpha), (0.9, 0.0));
        // The centre stays where it is.
        assert!((t * rect.center() - rect.center()).length() < 0.001);
        // On the way out it shrinks back.
        assert_eq!(spec.at(0.0, rect, false).0.scaling, 0.9);
    }

    #[test]
    fn a_centred_card_over_a_backdrop_is_a_modal() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let card = Rect::from_center_size(screen.center() + egui::vec2(0.0, 40.0), egui::vec2(440.0, 300.0));
        let modal = Spec::of(Motion::Modal, Order::Foreground, card, screen, false);
        assert_eq!(Spec::of(Motion::Auto, Order::Tooltip, card, screen, true), modal);
        // Without a backdrop it's a popup; off-centre, a menu on the dialog.
        assert_ne!(Spec::of(Motion::Auto, Order::Foreground, card, screen, false), modal);
        assert_ne!(Spec::of(Motion::Auto, Order::Foreground, card.translate(egui::vec2(30.0, 0.0)), screen, true), modal);
        // The backdrop fades on the modal's springs, without growing.
        let backdrop = Spec::of(Motion::Auto, Order::Foreground, screen, screen, true);
        assert_eq!((backdrop.run, backdrop.scale), (modal.run, 1.0));
    }

    #[test]
    fn springs_start_where_they_are_told_and_settle_on_target() {
        for s in [Spring::MODAL_OPEN, Spring::MODAL_CLOSE, Spring::SLIDE, Spring::FADE] {
            let (x, v) = s.solve(-1.0, 3.0, 0.0);
            assert!((x + 1.0).abs() < 1e-5 && (v - 3.0).abs() < 1e-4, "{s:?}: {x} {v}");
            assert_eq!(s.progress(0.0), (0.0, false));
            assert_eq!(s.progress(LONGEST), (1.0, true));
        }
        // The modal opens just past its size; it closes without bouncing.
        let peak = (1..60).map(|i| Spring::MODAL_OPEN.progress(i as f32 / 120.0).0).fold(0.0, f32::max);
        assert!(peak > 1.01 && peak < 1.1, "{peak}");
        assert!((1..120).all(|i| Spring::MODAL_CLOSE.solve(1.0, 0.0, i as f32 / 120.0).0 >= 0.0));
        // Settled in about a quarter of a second, not a whole one.
        assert!(Spring::MODAL_OPEN.progress(0.35).1 && Spring::MODAL_CLOSE.solve(1.0, 0.0, 0.35).0 < SETTLE);
    }

    #[test]
    fn fitted_springs_match_the_recording() {
        // Phoenix's slides: 95 % there after 0.1 s; its message fade after 0.2 s.
        assert!((Spring::SLIDE.progress(0.1).0 - 0.95).abs() < 0.01);
        assert!((Spring::FADE.progress(0.2).0 - 0.95).abs() < 0.01);
        assert!((1..120).all(|i| Spring::SLIDE.progress(i as f32 / 240.0).0 <= 1.0));
    }

    #[test]
    fn a_spring_moves_the_same_at_any_frame_rate() {
        let s = Spring::MODAL_OPEN;
        let whole = s.solve(-1.0, 0.0, 0.1);
        let (x, v) = s.solve(-1.0, 0.0, 0.04);
        let halves = s.solve(x, v, 0.06);
        assert!((whole.0 - halves.0).abs() < 1e-4 && (whole.1 - halves.1).abs() < 1e-2, "{whole:?} {halves:?}");
    }

    #[test]
    fn a_modal_reopened_while_closing_turns_round_where_it_is() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let spec = Spec::of(Motion::Modal, Order::Foreground, Rect::from_center_size(screen.center(), egui::vec2(400.0, 300.0)), screen, false);
        // Closed halfway, then opened again: no jump back to nothing.
        let (x, v, _) = spec.sample(false, (1.0, 0.0), 0.05);
        assert!(x > 0.2 && x < 0.9 && v < 0.0, "{x} {v}");
        let (back, _, _) = spec.sample(true, (x, v), 0.0);
        assert!((back - x).abs() < 1e-5);
        assert!(spec.sample(true, (x, v), LONGEST).2);
    }

    /// One frame of the main window, with a second window drawn inside it
    /// first, as the popped-out voice chat is.
    fn two_windows(ctx: &egui::Context, time: f64, mut second: Option<&mut dyn FnMut(&egui::Context)>, mut main: impl FnMut(&egui::Context)) {
        let input = move |id| egui::RawInput {
            viewport_id: id,
            viewports: [(id, Default::default())].into_iter().collect(),
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
            time: Some(time),
            ..Default::default()
        };
        ctx.set_embed_viewports(false);
        egui::Context::set_immediate_viewport_renderer(move |ctx, mut window| {
            let _ = ctx.run(input(window.ids.this), |ctx| (window.viewport_ui_cb)(ctx));
        });
        let _ = ctx.run(input(egui::ViewportId::ROOT), |ctx| {
            if let Some(second) = second.as_deref_mut() {
                ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("second"), Default::default(), |ctx, _| {
                    assert_ne!(ctx.viewport_id(), egui::ViewportId::ROOT);
                    second(ctx);
                });
            }
            main(ctx);
        });
    }

    #[test]
    fn motion_carries_over_to_a_second_window_and_back() {
        let ctx = egui::Context::default();
        let (tile, seen) = (egui::Id::new("tile"), egui::Id::new("seen"));
        let to = Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(50.0, 50.0));
        // How many frames ago the tile was drawn, and how far it has arrived.
        let mut log = Vec::new();
        let mut frame = |i: u32, second: bool| {
            let mut draw = |ctx: &egui::Context| {
                let age = drawn(ctx, tile).map(|(_, age)| age);
                moved(ctx, tile, to, None);
                log.push((age, appear(ctx, seen, 0.2, EASE_OUT, true)));
            };
            let time = f64::from(i) * 0.1;
            if second {
                two_windows(&ctx, time, Some(&mut draw), |_| {});
            } else {
                two_windows(&ctx, time, None, draw);
            }
        };
        // Popped out after a while (its own pass count starts at 0), then back.
        for i in 0..10 {
            frame(i, (5..8).contains(&i));
        }
        assert_eq!(log[0], (None, 0.0));
        assert!(log[1..].iter().all(|(age, _)| *age == Some(1)), "{log:?}");
        assert!(log[3..].iter().all(|(_, arrived)| *arrived == 1.0), "{log:?}");
    }

    #[test]
    fn each_window_eases_its_own_popups() {
        let ctx = egui::Context::default();
        let popup = |name: &'static str| {
            move |ctx: &egui::Context, open: bool| {
                if open {
                    egui::Area::new(egui::Id::new(name)).order(Order::Foreground).fixed_pos(egui::pos2(20.0, 20.0)).show(ctx, |ui| ui.label("menu"));
                }
                end_frame(ctx);
            }
        };
        let (mine, theirs) = (popup("main_menu"), popup("second_menu"));
        let second = egui::ViewportId::from_hash_of("second");
        // (Open, on their way out) in the main window and the second one.
        let counts = || {
            STATE.with(|s| {
                let s = s.borrow();
                [egui::ViewportId::ROOT, second].map(|id| s.get(&id).map_or((0, 0), |s| (s.open.len(), s.ghosts.len())))
            })
        };
        let run = |i: u32, theirs_open: bool| two_windows(&ctx, f64::from(i) * 0.01, Some(&mut |ctx: &egui::Context| theirs(ctx, theirs_open)), |ctx| mine(ctx, true));
        for i in 0..5 {
            run(i, true);
        }
        assert_eq!(counts(), [(1, 0), (1, 0)]);
        run(5, false);
        assert_eq!(counts(), [(1, 0), (0, 1)]);
        // Closed with a menu open: it doesn't fade out when the window is back.
        run(6, true);
        for i in 7..9 {
            two_windows(&ctx, f64::from(i) * 0.01, None, |ctx| mine(ctx, true));
        }
        run(9, false);
        assert_eq!(counts(), [(1, 0), (0, 0)]);
    }

    #[test]
    fn scroll_areas_rubber_band_and_spring_back() {
        use egui::scroll_area::RUBBER_BAND;
        let _flag = super::RUBBER_BAND_TEST.lock().unwrap_or_else(|e| e.into_inner());
        // (rows, wrapped in an outer area that can still scroll up, flag) ->
        // the furthest the first row moved, where it ended, whether frames stopped.
        fn wheel_up(rows: usize, nested: bool, on: bool) -> (f32, f32, bool) {
            let ctx = egui::Context::default();
            let (mut furthest, mut last, mut still) = (0.0f32, 0.0, false);
            for frame in 0..200 {
                RUBBER_BAND.store(on, Relaxed);
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))),
                    time: Some(f64::from(frame) / 60.0),
                    ..Default::default()
                };
                // Once only: egui repaints after any frame that had an event.
                if frame == 0 {
                    input.events.push(egui::Event::PointerMoved(egui::pos2(20.0, 20.0)));
                }
                if frame == 5 {
                    input.events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, 60.0), modifiers: Default::default() });
                }
                let out = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let mut list = |ui: &mut egui::Ui| {
                            let out = egui::ScrollArea::vertical().max_height(100.0).show(ui, |ui| {
                                let top = ui.label("row").rect.top();
                                for _ in 1..rows {
                                    ui.label("row");
                                }
                                top
                            });
                            // How far the first row is from where the offset puts it.
                            last = out.inner - out.inner_rect.top() + out.state.offset.y;
                        };
                        if nested {
                            let mut outer = egui::ScrollArea::vertical().id_salt("outer");
                            if frame < 3 {
                                outer = outer.vertical_scroll_offset(70.0);
                            }
                            outer.show(ui, |ui| {
                                list(ui);
                                ui.allocate_space(egui::vec2(10.0, 600.0));
                            });
                        } else {
                            list(ui);
                        }
                    });
                });
                if frame >= 5 {
                    furthest = furthest.max(last);
                }
                still = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay == std::time::Duration::MAX;
            }
            (furthest, last, still)
        }
        let (furthest, last, still) = wheel_up(50, false, true);
        assert!(furthest > 5.0 && last.abs() < 0.5 && still, "{furthest} {last} {still}");
        for (rows, nested, on) in [(2, false, true), (50, false, false), (50, true, true)] {
            let (furthest, ..) = wheel_up(rows, nested, on);
            assert!(furthest.abs() < 0.5, "{rows} {nested} {on}: {furthest}");
        }
        RUBBER_BAND.store(false, Relaxed);
    }
}
