//! The small extras of motion: menu rows cascading in, a squash on playful
//! controls, the send plane's wind-up and an arc for diagonal travel. All of
//! it off with [`motion::enabled`], none of it delaying input.

use super::motion;
use eframe::egui::{self, emath::TSTransform, epaint::shape_transform::adjust_colors, layers::ShapeIdx, vec2, Color32, Pos2, Rect, Vec2};

const LINEAR: motion::Curve = [0.0, 0.0, 1.0, 1.0];

/// Stagger: 30 ms a row for the first 7, the rest with the 7th.
const STEP: f32 = 0.03;
const ROW_IN: f32 = 0.08;
const LAST: usize = 6;
const CASCADE: f32 = STEP * LAST as f32 + ROW_IN;
/// About a menu row's height: what sits in one band arrives together.
const BAND: f32 = 34.0;

/// How far row `i` is in, `t` seconds after its menu opened.
fn row_in(i: usize, t: f32) -> f32 {
    ((t - i.min(LAST) as f32 * STEP) / ROW_IN).clamp(0.0, 1.0)
}

/// Cascade in what `ui` painted since `from`, while the menu `id` is just
/// opened. Call it each frame, after the rows.
pub fn cascade(ui: &egui::Ui, id: egui::Id, from: ShapeIdx) {
    let p = motion::appear(ui.ctx(), id.with("cascade"), CASCADE, LINEAR, true);
    if p >= 1.0 {
        return;
    }
    let (t, top) = (p * CASCADE, ui.min_rect().top());
    ui.ctx().graphics_mut(|g| {
        let list = g.entry(ui.layer_id());
        for i in from.0..list.next_idx().0 {
            list.mutate_shape(ShapeIdx(i), |c| {
                let y = c.shape.visual_bounding_rect().center().y;
                if !y.is_finite() {
                    return;
                }
                let k = row_in(((y - top) / BAND).max(0.0) as usize, t);
                adjust_colors(&mut c.shape, move |col| {
                    if *col != Color32::PLACEHOLDER {
                        *col = col.gamma_multiply(k);
                    }
                });
                c.shape.transform(TSTransform::new(vec2(0.0, 4.0 * (1.0 - k)), 1.0));
            });
        }
    });
}

const SQUASH: f32 = 0.12;

/// Scale at `p` (0 to 1) of a squash: wider and shorter, then back.
fn squash_at(p: f32) -> Vec2 {
    let k = if p < 1.0 { 0.1 * (p * std::f32::consts::PI).sin() } else { 0.0 };
    vec2(1.0 + k, 1.0 - k)
}

/// `rect` squashed if `id` was just `clicked`. For shapes and icons, never text.
pub fn squash(ctx: &egui::Context, id: egui::Id, clicked: bool, rect: Rect) -> Rect {
    let id = id.with("squash");
    if clicked && motion::enabled() {
        motion::start(ctx, id);
    }
    Rect::from_center_size(rect.center(), rect.size() * squash_at(motion::timed(ctx, id, SQUASH, LINEAR)))
}

const WIND_UP: f32 = 0.08;
const FLY: f32 = 0.14;

/// Where the send plane is `p` (0 to 1) of the way through: back 2 px, then
/// off to 16 px, fading. (x offset, opacity)
fn plane_at(p: f32) -> (f32, f32) {
    let t = p * (WIND_UP + FLY);
    if t < WIND_UP {
        (-2.0 * (t / WIND_UP * std::f32::consts::FRAC_PI_2).sin(), 1.0)
    } else {
        let k = ((t - WIND_UP) / FLY).min(1.0).powi(2);
        (-2.0 + 18.0 * k, 1.0 - k)
    }
}

/// The send button's plane while it's flying off, if it is.
pub fn plane(ctx: &egui::Context, id: egui::Id, sent: bool) -> Option<(f32, f32)> {
    if sent && motion::enabled() {
        motion::start(ctx, id);
    }
    let p = motion::timed(ctx, id, WIND_UP + FLY, LINEAR);
    (p < 1.0).then(|| plane_at(p))
}

/// From `from` to `to` at `p`, bent when the trip is diagonal and over 40 px:
/// x leads, y follows.
pub fn arc(from: Pos2, to: Pos2, p: f32) -> Pos2 {
    let d = to - from;
    if d.length() <= 40.0 {
        return from + d * p;
    }
    from + vec2(d.x * p * (2.0 - p), d.y * p * p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_and_curves() {
        assert_eq!((row_in(0, 0.0), row_in(1, 0.03), row_in(0, 0.08)), (0.0, 0.0, 1.0));
        // Long menus: everything past the 7th arrives with it, all under 300 ms.
        assert_eq!(row_in(40, 0.2), row_in(LAST, 0.2));
        assert!(CASCADE < 0.3 && row_in(40, CASCADE) > 0.999);
        assert_eq!((squash_at(0.0), squash_at(1.0)), (vec2(1.0, 1.0), vec2(1.0, 1.0)));
        assert!((squash_at(0.5) - vec2(1.1, 0.9)).length() < 1e-5);
        assert!(plane_at(WIND_UP / (WIND_UP + FLY)).0 < -1.9);
        assert!((plane_at(1.0).0 - 16.0).abs() < 1e-4);
        let (a, b) = (Pos2::ZERO, Pos2::new(100.0, 100.0));
        assert_eq!((arc(a, b, 0.0), arc(a, b, 1.0), arc(a, b, 0.5)), (a, b, Pos2::new(75.0, 25.0)));
        assert_eq!(arc(a, Pos2::new(20.0, 20.0), 0.5), Pos2::new(10.0, 10.0));
    }
}
