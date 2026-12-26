//! What plays behind the voice call view and lobby (Settings → Appearance →
//! Voice Background): one vertex-coloured mesh per frame. It moves at most 30
//! times a second, only with "Animate background" on and while RustCord is in
//! front and on screen; it stands still with animations off or Reduced Motion.

use eframe::egui::{self, pos2, vec2, Color32, Mesh, Pos2, Rect, Vec2};
use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::time::Duration;

const FRAME: Duration = Duration::from_millis(33);
/// The brightest a background colour gets (relative luminance): white text
/// keeps 4.5:1 on it.
const MAX_LUMINANCE: f32 = 0.182;

pub type Colors = [[u8; 3]; 3];

pub struct Style {
    pub id: &'static str,
    pub name: &'static str,
    pub defaults: Colors,
    /// How many of the three colours it uses.
    pub count: usize,
}

/// The first is the default.
pub const STYLES: [Style; 6] = [
    Style { id: "solid", name: "Solid", defaults: [[0, 0, 0]; 3], count: 1 },
    Style { id: "discord", name: "Discord", defaults: [[0, 0, 0], [0x17, 0x17, 0x4f], [0x63, 0x50, 0xc4]], count: 3 },
    Style { id: "mesh", name: "Mesh", defaults: [[0x58, 0x65, 0xf2], [0x8b, 0x5c, 0xf6], [0xec, 0x48, 0xbd]], count: 3 },
    Style { id: "aurora", name: "Aurora", defaults: [[0x22, 0xc5, 0x5e], [0x06, 0xb6, 0xd4], [0x8b, 0x5c, 0xf6]], count: 3 },
    Style { id: "waves", name: "Waves", defaults: [[0x1e, 0x3a, 0x8a], [0x58, 0x65, 0xf2], [0x06, 0xb6, 0xd4]], count: 3 },
    Style { id: "stars", name: "Stars", defaults: [[0x02, 0x03, 0x0a], [0x14, 0x1a, 0x3c], [0xff, 0xff, 0xff]], count: 3 },
];

/// The choice kept in `LocalPrefs`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct VoiceBackground {
    /// A [`STYLES`] id (empty or unknown: the first).
    pub style: String,
    /// Your colours, by style id; a style not listed has its defaults.
    pub colors: BTreeMap<String, Colors>,
    /// Off: a still frame of the style.
    pub animate: bool,
}

impl VoiceBackground {
    pub fn style(&self) -> &'static Style {
        STYLES.iter().find(|s| s.id == self.style).unwrap_or(&STYLES[0])
    }

    /// Whether what's behind a call moves (a solid colour has nothing to).
    pub fn animates(&self) -> bool {
        self.animate && self.style().id != "solid"
    }

    pub fn colors_of(&self, style: &Style) -> Colors {
        self.colors.get(style.id).copied().unwrap_or(style.defaults)
    }
}

/// The animation's clock in seconds, asking for the next frame while it may
/// move. Call it only while something that uses it is on screen.
pub fn time(ctx: &egui::Context, animate: bool, hidden: bool) -> f32 {
    // (Per window: a minimised one stops its clock.)
    let id = egui::Id::new(("call_backdrop_clock", ctx.viewport_id()));
    let (now, minimized) = ctx.input(|i| (i.time, i.viewport().minimized == Some(true)));
    let moving = crate::rgb::moves(animate && super::animating() && super::motion::enabled(), minimized, hidden);
    let (mut t, last) = ctx.data(|d| d.get_temp::<(f64, Option<f64>)>(id)).unwrap_or_default();
    if moving {
        t += last.map_or(0.0, |l| (now - l).clamp(0.0, 0.1));
        ctx.request_repaint_after(FRAME);
    }
    ctx.data_mut(|d| d.insert_temp(id, (t, moving.then_some(now))));
    t as f32
}

pub fn paint(p: &egui::Painter, rect: Rect, style: &Style, colors: Colors, time: f32) {
    p.with_clip_rect(rect.intersect(p.clip_rect())).add(egui::Shape::mesh(mesh(rect, style.id, colors, time)));
}

fn linear(v: u8) -> f32 {
    let v = f32::from(v) / 255.0;
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn luminance([r, g, b]: [u8; 3]) -> f32 {
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// `c`, darkened until white text reads on it.
fn readable(c: [u8; 3]) -> Color32 {
    let l = luminance(c);
    let [r, g, b] = if l <= MAX_LUMINANCE {
        c
    } else {
        c.map(|v| {
            let v = linear(v) * MAX_LUMINANCE / l;
            let s = if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
            (s * 255.0) as u8
        })
    };
    Color32::from_rgb(r, g, b)
}

/// Rows of vertices, joined into triangles (all rows the same length).
fn grid(m: &mut Mesh, rows: &[Vec<(Pos2, Color32)>]) {
    let base = m.vertices.len() as u32;
    let n = rows[0].len() as u32;
    for &(p, c) in rows.iter().flatten() {
        m.colored_vertex(p, c);
    }
    for r in 0..rows.len() as u32 - 1 {
        for i in 0..n - 1 {
            let a = base + r * n + i;
            m.add_triangle(a, a + 1, a + n);
            m.add_triangle(a + 1, a + n + 1, a + n);
        }
    }
}

/// A top-to-bottom gradient over `rect`: (how far down, colour).
fn vertical(m: &mut Mesh, rect: Rect, stops: &[(f32, Color32)]) {
    let rows: Vec<_> = stops
        .iter()
        .map(|&(at, c)| {
            let y = rect.top() + at * rect.height();
            vec![(pos2(rect.left(), y), c), (pos2(rect.right(), y), c)]
        })
        .collect();
    grid(m, &rows);
}

/// A soft ellipse of light, fading to nothing at its rim.
fn glow(m: &mut Mesh, center: Pos2, radius: Vec2, color: Color32, strength: f32) {
    const SIDES: usize = 32;
    let rows: Vec<_> = [(0.0, 1.0), (0.35, 0.72), (0.68, 0.26), (1.0, 0.0)]
        .iter()
        .map(|&(r, a)| {
            let c = color.gamma_multiply(a * strength);
            (0..=SIDES)
                .map(|i| {
                    let (sin, cos) = (i as f32 / SIDES as f32 * TAU).sin_cos();
                    (center + vec2(cos * radius.x, sin * radius.y) * r, c)
                })
                .collect()
        })
        .collect();
    grid(m, &rows);
}

/// Somewhere in 0–1, the same for the same `n` every time.
fn scatter(n: u32) -> f32 {
    let x = n.wrapping_mul(2_654_435_761) ^ 0x9e37_79b9;
    let x = (x ^ (x >> 15)).wrapping_mul(2_246_822_519);
    (x >> 8) as f32 / (1u32 << 24) as f32
}

fn mesh(rect: Rect, style: &str, colors: Colors, t: f32) -> Mesh {
    const COLUMNS: usize = 32;
    let mut m = Mesh::default();
    let [a, b, c] = colors.map(readable);
    let (w, h) = (rect.width(), rect.height());
    let at = |x: f32, y: f32| pos2(rect.left() + x * w, rect.top() + y * h);
    match style {
        "mesh" => {
            vertical(&mut m, rect, &[(0.0, Color32::from_rgb(0x0a, 0x0d, 0x3a)), (1.0, Color32::from_rgb(0x0a, 0x0d, 0x3a))]);
            for (i, (color, x, y)) in [(a, 0.25, 0.3), (b, 0.75, 0.35), (c, 0.6, 0.8), (a, 0.2, 0.85)].into_iter().enumerate() {
                let k = i as f32 * 1.7;
                let center = at(x + 0.16 * (t * 0.13 + k).sin(), y + 0.16 * (t * 0.17 + k * 2.0).cos());
                glow(&mut m, center, vec2(w * 0.5, h * 0.62), color, 0.9);
            }
        }
        "aurora" => {
            vertical(&mut m, rect, &[(0.0, Color32::from_rgb(3, 5, 14)), (1.0, Color32::from_rgb(8, 14, 30))]);
            for (i, color) in [a, b, c].into_iter().enumerate() {
                let k = i as f32 * 2.1;
                let mut rows = vec![Vec::new(), Vec::new(), Vec::new()];
                for j in 0..=COLUMNS {
                    let x = j as f32 / COLUMNS as f32;
                    let y = 0.3 + 0.16 * i as f32 + 0.08 * (x * 5.0 + t * 0.25 + k).sin() + 0.04 * (x * 11.0 - t * 0.4 + k).sin();
                    let strength = 0.55 + 0.25 * (x * 7.0 + t * 0.3 + k).sin();
                    rows[0].push((at(x, y - 0.3), Color32::TRANSPARENT));
                    rows[1].push((at(x, y), color.gamma_multiply(strength)));
                    rows[2].push((at(x, y + 0.14), Color32::TRANSPARENT));
                }
                grid(&mut m, &rows);
            }
        }
        "waves" => {
            vertical(&mut m, rect, &[(0.0, Color32::from_rgb(3, 5, 16)), (1.0, Color32::from_rgb(10, 16, 44))]);
            for (i, color) in [a, b, c].into_iter().enumerate() {
                let k = i as f32;
                let mut rows = vec![Vec::new(), Vec::new()];
                for j in 0..=COLUMNS {
                    let x = j as f32 / COLUMNS as f32;
                    let y = 0.6 + 0.11 * k + 0.05 * (x * (6.0 + k) + t * (0.5 - 0.12 * k) + k * 2.0).sin();
                    rows[0].push((at(x, y), color.gamma_multiply(0.6)));
                    rows[1].push((at(x, 1.0), color.gamma_multiply(0.3)));
                }
                grid(&mut m, &rows);
            }
        }
        "stars" => {
            vertical(&mut m, rect, &[(0.0, a), (1.0, b)]);
            let [r, g, bl] = colors[2];
            let star = Color32::from_rgb(r, g, bl);
            for i in 0..90_u32 {
                let x = (scatter(i * 4) + t * 0.004 * (0.3 + scatter(i * 4 + 3))).fract();
                let center = at(x, scatter(i * 4 + 1));
                let size = 0.7 + 1.3 * scatter(i * 4 + 2).powi(3);
                let color = star.gamma_multiply(0.45 + 0.35 * (t * (0.4 + scatter(i * 4 + 3)) + i as f32).sin());
                let base = m.vertices.len() as u32;
                for d in [vec2(0.0, -size), vec2(size, 0.0), vec2(0.0, size), vec2(-size, 0.0)] {
                    m.colored_vertex(center + d, color);
                }
                m.add_triangle(base, base + 1, base + 2);
                m.add_triangle(base, base + 2, base + 3);
            }
        }
        "solid" => vertical(&mut m, rect, &[(0.0, a), (1.0, a)]),
        // Discord's: dark at the top, the middle colour below it, and light
        // rising from the bottom centre.
        _ => {
            vertical(&mut m, rect, &[(0.0, a), (0.15, a), (0.6, b), (1.0, b)]);
            let drift = vec2((t * 0.11).sin() * 0.05 * w, (t * 0.17).sin() * 0.03 * h);
            let violet = c.lerp_to_gamma(readable([0xb0, 0x48, 0xa8]), 0.5);
            glow(&mut m, at(0.5, 1.08) + drift, vec2(w * 0.68, h * 0.8), c, 1.0);
            glow(&mut m, at(0.5, 0.76) - drift, vec2(w * 0.34, h * 0.36), violet, 0.6);
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_stay_readable_and_geometry_stays_small() {
        for c in [[255, 255, 255], [255, 255, 0], [0, 255, 0], [0xec, 0x48, 0xbd], [0, 0, 0]] {
            let r = readable(c);
            assert!(1.05 / (luminance([r.r(), r.g(), r.b()]) + 0.05) >= 4.5, "{c:?} -> {r:?}");
        }
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(1280.0, 720.0));
        for s in &STYLES {
            for t in [0.0, 17.5, 100_000.0] {
                let m = mesh(rect, s.id, [[255; 3]; 3], t);
                assert!(m.is_valid() && m.vertices.len() < 1200, "{} {}", s.id, m.vertices.len());
                assert!(m.vertices.iter().all(|v| v.pos.x.is_finite() && v.pos.y.is_finite()), "{}", s.id);
            }
        }
        assert!((0..400).all(|i| (0.0..1.0).contains(&scatter(i))));
    }

    #[test]
    fn prefs_default_and_roundtrip() {
        let old: crate::features::LocalPrefs = serde_json::from_str(r#"{"zoom":1.1}"#).unwrap();
        assert_eq!(old.voice_background.style().id, "solid");
        assert_eq!(old.voice_background.colors_of(old.voice_background.style())[0], [0, 0, 0]);
        assert!(!old.voice_background.animates());
        let mut prefs = crate::features::LocalPrefs::default();
        prefs.voice_background.style = "waves".into();
        prefs.voice_background.colors.insert("waves".into(), [[1, 2, 3]; 3]);
        let back: crate::features::LocalPrefs = serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        let chosen = back.voice_background.style();
        assert_eq!(chosen.id, "waves");
        assert_eq!(back.voice_background.colors_of(chosen), [[1, 2, 3]; 3]);
        assert_eq!(back.voice_background.colors_of(&STYLES[0]), STYLES[0].defaults);
    }
}
