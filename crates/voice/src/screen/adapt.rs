// RustCord's own (MIT OR Apache-2.0, like the rest of this crate). See crates/voice/NOTICE.md.
//! What a video does so that viewers see as much as the connection allows, as WebRTC does for
//! Discord's own apps: it gets smaller while there are too few bits for its size.
use super::Settings;
use std::time::{Duration, Instant};

/// The frame rate of the text preset.
const TEXT_FPS: u32 = 5;

/// The sizes a picture is sent in, as shares of its width and height.
const SIZES: [(u32, u32); 5] = [(1, 1), (3, 4), (1, 2), (3, 8), (1, 4)];
/// None has fewer pixels than this.
const SMALLEST: u32 = 320 * 180;

impl Settings {
    fn shrunk(self, size: usize) -> Self {
        let (share, of) = SIZES[size];
        let edge = |edge: u32| (edge * share + of) / (2 * of) * 2;
        Self {
            width: edge(self.width),
            height: edge(self.height),
            ..self
        }
    }
    /// Bits per second below which a picture that moves falls apart into blocks.
    fn needed(self) -> f64 {
        let pixels = f64::from(self.width) * f64::from(self.height);
        let rate = match self.fps {
            0..=9 => 0.4,
            10..=22 => 0.7,
            23..=45 => 1.0,
            46..=75 => 1.5,
            _ => 2.0,
        };
        (pixels + 50_000.0) * rate
    }
}

/// The size a video is sent in.
pub(super) struct Shrink {
    size: usize,
    /// The encoder can't do anything but the full size.
    fixed: bool,
    /// What new pictures took since `counted`.
    bytes: usize,
    counted: Instant,
    /// Seconds in a row that spoke for a smaller and for a larger picture.
    squeezed: u32,
    roomy: u32,
    /// How many it takes for a larger one: more each time that turned out to be too early.
    patience: u32,
    grown: Option<Instant>,
}
impl Shrink {
    pub fn new(now: Instant) -> Self {
        Self {
            size: 0,
            fixed: false,
            bytes: 0,
            counted: now,
            squeezed: 0,
            roomy: 0,
            patience: 3,
            grown: None,
        }
    }
    pub fn apply(&self, settings: Settings) -> Settings {
        settings.shrunk(self.size)
    }
    /// The encoder failed: true if that may be due to the size, which stays full from now on.
    pub fn give_up(&mut self) -> bool {
        let scaled = std::mem::take(&mut self.size) != 0;
        self.fixed |= scaled;
        scaled
    }
    /// A picture that shows something new took this much.
    pub fn encoded(&mut self, bytes: usize) {
        self.bytes += bytes;
    }
    /// Whether another size is better from now on, for the encoder's `target` in bits per
    /// second. Call it regularly.
    pub fn tick(&mut self, settings: Settings, target: u32, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.counted);
        if elapsed < Duration::from_secs(1) {
            return false;
        }
        let target = f64::from(target);
        // Text and still pictures get by with few bits in any size: only an encoder that uses
        // all it is given has too little.
        let used = self.bytes as f64 * 8.0 / elapsed.as_secs_f64() / target;
        (self.bytes, self.counted) = (0, now);
        // (Text is worth nothing once it can't be read.)
        if self.fixed || settings.fps == TEXT_FPS {
            return false;
        }
        let needed = |size: usize| settings.shrunk(size).needed();
        // (A video never gets more than its most. Where that is too little to keep the size, it
        // isn't tried again and again.)
        let most = f64::from(settings.bit_rate()) * 0.95;
        let plenty = |size: usize| (needed(size) * 1.2).min(most.max(needed(size) * 0.9));
        let size = if used > 0.8 && target < needed(self.size) * 0.8 {
            self.roomy = 0;
            self.squeezed += 1;
            if self.squeezed < 2 {
                return false;
            }
            let smaller = (self.size + 1..SIZES.len()).take_while(|&size| {
                let settings = settings.shrunk(size);
                settings.width * settings.height >= SMALLEST
            });
            let fits = smaller.clone().find(|&size| target >= needed(size) * 0.9);
            let Some(size) = fits.or(smaller.last()) else { return false };
            if self.grown.take().is_some_and(|at| now.duration_since(at) < Duration::from_secs(20)) {
                self.patience = (self.patience * 2).min(30);
            }
            size
        } else if self.size > 0 && (used < 0.35 || target > plenty(self.size - 1)) {
            self.squeezed = 0;
            self.roomy += 1;
            if self.roomy < self.patience {
                return false;
            }
            // (Where nothing moves, there is time for a sharp picture.)
            let still = used < 0.05;
            self.grown = Some(now);
            (0..self.size)
                .find(|&size| target > if still { needed(size) * 0.15 } else { plenty(size) })
                .unwrap_or(self.size - 1)
        } else {
            (self.squeezed, self.roomy) = (0, 0);
            if self.grown.is_some_and(|at| now.duration_since(at) > Duration::from_secs(60)) {
                self.patience = 3;
            }
            return false;
        };
        (self.squeezed, self.roomy, self.size) = (0, 0, size);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::SourceId;
    use super::*;

    fn settings(size: (u32, u32), fps: u32) -> Settings {
        let quality = crate::StreamQuality { max_height: 0, fps };
        Settings::new(SourceId::Display(1), size, quality, false).unwrap()
    }
    /// So many seconds with an encoder that uses this share of its target: when the size
    /// changed, and to what.
    fn run(shrink: &mut Shrink, settings: Settings, target: u32, used: f64, now: &mut Instant, seconds: u32) -> Vec<(u32, u32)> {
        let mut sizes = Vec::new();
        for second in 0..seconds {
            for _ in 0..10 {
                *now += Duration::from_millis(100);
                shrink.encoded((f64::from(target) / 80.0 * used) as usize);
                if shrink.tick(settings, target, *now) {
                    sizes.push((second, shrink.apply(settings).height));
                }
            }
        }
        sizes
    }

    #[test]
    fn a_picture_gets_as_small_as_its_bits_and_large_again() {
        let mut now = Instant::now();
        let hd = settings((1920, 1080), 60);
        let mut shrink = Shrink::new(now);
        assert!(run(&mut shrink, hd, 9_000_000, 1.0, &mut now, 20).is_empty());
        assert!(run(&mut shrink, hd, 2_800_000, 1.0, &mut now, 20).is_empty());
        // Two seconds of too little are enough.
        assert_eq!(run(&mut shrink, hd, 1_000_000, 1.0, &mut now, 20), [(1, 540)]);
        assert_eq!(shrink.apply(hd).width, 960);
        assert_eq!(run(&mut shrink, hd, 300_000, 1.0, &mut now, 20), [(1, 270)]);
        assert_eq!(run(&mut shrink, hd, 9_000_000, 1.0, &mut now, 20), [(2, 1080)]);
    }

    #[test]
    fn what_takes_few_bits_stays_sharp() {
        let mut now = Instant::now();
        let hd = settings((1920, 1080), 60);
        let mut shrink = Shrink::new(now);
        assert!(run(&mut shrink, hd, 800_000, 0.3, &mut now, 20).is_empty());
        // Nor does text get smaller.
        let text = settings((2560, 1440), 5);
        assert!(run(&mut shrink, text, 400_000, 1.0, &mut now, 20).is_empty());
        // Once nothing moves any more, there is time for the full size.
        assert_eq!(run(&mut shrink, hd, 800_000, 1.0, &mut now, 5), [(1, 540)]);
        assert_eq!(run(&mut shrink, hd, 800_000, 0.0, &mut now, 5), [(2, 1080)]);
        // When that keeps being too early, it takes longer each time.
        assert_eq!(run(&mut shrink, hd, 800_000, 1.0, &mut now, 5), [(1, 540)]);
        assert_eq!(run(&mut shrink, hd, 800_000, 0.0, &mut now, 10), [(5, 1080)]);
    }

    #[test]
    fn a_4k_share_gets_its_size_back() {
        let mut now = Instant::now();
        // With the most it can get, which at 120 fps is less than the usual margin asks for.
        for fps in [30, 120] {
            let uhd = settings((3840, 2160), fps);
            let mut shrink = Shrink::new(now);
            assert_eq!(run(&mut shrink, uhd, 3_000_000, 1.0, &mut now, 10).len(), 1);
            assert_eq!(run(&mut shrink, uhd, uhd.bit_rate(), 1.0, &mut now, 10), [(2, 2160)]);
        }
        // At 60 fps this is too little: one size less, and it stays.
        let uhd = settings((3840, 2160), 60);
        let mut shrink = Shrink::new(now);
        assert_eq!(run(&mut shrink, uhd, 9_000_000, 1.0, &mut now, 120), [(1, 1620)]);
    }

    #[test]
    fn small_windows_and_encoders_that_cannot_scale_keep_their_size() {
        let mut now = Instant::now();
        let mut shrink = Shrink::new(now);
        let window = settings((400, 300), 30);
        assert!(run(&mut shrink, window, 100_000, 1.0, &mut now, 10) == [(1, 226)]);
        let hd = settings((1920, 1080), 30);
        let mut shrink = Shrink::new(now);
        // One that fails at the full size says nothing about smaller ones.
        assert!(!shrink.give_up());
        assert!(!run(&mut shrink, hd, 300_000, 1.0, &mut now, 5).is_empty());
        assert!(shrink.give_up() && !shrink.give_up());
        assert_eq!(shrink.apply(hd).height, 1080);
        assert!(run(&mut shrink, hd, 300_000, 1.0, &mut now, 10).is_empty());
    }

    #[test]
    fn every_size_is_even_and_keeps_its_shape() {
        for size in [(1920, 1080), (1366, 768), (3440, 1440), (1080, 1920), (2558, 1398)] {
            for index in 0..SIZES.len() {
                let shrunk = settings(size, 30).shrunk(index);
                assert!(shrunk.valid(), "{shrunk:?}");
                let shape = |width: u32, height: u32| f64::from(width) / f64::from(height);
                let off = shape(shrunk.width, shrunk.height) / shape(size.0, size.1);
                assert!((off - 1.0).abs() < 0.01, "{shrunk:?}");
            }
        }
    }
}
