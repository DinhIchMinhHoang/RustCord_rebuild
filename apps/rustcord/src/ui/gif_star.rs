//! Discord's star for favouriting a GIF from a message: its web client's GIF
//! favourite button (module 439401) and the rules behind it (modules 343552,
//! 371803, 373570, 497685 and 679164), read 2026-12-16.
//!
//! Hovering a GIF embed (Tenor, Giphy, Klipy…) or an animated picture, sent
//! as a file or shown by an embed, brings the star into its top-left corner
//! (Discord's `.imageAccessory`, 6 px in): it fades in and drops 16 px into
//! place. A click adds the GIF to the account's favourites, or takes it out,
//! through the same frecency settings the GIF picker uses
//! (`expression_favorites`), so the picker shows the change at once.
//!
//! Only the media under the pointer is looked at: nothing is worked out or
//! drawn for the others.

use super::chat::UiAction;
use crate::app::RustCord;
use crate::i18n::tr;
use crate::style::{icon, icon_font};
use discord::model::{Attachment, EmbedMedia};
use discord::settings_proto::FavoriteGif;
use eframe::egui::{self, emath::TSTransform, vec2, Color32, CursorIcon, Painter, Pos2, Rect, Sense, Stroke, Ui};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use url::Url;

/// Discord's `--yellow-300`: the star when hovered, and on a favourite.
const YELLOW: Color32 = Color32::from_rgb(0xfd, 0xb8, 0x33);
/// Discord's GIF formats.
const IMAGE: u32 = 1;
const VIDEO: u32 = 2;
/// An attachment's or embed picture's flag for "animated".
const ANIMATED: u64 = 32;
/// The star: a 20 px icon in 6 px of padding, 6 px in from the corner.
const SIZE: f32 = 32.0;
const INSET: f32 = 6.0;
/// The way in (and out): opacity in 0.1 s, the 16 px drop in 0.2 s.
const FADE: f32 = 0.1;
const DROP: f32 = 0.2;
const DROP_PX: f32 = 16.0;
/// After a click, Discord's 0.5 s pulse: a ring (0.45 s) and a bounce (0.4 s).
const PULSE: f32 = 0.5;
/// After a GIF becomes a favourite, the composer's GIF button pulses
/// (0.6 s) and, while there are at most two favourites, says so for 2 s.
const BUTTON_PULSE: f32 = 0.6;
const BUTTON_NOTE: f32 = 2.0;

/// What Discord's star is given for a GIF: the link that keys the
/// favourite, the media to show for it, and its size.
#[derive(Clone, Debug, PartialEq)]
pub struct StarGif {
    pub url: String,
    pub src: String,
    /// Klipy's GIF, kept in place of its video.
    pub gif_src: Option<String>,
    /// 1 image, 2 video.
    pub format: u32,
    pub width: u32,
    pub height: u32,
}

impl StarGif {
    /// A picture sent as a file (module 371803): one whose size is known
    /// and that is animated (flagged so, or a GIF by name).
    pub fn of_attachment(a: &Attachment) -> Option<Self> {
        let (Some(width), Some(height)) = (a.width, a.height) else { return None };
        let proxy = if a.proxy_url.is_empty() { &a.url } else { &a.proxy_url };
        let animated = a.flags & ANIMATED != 0;
        // (Not one still being sent.)
        if !a.is_image() || !proxy.starts_with("http") || !is_animated(proxy, animated) {
            return None;
        }
        Some(Self { url: a.url.clone(), src: proxied_src(proxy, animated), gif_src: None, format: IMAGE, width, height })
    }

    /// A GIF embed (`gifv`): it always has a star, keyed by the embed's link.
    pub fn of_gifv(e: &discord::model::Embed, image: Option<&EmbedMedia>) -> Option<Self> {
        Self::of_embed(e.url.as_deref(), image, e.video.as_ref(), e.thumbnail.as_ref(), e.provider.as_ref().map(|p| p.name.as_str()))
    }

    /// An embed's picture, on its own or in a gallery: only an animated one
    /// has a star, keyed by the picture's link.
    pub fn of_picture(img: &EmbedMedia) -> Option<Self> {
        let named = if img.url.is_empty() { img.proxy_url.as_deref().unwrap_or_default() } else { &img.url };
        if !is_animated(named, img.flags & ANIMATED != 0) {
            return None;
        }
        Self::of_embed(Some(&img.url), Some(img), None, None, None)
    }

    /// An embed's media (module 343552): the picture comes before the video;
    /// `link` keys it, falling back to the media's own address.
    fn of_embed(link: Option<&str>, image: Option<&EmbedMedia>, video: Option<&EmbedMedia>, thumbnail: Option<&EmbedMedia>, provider: Option<&str>) -> Option<Self> {
        let media = image.or(video)?;
        let proxy = media.proxy_url.as_deref().filter(|p| !p.is_empty());
        let shown = proxy.unwrap_or(&media.url);
        let src = match image {
            Some(i) => proxied_src(shown, i.flags & ANIMATED != 0),
            None => shown.to_string(),
        };
        let gif_src = thumbnail.filter(|_| provider == Some("Klipy")).map(|t| t.proxy_url.clone().filter(|p| !p.is_empty()).unwrap_or_else(|| t.url.clone()));
        let url = link.filter(|l| !l.is_empty()).or(proxy).unwrap_or(&media.url).to_string();
        let format = if video.is_some() { VIDEO } else { IMAGE };
        Some(Self { url, src, gif_src, format, width: media.width.unwrap_or(0), height: media.height.unwrap_or(0) })
    }

    /// The favourite it becomes (Discord's store, module 497685): keyed by
    /// [`favourite_key`]; Klipy's GIF in place of its video; a picture on
    /// Discord's image proxy or CDN kept as an animated WebP.
    pub fn favourite(&self) -> FavoriteGif {
        let on_discord = Url::parse(&self.src).is_ok_and(|u| on_image_proxy(&u) || is_attachment(&u));
        let gif_src = self.gif_src.as_deref().filter(|g| !g.is_empty());
        let src = match gif_src {
            Some(g) if on_discord || (has_ext(&self.src, &["mp4", "webm"], b"?") && g != self.src) => g,
            _ => &self.src,
        };
        let mut src = if on_discord && has_ext(src, &["webp", "avif", "gif"], b"?") { animated_webp(src) } else { src.to_string() };
        if src.starts_with("//") {
            src.insert_str(0, "https:");
        }
        let format = if has_ext(&src, &["webp", "avif", "gif"], b"?") { IMAGE } else { self.format };
        FavoriteGif { url: favourite_key(&self.url), src, format, width: self.width, height: self.height, order: 0 }
    }
}

/// Discord's key for a favourite GIF (module 497685): an attachment's link
/// without its signature (`ex`, `is`, `hm`), which changes each time Discord
/// signs it again; any other link as it is.
pub fn favourite_key(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut u) if is_attachment(&u) => {
            edit_query(&mut u, |q| q.retain(|(k, _)| !matches!(k.as_str(), "ex" | "is" | "hm")));
            u.into()
        }
        _ => url.to_string(),
    }
}

/// Discord's test for an animated picture (module 373570): flagged so, or a
/// GIF by name.
fn is_animated(url: &str, flagged: bool) -> bool {
    flagged || has_ext(url, &["gif"], b"?#")
}

/// Whether `s` has `.ext` (one of `exts`, any case) at its end or just
/// before one of `stops`, anywhere in it, as Discord's patterns look.
fn has_ext(s: &str, exts: &[&str], stops: &[u8]) -> bool {
    let b = s.as_bytes();
    (0..b.len()).filter(|&i| b[i] == b'.').any(|i| {
        exts.iter().any(|ext| {
            let end = i + 1 + ext.len();
            b.get(i + 1..end).is_some_and(|x| x.eq_ignore_ascii_case(ext.as_bytes())) && b.get(end).is_none_or(|c| stops.contains(c))
        })
    })
}

/// Discord's CDN or media proxy (module 679164): `cdn.discordapp.com`,
/// `media.discordapp.net`, a subdomain of either, or a sibling such as
/// `media-2.discordapp.net`.
fn discord_media_host(host: &str) -> bool {
    ["cdn.discordapp.com", "media.discordapp.net"].iter().any(|t| {
        if host == *t || host.strip_suffix(t).is_some_and(|p| p.ends_with('.')) {
            return true;
        }
        let (Some((label, rest)), Some((t_label, t_rest))) = (host.split_once('.'), t.split_once('.')) else { return false };
        rest == t_rest && label.len() > t_label.len() + 1 && label.starts_with(t_label) && label.as_bytes()[t_label.len()] == b'-'
    })
}

/// A file sent on Discord, on its CDN or media proxy.
fn is_attachment(u: &Url) -> bool {
    u.host_str().is_some_and(discord_media_host) && ["/attachments/", "/ephemeral-attachments/"].iter().any(|p| u.path().starts_with(p))
}

/// A picture Discord's image proxy fetched from another site (module 534573).
fn on_image_proxy(u: &Url) -> bool {
    matches!(u.host_str(), Some("images-ext-1.discordapp.net" | "images-ext-2.discordapp.net")) && u.path().starts_with("/external/")
}

/// An animated picture on Discord's image proxy or CDN, asked for as an
/// animated WebP (modules 343552 and 373570); a GIF stays as it is.
fn proxied_src(src: &str, animated: bool) -> String {
    match Url::parse(src) {
        Ok(mut u) if animated && (on_image_proxy(&u) || is_attachment(&u)) && !has_ext(u.path(), &["gif"], b"") => {
            let webp = has_ext(u.path(), &["webp"], b"");
            edit_query(&mut u, |q| {
                if !webp {
                    set_param(q, "format", "webp");
                }
                set_param(q, "animated", "true");
            });
            u.into()
        }
        _ => src.to_string(),
    }
}

/// How Discord's store keeps a picture from its image proxy or CDN: a GIF
/// or AVIF as WebP, and those and a WebP animated.
fn animated_webp(src: &str) -> String {
    let Ok(mut u) = Url::parse(src) else { return src.to_string() };
    let path = u.path().to_ascii_lowercase();
    let convert = path.ends_with(".avif") || path.ends_with(".gif");
    if !convert && !path.ends_with(".webp") {
        return src.to_string();
    }
    edit_query(&mut u, |q| {
        if convert {
            set_param(q, "format", "webp");
        }
        set_param(q, "animated", "true");
    });
    u.into()
}

/// `u`'s query changed by `edit`, written back the way a browser's
/// `URLSearchParams` writes it (with no `?` once it's empty).
fn edit_query(u: &mut Url, edit: impl FnOnce(&mut Vec<(String, String)>)) {
    let mut pairs: Vec<(String, String)> = u.query_pairs().into_owned().collect();
    edit(&mut pairs);
    if pairs.is_empty() {
        u.set_query(None);
    } else {
        let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(&pairs).finish();
        u.set_query(Some(&query));
    }
}

/// `URLSearchParams.set`: the first `name` takes `value` and any others go,
/// or it's added at the end.
fn set_param(pairs: &mut Vec<(String, String)>, name: &str, value: &str) {
    match pairs.iter().position(|(k, _)| k == name) {
        Some(i) => {
            pairs[i].1 = value.to_string();
            let mut first = true;
            pairs.retain(|(k, _)| k != name || std::mem::replace(&mut first, false));
        }
        None => pairs.push((name.to_string(), value.to_string())),
    }
}

/// The media under the pointer, and how far its star has come in.
struct Hovered {
    media: egui::Id,
    /// What a click favourites (None: this media has no star), worked out
    /// once when the pointer arrived.
    gif: Option<Rc<FavoriteGif>>,
    /// The fade and the drop, 0 (out) to 1 (in), as of `at`.
    fade: f32,
    drop: f32,
    at: f64,
    /// When the star was last clicked.
    clicked: Option<f64>,
}

thread_local! {
    static HOVERED: RefCell<Option<Hovered>> = const { RefCell::new(None) };
    /// When a GIF last became a favourite.
    static ADDED: Cell<Option<f64>> = const { Cell::new(None) };
}

impl RustCord {
    /// The star over a GIF in a message: `media` is its picture, `id` names
    /// that picture on screen, and `gif` says what it favourites (asked only
    /// once the pointer is on it).
    pub(super) fn gif_star(&self, ui: &Ui, media: Rect, id: egui::Id, gif: impl FnOnce() -> Option<StarGif>, actions: &mut Vec<UiAction>) {
        let inside = ui.rect_contains_pointer(media);
        let now = ui.input(|i| i.time);
        let Some((fav, fade, drop, clicked)) = HOVERED.with_borrow_mut(|slot| {
            if inside && slot.as_ref().is_none_or(|h| h.media != id) {
                let gif = gif().map(|g| Rc::new(g.favourite()));
                if gif.is_some() {
                    actions.push(UiAction::LoadFavoriteGifs);
                }
                *slot = Some(Hovered { media: id, gif, fade: 0.0, drop: 0.0, at: now, clicked: None });
            }
            let h = slot.as_mut().filter(|h| h.media == id)?;
            let dt = (now - h.at) as f32;
            h.at = now;
            let step = |p: f32, secs: f32| match (super::motion::enabled(), inside) {
                (false, true) => 1.0,
                (false, false) => 0.0,
                (true, true) => (p + dt / secs).min(1.0),
                (true, false) => (p - dt / secs).max(0.0),
            };
            h.fade = step(h.fade, FADE);
            h.drop = step(h.drop, DROP);
            let shown = h.gif.clone().filter(|_| inside || h.fade > 0.0 || h.drop > 0.0).map(|g| (g, h.fade, h.drop, h.clicked));
            if !inside && shown.is_none() {
                *slot = None;
            }
            shown
        }) else {
            return;
        };
        let t = &self.theme;
        let opacity = super::motion::ease(fade);
        let rect = Rect::from_min_size(media.min + vec2(INSET, INSET - DROP_PX * (1.0 - super::motion::ease(drop))), vec2(SIZE, SIZE));
        let clip = media.intersect(ui.clip_rect());
        let resp = ui.interact(rect.intersect(clip), id.with("gif_star"), Sense::click());
        let is_fav = self.compose.frecency.as_ref().is_some_and(|f| f.is_favorite_gif(&fav.url));
        let painter = ui.painter().with_clip_rect(clip);
        painter.rect_filled(rect, 5.0, t.bg_secondary_alt.gamma_multiply(opacity));
        // Discord's ring and bounce play on a click that made it a favourite.
        let since = clicked.map(|c| (now - c) as f32).filter(|s| *s < PULSE);
        let pulse = since.filter(|_| is_fav);
        let colour = if is_fav || resp.hovered() { YELLOW } else { t.header_primary };
        let glyph = if is_fav { icon::STAR } else { icon::STAR_OUTLINE };
        paint_icon_scaled(&painter, rect.center(), glyph, pulse.map_or(1.0, bounce), colour.gamma_multiply(opacity));
        if let Some(s) = pulse {
            ripple(&painter, rect, s, opacity);
        }
        // (Frames while it comes in, goes out, or pulses.)
        let settled = if inside { fade == 1.0 && drop == 1.0 } else { fade == 0.0 && drop == 0.0 };
        if !settled || since.is_some() {
            ui.ctx().request_repaint();
        }
        let tip = if is_fav { "Remove from Favourites" } else { "Add to Favourites" };
        if resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr(tip)).clicked() {
            actions.push(UiAction::FavoriteGif { gif: (*fav).clone(), add: !is_fav });
            HOVERED.with_borrow_mut(|slot| {
                if let Some(h) = slot.as_mut().filter(|h| h.media == id) {
                    h.clicked = Some(now);
                }
            });
        }
    }
}

/// The icon's bounce `s` seconds after the click: 1 → 0.6 → 1.2 → 1 over
/// 0.4 s, in straight lines.
fn bounce(s: f32) -> f32 {
    let x = s / 0.4;
    match x {
        x if x < 0.25 => 1.0 - 0.4 * x / 0.25,
        x if x < 0.5 => 0.6 + 0.6 * (x - 0.25) / 0.25,
        x if x < 1.0 => 1.2 - 0.2 * (x - 0.5) / 0.5,
        _ => 1.0,
    }
}

/// The yellow ring that spreads from the star `s` seconds after the click:
/// from 40 % of the star's size to 140 % while it fades (90 % of 0.45 s),
/// then on to 160 %, each stretch eased.
fn ripple(painter: &Painter, star: Rect, s: f32, opacity: f32) {
    let x = s / 0.45;
    if x >= 1.0 {
        return;
    }
    let (scale, alpha) = if x < 0.9 {
        let k = super::motion::ease(x / 0.9);
        (0.4 + k, 1.0 - k)
    } else {
        (1.4 + 0.2 * super::motion::ease((x - 0.9) / 0.1), 0.0)
    };
    // (A 2 px border inside the star's box, made round.)
    let colour = YELLOW.gamma_multiply(alpha * opacity);
    painter.circle_stroke(star.center(), (SIZE / 2.0 - 1.0) * scale, Stroke::new(2.0 * scale, colour));
}

/// A 20 px icon at `center`, `scale` times its size. The text is laid out
/// at 20 px and its shape scaled, so no other size is added to the font atlas.
fn paint_icon_scaled(painter: &Painter, center: Pos2, glyph: &str, scale: f32, colour: Color32) {
    if scale == 1.0 {
        super::paint_icon(painter, Rect::from_center_size(center, vec2(20.0, 20.0)), glyph, colour);
        return;
    }
    let galley = painter.layout_no_wrap(glyph.to_string(), icon_font(20.0), colour);
    let mut shape = egui::Shape::galley(center - galley.size() / 2.0, galley, colour);
    shape.transform(TSTransform::new(center.to_vec2() * (1.0 - scale), scale));
    painter.add(shape);
}

/// A GIF has just become a favourite.
pub fn note_added(ctx: &egui::Context) {
    ADDED.set(Some(ctx.input(|i| i.time)));
}

/// How long ago a GIF became a favourite, within the composer GIF button's
/// 2 s of fuss after it.
pub fn since_added(ctx: &egui::Context) -> Option<f32> {
    let since = (ctx.input(|i| i.time) - ADDED.get()?) as f32;
    (since < BUTTON_NOTE).then_some(since)
}

/// The composer's GIF button `since` seconds after a GIF became a
/// favourite: Discord's pulse (0.6 s) fades the icon to 30 % and grows it
/// back from its resting 86 %, and back again. Draws it, keeps the frames
/// coming while it lasts.
pub fn paint_gif_button(ui: &Ui, center: Pos2, colour: Color32, since: Option<f32>) {
    let x = since.map_or(1.0, |s| s / BUTTON_PULSE);
    let (alpha, scale) = if x < 1.0 {
        let k = if x < 0.5 { super::motion::ease(x / 0.5) } else { 1.0 - super::motion::ease((x - 0.5) / 0.5) };
        (0.3 + 0.7 * k, 0.85714 + 0.14286 * k)
    } else {
        (1.0, 1.0)
    };
    paint_icon_scaled(ui.painter(), center, icon::GIF, scale, colour.gamma_multiply(alpha));
    if let Some(s) = since {
        if s < BUTTON_PULSE {
            ui.ctx().request_repaint();
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f32(BUTTON_NOTE - s));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CDN: &str = "https://cdn.discordapp.com/attachments/1/2/dance.gif?ex=6789abcd&is=6788abcd&hm=0123ef&";
    const PROXY: &str = "https://media.discordapp.net/attachments/1/2/dance.gif?ex=6789abcd&is=6788abcd&hm=0123ef&";

    fn attachment(name: &str, flags: u64, size: Option<(u32, u32)>) -> Attachment {
        Attachment {
            filename: name.into(),
            url: CDN.replace("dance.gif", name),
            proxy_url: PROXY.replace("dance.gif", name),
            width: size.map(|s| s.0),
            height: size.map(|s| s.1),
            flags,
            ..Default::default()
        }
    }

    fn media(url: &str, proxy: &str, flags: u64) -> EmbedMedia {
        EmbedMedia { url: url.into(), proxy_url: Some(proxy.into()), width: Some(498), height: Some(280), flags, ..Default::default() }
    }

    #[test]
    fn which_attachments_have_a_star() {
        // A GIF by name, or a picture flagged animated, with a known size.
        assert!(StarGif::of_attachment(&attachment("dance.gif", 0, Some((220, 200)))).is_some());
        assert!(StarGif::of_attachment(&attachment("dance.webp", 32, Some((220, 200)))).is_some());
        // A still picture, one without a size, a video, a file still being sent: none.
        assert!(StarGif::of_attachment(&attachment("photo.png", 0, Some((220, 200)))).is_none());
        assert!(StarGif::of_attachment(&attachment("dance.gif", 0, None)).is_none());
        assert!(StarGif::of_attachment(&attachment("clip.mp4", 32, Some((220, 200)))).is_none());
        let sending = Attachment { url: "bytes://upload/dance.gif".into(), proxy_url: String::new(), ..attachment("dance.gif", 0, Some((220, 200))) };
        assert!(StarGif::of_attachment(&sending).is_none());
    }

    #[test]
    fn an_attachment_gif_is_kept_as_discord_keeps_it() {
        let fav = StarGif::of_attachment(&attachment("dance.gif", 32, Some((220, 200)))).unwrap().favourite();
        // Keyed by its link without the signature; shown from the proxy as an animated WebP.
        assert_eq!(fav.url, "https://cdn.discordapp.com/attachments/1/2/dance.gif");
        assert_eq!(fav.src, "https://media.discordapp.net/attachments/1/2/dance.gif?ex=6789abcd&is=6788abcd&hm=0123ef&format=webp&animated=true");
        assert_eq!((fav.format, fav.width, fav.height), (IMAGE, 220, 200));
        // An animated PNG is asked for as WebP straight away.
        let png = StarGif::of_attachment(&attachment("wave.png", 32, Some((64, 64)))).unwrap();
        assert_eq!(png.src, "https://media.discordapp.net/attachments/1/2/wave.png?ex=6789abcd&is=6788abcd&hm=0123ef&format=webp&animated=true");
        assert_eq!(png.favourite().src, png.src);
    }

    #[test]
    fn a_tenor_embed_keeps_its_page_and_clip() {
        let video = media("https://media.tenor.com/abc/AAAPo/dance.mp4", "https://images-ext-1.discordapp.net/external/xyz/https/media.tenor.com/abc/AAAPo/dance.mp4", 0);
        let thumb = media("https://media.tenor.com/abc/AAAAe/dance.png", "https://images-ext-1.discordapp.net/external/q/https/media.tenor.com/abc/AAAAe/dance.png", 0);
        let e = discord::model::Embed {
            kind: Some("gifv".into()),
            url: Some("https://tenor.com/view/dance-gif-123".into()),
            video: Some(video.clone()),
            thumbnail: Some(thumb),
            provider: Some(discord::model::EmbedNamed { name: "Tenor".into(), ..Default::default() }),
            ..Default::default()
        };
        let star = StarGif::of_gifv(&e, None).unwrap();
        assert_eq!(star.url, "https://tenor.com/view/dance-gif-123");
        assert_eq!(star.src, video.proxy_url.clone().unwrap());
        assert_eq!(star.gif_src, None);
        let fav = star.favourite();
        assert_eq!((fav.url.as_str(), fav.src.as_str(), fav.format, fav.width, fav.height), ("https://tenor.com/view/dance-gif-123", video.proxy_url.as_deref().unwrap(), VIDEO, 498, 280));
    }

    #[test]
    fn a_klipy_embed_keeps_its_gif_instead_of_the_clip() {
        let video = media("https://static.klipy.com/a/clip.mp4", "https://images-ext-2.discordapp.net/external/v/https/static.klipy.com/a/clip.mp4", 0);
        let thumb = media("https://static.klipy.com/a/still.gif", "https://images-ext-2.discordapp.net/external/t/https/static.klipy.com/a/still.gif", 0);
        let e = discord::model::Embed {
            kind: Some("gifv".into()),
            url: Some("https://klipy.com/gifs/dance".into()),
            video: Some(video),
            thumbnail: Some(thumb),
            provider: Some(discord::model::EmbedNamed { name: "Klipy".into(), ..Default::default() }),
            ..Default::default()
        };
        let fav = StarGif::of_gifv(&e, None).unwrap().favourite();
        assert_eq!(fav.src, "https://images-ext-2.discordapp.net/external/t/https/static.klipy.com/a/still.gif?format=webp&animated=true");
        assert_eq!(fav.format, IMAGE);
    }

    #[test]
    fn only_animated_embed_pictures_have_a_star() {
        let gif = media("https://example.com/cat.gif", "https://images-ext-1.discordapp.net/external/c/https/example.com/cat.gif", 0);
        let flagged = media("https://example.com/cat.webp", "https://images-ext-1.discordapp.net/external/c/https/example.com/cat.webp", 32);
        let still = media("https://example.com/cat.png", "https://images-ext-1.discordapp.net/external/c/https/example.com/cat.png", 0);
        assert!(StarGif::of_picture(&still).is_none());
        let fav = StarGif::of_picture(&gif).unwrap().favourite();
        // Keyed by the site's own link; shown from the image proxy as an animated WebP.
        assert_eq!(fav.url, "https://example.com/cat.gif");
        assert_eq!(fav.src, "https://images-ext-1.discordapp.net/external/c/https/example.com/cat.gif?format=webp&animated=true");
        assert_eq!(fav.format, IMAGE);
        let star = StarGif::of_picture(&flagged).unwrap();
        assert_eq!(star.src, "https://images-ext-1.discordapp.net/external/c/https/example.com/cat.webp?animated=true");
        assert_eq!(star.favourite().src, star.src);
    }

    #[test]
    fn keys_drop_only_an_attachments_signature() {
        assert_eq!(favourite_key(PROXY), "https://media.discordapp.net/attachments/1/2/dance.gif");
        assert_eq!(favourite_key("https://cdn.discordapp.com/attachments/1/2/a.gif?ex=1&size=64&hm=2"), "https://cdn.discordapp.com/attachments/1/2/a.gif?size=64");
        assert_eq!(favourite_key("https://media-2.discordapp.net/ephemeral-attachments/1/2/a.gif?is=3"), "https://media-2.discordapp.net/ephemeral-attachments/1/2/a.gif");
        // Not an attachment, or not Discord's: as it is.
        assert_eq!(favourite_key("https://cdn.discordapp.com/emojis/1.gif?ex=1"), "https://cdn.discordapp.com/emojis/1.gif?ex=1");
        assert_eq!(favourite_key("https://tenor.com/view/x?ex=1"), "https://tenor.com/view/x?ex=1");
        assert_eq!(favourite_key("not a link"), "not a link");
    }

    #[test]
    fn discords_hosts_and_name_patterns() {
        assert!(discord_media_host("cdn.discordapp.com") && discord_media_host("x.media.discordapp.net") && discord_media_host("media-2.discordapp.net"));
        assert!(!discord_media_host("media-.discordapp.net") && !discord_media_host("evilcdn.discordapp.com") && !discord_media_host("cdn.discordapp.com.evil.net"));
        assert!(is_animated("https://a/b.GIF#x", false) && is_animated("https://a/b.png", true) && !is_animated("https://a/b.gifv", false));
        assert!(has_ext("a.mp4?x", &["mp4", "webm"], b"?") && !has_ext("a.mp4#x", &["mp4"], b"?"));
    }

    #[test]
    fn query_edits_follow_url_search_params() {
        let mut q = vec![("a".to_string(), "1".to_string()), ("b".into(), "2".into()), ("a".into(), "3".into())];
        set_param(&mut q, "a", "x");
        set_param(&mut q, "c", "y");
        assert_eq!(q, [("a".to_string(), "x".to_string()), ("b".into(), "2".into()), ("c".into(), "y".into())]);
    }

    #[test]
    fn the_pulse_settles() {
        assert_eq!(bounce(0.0), 1.0);
        assert!((bounce(0.1) - 0.6).abs() < 1e-5 && (bounce(0.2) - 1.2).abs() < 1e-5);
        assert_eq!(bounce(0.4), 1.0);
    }
}
