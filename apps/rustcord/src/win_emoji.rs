//! Windows' own emoji (Segoe UI Emoji), as Discord on Windows shows them in
//! channel names, headers and titles. `winemoji://<hex code point>` is a
//! picture painted from the font's COLR glyph. Sequences (ZWJ, flags, skin
//! tones) and glyphs the font lacks stay Twemoji.

use eframe::egui::{
    self,
    load::{ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint},
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use tiny_skia::{BlendMode, Color, FillRule, GradientStop, Mask, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Point, Shader, SpreadMode, Transform};
use ttf_parser::{colr, Face, GlyphId, RgbaColor};

const SCHEME: &str = "winemoji://";
/// Picture side in pixels: a power of two, several times what's drawn, so
/// mipmaps shrink it cleanly.
const SIDE: u32 = 128;
/// The font units a picture covers (the art of most emoji is about 2050 wide).
const FRAME: f32 = 2112.0;
/// The vertical middle of that art, above the baseline.
const MIDDLE_Y: f32 = 718.0;

/// The picture's URL for an emoji, `None` when Twemoji should draw it.
pub fn url(seq: &str) -> Option<String> {
    let mut chars = seq.strip_suffix('\u{FE0F}').unwrap_or(seq).chars();
    let (c, None) = (chars.next()?, chars.next()) else { return None };
    picture(c).map(|_| format!("{SCHEME}{:x}", c as u32))
}

fn font() -> Option<&'static Face<'static>> {
    static MAP: OnceLock<Option<memmap2::Mmap>> = OnceLock::new();
    static FACE: OnceLock<Option<Face<'static>>> = OnceLock::new();
    FACE.get_or_init(|| {
        let map = MAP.get_or_init(|| {
            let file = std::fs::File::open(crate::style::windows_fonts().join("seguiemj.ttf")).ok()?;
            // SAFETY: an installed system font, not rewritten while in use.
            unsafe { memmap2::Mmap::map(&file) }.ok()
        });
        Face::parse(map.as_deref()?, 0).ok()
    })
    .as_ref()
}

/// Painted once per emoji and kept (64 KB each, a few ms to paint).
fn picture(c: char) -> Option<Arc<egui::ColorImage>> {
    static CACHE: Mutex<Option<HashMap<char, Option<Arc<egui::ColorImage>>>>> = Mutex::new(None);
    let mut cache = CACHE.lock().ok()?;
    cache.get_or_insert_with(Default::default).entry(c).or_insert_with(|| render(c).map(Arc::new)).clone()
}

fn render(c: char) -> Option<egui::ColorImage> {
    let face = font()?;
    let glyph = face.glyph_index(c)?;
    if !face.is_color_glyph(glyph) {
        return None;
    }
    let cx = f32::from(face.glyph_hor_advance(glyph)?) / 2.0;
    // A glyph reaching past the usual frame is shrunk to fit it.
    let mut bounds = Bounds { side: FRAME, cx };
    let black = RgbaColor::new(0, 0, 0, 255);
    face.paint_color_glyph(glyph, 0, black, &mut bounds)?;
    let scale = SIDE as f32 / bounds.side;
    let half = SIDE as f32 / 2.0;
    // Font units (y up) to pixels.
    let base = Transform::from_row(scale, 0.0, 0.0, -scale, half - cx * scale, half + MIDDLE_Y * scale);
    let mut canvas = Canvas { face, layers: vec![(Pixmap::new(SIDE, SIDE)?, BlendMode::SourceOver)], clips: Vec::new(), transforms: vec![base], outline: None, failed: false };
    face.paint_color_glyph(glyph, 0, black, &mut canvas)?;
    if canvas.failed || canvas.layers.len() != 1 {
        return None;
    }
    let (pixmap, _) = canvas.layers.pop()?;
    Some(egui::ColorImage::from_rgba_premultiplied([SIDE as usize; 2], pixmap.data()))
}

/// Reads a glyph's clip box, to size the frame.
struct Bounds {
    side: f32,
    cx: f32,
}

impl colr::Painter<'_> for Bounds {
    fn push_clip_box(&mut self, b: colr::ClipBox) {
        for half in [self.cx - b.x_min, b.x_max - self.cx, MIDDLE_Y - b.y_min, b.y_max - MIDDLE_Y] {
            self.side = self.side.max(half * 2.0);
        }
    }
    fn outline_glyph(&mut self, _: GlyphId) {}
    fn paint(&mut self, _: colr::Paint<'_>) {}
    fn push_clip(&mut self) {}
    fn pop_clip(&mut self) {}
    fn push_layer(&mut self, _: colr::CompositeMode) {}
    fn pop_layer(&mut self) {}
    fn push_transform(&mut self, _: ttf_parser::Transform) {}
    fn pop_transform(&mut self) {}
}

struct Canvas<'f> {
    face: &'f Face<'f>,
    layers: Vec<(Pixmap, BlendMode)>,
    clips: Vec<Mask>,
    transforms: Vec<Transform>,
    /// The last outline, until it becomes a clip (COLR v0 fills it directly).
    outline: Option<Path>,
    /// Something this can't paint: the whole emoji falls back to Twemoji.
    failed: bool,
}

struct Outline(PathBuilder);

impl ttf_parser::OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

impl Canvas<'_> {
    fn transform(&self) -> Transform {
        self.transforms.last().copied().unwrap_or_default()
    }

    fn clip(&mut self, path: Option<Path>) {
        let ts = self.transform();
        let mask = match (self.clips.last(), &path) {
            (Some(m), Some(p)) => {
                let mut m = m.clone();
                m.intersect_path(p, FillRule::Winding, true, ts);
                Some(m)
            }
            (None, Some(p)) => Mask::new(SIDE, SIDE).map(|mut m| {
                m.fill_path(p, FillRule::Winding, true, ts);
                m
            }),
            // An empty outline clips everything away.
            (_, None) => Mask::new(SIDE, SIDE),
        };
        self.clips.extend(mask);
    }
}

fn color(c: RgbaColor) -> Color {
    Color::from_rgba8(c.red, c.green, c.blue, c.alpha)
}

fn spread(e: colr::GradientExtend) -> SpreadMode {
    match e {
        colr::GradientExtend::Pad => SpreadMode::Pad,
        colr::GradientExtend::Repeat => SpreadMode::Repeat,
        colr::GradientExtend::Reflect => SpreadMode::Reflect,
    }
}

/// Stops sorted, with the offsets of the first and last.
fn sorted(stops: impl Iterator<Item = colr::ColorStop>) -> Option<(Vec<(f32, Color)>, f32, f32)> {
    let mut stops: Vec<(f32, Color)> = stops.map(|s| (s.stop_offset, color(s.color))).collect();
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (first, last) = (stops.first()?.0, stops.last()?.0);
    Some((stops, first, last))
}

/// tiny-skia keeps positions in 0..1, so the gradient's ends go on the first
/// and last stops (which may lie outside it).
fn linear(g: colr::LinearGradient<'_>, ts: Transform) -> Option<Shader<'static>> {
    let (stops, first, last) = sorted(g.stops(0, &[]))?;
    // The gradient runs from p0 at right angles to the line p0-p2.
    let (nx, ny) = (g.y2 - g.y0, g.x0 - g.x2);
    let k = ((g.x1 - g.x0) * nx + (g.y1 - g.y0) * ny) / (nx * nx + ny * ny);
    let (dx, dy) = (k * nx, k * ny);
    let span = (last - first).max(1e-4);
    let at = |t: f32| Point::from_xy(g.x0 + dx * t, g.y0 + dy * t);
    let stops = stops.into_iter().map(|(t, c)| GradientStop::new((t - first) / span, c)).collect();
    tiny_skia::LinearGradient::new(at(first), at(first + span), stops, spread(g.extend), ts)
}

/// COLR's two circles, as tiny-skia's point-to-circle gradient: the point is
/// where the circles' radius would be zero.
fn radial(g: colr::RadialGradient<'_>, ts: Transform) -> Option<Shader<'static>> {
    let (stops, first, last) = sorted(g.stops(0, &[]))?;
    let span = (last - first).max(1e-4);
    // The circles of the first and last stops.
    let circle = |t: f32| (g.x0 + (g.x1 - g.x0) * t, g.y0 + (g.y1 - g.y0) * t, (g.r0 + (g.r1 - g.r0) * t).max(0.0));
    let (mut a, mut b) = (circle(first), circle(first + span));
    let mut stops: Vec<(f32, Color)> = stops.into_iter().map(|(t, c)| ((t - first) / span, c)).collect();
    // The bigger circle outside.
    if a.2 > b.2 {
        std::mem::swap(&mut a, &mut b);
        stops = stops.into_iter().rev().map(|(t, c)| (1.0 - t, c)).collect();
    }
    if b.2 - a.2 < 1e-3 {
        return None;
    }
    let k = a.2 / (b.2 - a.2);
    let apex = Point::from_xy(a.0 - (b.0 - a.0) * k, a.1 - (b.1 - a.1) * k);
    let inner = a.2 / b.2;
    let stops = stops.into_iter().map(|(t, c)| GradientStop::new(inner + t * (1.0 - inner), c)).collect();
    tiny_skia::RadialGradient::new(apex, Point::from_xy(b.0, b.1), b.2, stops, spread(g.extend), ts)
}

impl<'f> colr::Painter<'f> for Canvas<'f> {
    fn outline_glyph(&mut self, glyph: GlyphId) {
        let mut outline = Outline(PathBuilder::new());
        self.outline = self.face.outline_glyph(glyph, &mut outline).and_then(|_| outline.0.finish());
    }

    fn paint(&mut self, paint: colr::Paint<'f>) {
        let ts = self.transform();
        // (COLR v0: no clip was pushed for the outline.)
        let v0 = self.outline.take();
        let had_v0 = v0.is_some();
        if had_v0 {
            self.clip(v0);
        }
        let shader = match paint {
            colr::Paint::Solid(c) => Some(Shader::SolidColor(color(c))),
            colr::Paint::LinearGradient(g) => linear(g, ts),
            colr::Paint::RadialGradient(g) => radial(g, ts),
            // tiny-skia has no sweep gradient.
            colr::Paint::SweepGradient(_) => None,
        };
        match (shader, self.layers.last_mut(), tiny_skia::Rect::from_xywh(0.0, 0.0, SIDE as f32, SIDE as f32)) {
            (Some(shader), Some((layer, _)), Some(all)) => {
                layer.fill_rect(all, &Paint { shader, ..Paint::default() }, Transform::identity(), self.clips.last());
            }
            _ => self.failed = true,
        }
        if had_v0 {
            self.clips.pop();
        }
    }

    fn push_clip(&mut self) {
        let path = self.outline.take();
        self.clip(path);
    }

    fn push_clip_box(&mut self, b: colr::ClipBox) {
        let path = tiny_skia::Rect::from_ltrb(b.x_min, b.y_min, b.x_max, b.y_max).map(PathBuilder::from_rect);
        self.clip(path);
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn push_layer(&mut self, mode: colr::CompositeMode) {
        use colr::CompositeMode as C;
        let mode = match mode {
            C::Clear => BlendMode::Clear,
            C::Source => BlendMode::Source,
            C::Destination => BlendMode::Destination,
            C::SourceOver => BlendMode::SourceOver,
            C::DestinationOver => BlendMode::DestinationOver,
            C::SourceIn => BlendMode::SourceIn,
            C::DestinationIn => BlendMode::DestinationIn,
            C::SourceOut => BlendMode::SourceOut,
            C::DestinationOut => BlendMode::DestinationOut,
            C::SourceAtop => BlendMode::SourceAtop,
            C::DestinationAtop => BlendMode::DestinationAtop,
            C::Xor => BlendMode::Xor,
            C::Plus => BlendMode::Plus,
            C::Screen => BlendMode::Screen,
            C::Overlay => BlendMode::Overlay,
            C::Darken => BlendMode::Darken,
            C::Lighten => BlendMode::Lighten,
            C::ColorDodge => BlendMode::ColorDodge,
            C::ColorBurn => BlendMode::ColorBurn,
            C::HardLight => BlendMode::HardLight,
            C::SoftLight => BlendMode::SoftLight,
            C::Difference => BlendMode::Difference,
            C::Exclusion => BlendMode::Exclusion,
            C::Multiply => BlendMode::Multiply,
            C::Hue => BlendMode::Hue,
            C::Saturation => BlendMode::Saturation,
            C::Color => BlendMode::Color,
            C::Luminosity => BlendMode::Luminosity,
        };
        match Pixmap::new(SIDE, SIDE) {
            Some(layer) => self.layers.push((layer, mode)),
            None => self.failed = true,
        }
    }

    fn pop_layer(&mut self) {
        let Some((top, blend_mode)) = self.layers.pop() else { return };
        if let Some((below, _)) = self.layers.last_mut() {
            below.draw_pixmap(0, 0, top.as_ref(), &PixmapPaint { blend_mode, ..PixmapPaint::default() }, Transform::identity(), None);
        }
    }

    fn push_transform(&mut self, t: ttf_parser::Transform) {
        self.transforms.push(self.transform().pre_concat(Transform::from_row(t.a, t.b, t.c, t.d, t.e, t.f)));
    }

    fn pop_transform(&mut self) {
        self.transforms.pop();
    }
}

pub struct WinEmoji;

impl WinEmoji {
    pub fn install(ctx: &egui::Context) {
        ctx.add_image_loader(Arc::new(Self));
    }
}

impl ImageLoader for WinEmoji {
    fn id(&self) -> &str {
        egui::generate_loader_id!(WinEmoji)
    }

    fn load(&self, _: &egui::Context, uri: &str, _: SizeHint) -> ImageLoadResult {
        let hex = uri.strip_prefix(SCHEME).ok_or(LoadError::NotSupported)?;
        let c = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
        let image = c.and_then(picture).ok_or_else(|| LoadError::Loading("no such emoji".into()))?;
        Ok(ImagePoll::Ready { image })
    }

    // shortcut: pictures are kept for the run (at most ~90 MB were every one
    // of the font's shown); free them here if that ever matters.
    fn forget(&self, _: &str) {}

    fn forget_all(&self) {}

    fn byte_size(&self) -> usize {
        0
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_a_folder() {
        assert_eq!(super::url("📁").as_deref(), Some("winemoji://1f4c1"));
        let image = super::picture('📁').unwrap();
        assert!(image.pixels.iter().filter(|p| p.a() > 0).count() > 1000);
        assert_eq!(super::url("👨\u{200D}💻"), None);
    }
}
