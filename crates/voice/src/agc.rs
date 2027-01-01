//! Automatic gain control for the microphone, like Discord's (on in its Voice Isolation
//! profile, off in Studio).
//!
//! A quiet microphone is raised toward a steady speech level before noise suppression,
//! which otherwise mistakes soft speech for noise and turns it down further. The gain only
//! adapts while you speak (a frame well above the background), never attenuates, and a
//! limiter keeps peaks under -1 dBFS. Between words the gain holds, so room noise is not
//! pumped up in the pauses.
use crate::Frame;

/// The speech level (20 ms RMS, dBFS) the gain aims for: a typical Discord voice.
const TARGET_DB: f32 = -20.0;
/// The most a quiet microphone is raised.
const MAX_GAIN_DB: f32 = 30.0;
/// Gain changes per 20 ms frame of speech: up 10 dB/s, down 30 dB/s; the first second
/// of speech in a call converges at 50 dB/s.
const RISE_DB: f32 = 0.2;
const FALL_DB: f32 = 0.6;
const START_DB: f32 = 1.0;
const START_FRAMES: u32 = 50;
/// A very quiet microphone may never be detected as speech at 0 dB, so a held gain still
/// rises (at [`RISE_DB`]) after this many loud-enough frames without detection, up to this
/// cap: enough to reach the detector, little enough that keys and clicks stay modest.
const HELD_GRACE_FRAMES: u32 = 150;
const HELD_GAIN_DB: f32 = 12.0;
/// A frame counts as speech this far above the background, and never below this level.
const SPEECH_ABOVE_FLOOR_DB: f32 = 10.0;
const QUIETEST_SPEECH_DB: f32 = -65.0;
/// How fast the background estimate rises again after it dropped (5 dB/s).
const FLOOR_RISE_DB: f32 = 0.1;
/// Limiter ceiling: -1 dBFS.
const PEAK: f32 = 0.891;

pub(crate) struct Agc {
    gain_db: f32,
    /// The linear gain the last frame ended on, so gain changes ramp instead of stepping.
    applied: f32,
    speech_db: Option<f32>,
    /// Background level (dBFS), taken from the first live frame, so a fan already running
    /// when the call begins isn't heard as speech above a fixed guess.
    floor_db: Option<f32>,
    /// Digital-silence frames in a row: a zero-padded capture start or a short dropout
    /// doesn't pull the background down to -100 dBFS.
    silent_frames: u8,
    /// Short-term level, and frames in a row within 2 dB of it: a fan that steps up
    /// mid-call is taken into the background within about a second.
    level_avg: f32,
    steady_frames: u8,
    speech_frames: u32,
    /// Set while the last frame wasn't speech: the gain may fall, and rises only as far as
    /// [`HELD_GAIN_DB`].
    pub hold: bool,
    /// Loud-enough frames since the gain was last free to rise.
    held_frames: u32,
}

impl Default for Agc {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            applied: 1.0,
            speech_db: None,
            floor_db: None,
            silent_frames: 0,
            level_avg: -60.0,
            steady_frames: 0,
            speech_frames: 0,
            hold: false,
            held_frames: 0,
        }
    }
}

impl Agc {
    /// Raises `frame` in place; returns the gain it ended on, in dB.
    pub fn apply(&mut self, frame: &mut Frame) -> f32 {
        let level = crate::activity::level_db(frame);
        let floor = self.background(level);
        if floor.is_some_and(|floor| level > QUIETEST_SPEECH_DB && level > floor + SPEECH_ABOVE_FLOOR_DB) {
            let speech = self.speech_db.map_or(level, |speech| speech + (level - speech) * 0.05);
            self.speech_db = Some(speech);
            let step = if self.speech_frames < START_FRAMES { START_DB } else { RISE_DB };
            if self.hold {
                self.held_frames = self.held_frames.saturating_add(1);
            } else {
                self.held_frames = 0;
                self.speech_frames = self.speech_frames.saturating_add(1);
            }
            let wanted = (TARGET_DB - speech).clamp(0.0, MAX_GAIN_DB);
            let rise = if !self.hold {
                step
            } else if self.held_frames > HELD_GRACE_FRAMES {
                (HELD_GAIN_DB - self.gain_db).clamp(0.0, RISE_DB)
            } else {
                0.0
            };
            self.gain_db += (wanted - self.gain_db).clamp(-FALL_DB.max(step), rise);
        }
        let peak = frame
            .iter()
            .filter(|sample| sample.is_finite())
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        let ceiling = if peak > 0.0 { PEAK / peak } else { f32::MAX };
        let end = 10f32.powf(self.gain_db / 20.0).min(ceiling);
        let start = self.applied.min(ceiling);
        if start != 1.0 || end != 1.0 {
            let step = (end - start) / frame.len() as f32;
            for (index, sample) in frame.iter_mut().enumerate() {
                *sample = (*sample * (start + step * index as f32)).clamp(-1.0, 1.0);
            }
        }
        self.applied = end;
        20.0 * end.log10()
    }

    /// Takes a frame's `level` into the background estimate.
    fn background(&mut self, level: f32) -> Option<f32> {
        if level <= -90.0 {
            self.silent_frames = self.silent_frames.saturating_add(1);
            self.steady_frames = 0;
            if self.silent_frames >= 5 {
                self.floor_db = Some(level);
            }
            return self.floor_db;
        }
        self.silent_frames = 0;
        if self.floor_db.is_none() {
            self.level_avg = level;
        } else {
            self.steady_frames = if (level - self.level_avg).abs() < 2.0 { self.steady_frames.saturating_add(1) } else { 0 };
            self.level_avg += 0.15 * (level - self.level_avg);
        }
        let rise = if self.steady_frames >= 25 { 1.0 } else { FLOOR_RISE_DB };
        self.floor_db = Some(self.floor_db.map_or(level, |floor| level.min(floor + rise)));
        self.floor_db
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 200 Hz tone with `level_db` RMS.
    fn tone(level_db: f32, offset: usize) -> Frame {
        let amplitude = 10f32.powf(level_db / 20.0) * std::f32::consts::SQRT_2;
        std::array::from_fn(|i| {
            amplitude * (2.0 * std::f32::consts::PI * 200.0 * (offset + i) as f32 / 48_000.0).sin()
        })
    }

    #[test]
    fn quiet_speech_is_raised_to_the_target() {
        let mut agc = Agc::default();
        let mut gain = 0.0;
        // Three seconds of speech at -40 dBFS over a -70 dBFS room.
        for n in 0..150 {
            let mut frame = if n % 10 == 9 { tone(-70.0, n * 960) } else { tone(-40.0, n * 960) };
            gain = agc.apply(&mut frame);
        }
        assert!((gain - 20.0).abs() < 1.0, "raised by about 20 dB: {gain}");
        let mut frame = tone(-40.0, 0);
        agc.apply(&mut frame);
        let level = crate::activity::level_db(&frame);
        assert!((level - TARGET_DB).abs() < 1.5, "speech near the target: {level}");
    }

    #[test]
    fn background_alone_is_not_raised() {
        let mut agc = Agc::default();
        let mut gain = 0.0;
        for n in 0..500 {
            gain = agc.apply(&mut tone(-62.0, n * 960));
        }
        assert!(gain < 1.0, "steady room noise is not speech: {gain}");
    }

    #[test]
    fn a_fan_running_from_the_first_frame_is_not_raised() {
        let mut agc = Agc::default();
        let mut gain = 0.0f32;
        for n in 0..500 {
            // A zero-padded capture start, then the fan.
            let mut frame = if n < 3 { [0.0; 960] } else { tone(-45.0, n * 960) };
            gain = gain.max(agc.apply(&mut frame));
        }
        assert!(gain < 1.0, "a fan is not speech: {gain}");
    }

    #[test]
    fn a_held_gain_is_not_raised_but_still_falls() {
        let mut agc = Agc { hold: true, ..Agc::default() };
        // Speech over a quiet room: a steady tone alone would become the noise floor.
        let speech = |n: usize| tone(if n % 10 == 9 { -70.0 } else { -40.0 }, n * 960);
        for n in 0..100 {
            assert_eq!(agc.apply(&mut speech(n)), 0.0);
        }
        agc.hold = false;
        for n in 0..150 {
            agc.apply(&mut speech(n));
        }
        let raised = agc.gain_db;
        agc.hold = true;
        for n in 0..50 {
            agc.apply(&mut tone(-20.0, n * 960));
        }
        assert!(agc.gain_db < raised - 5.0, "{raised} to {}", agc.gain_db);
    }

    #[test]
    fn a_long_held_quiet_voice_rises_to_the_cap() {
        let mut agc = Agc { hold: true, ..Agc::default() };
        let mut gain = 0.0;
        for n in 0..500 {
            gain = agc.apply(&mut tone(if n % 10 == 9 { -70.0 } else { -50.0 }, n * 960));
        }
        assert!((gain - HELD_GAIN_DB).abs() < 0.5, "raised to the held cap: {gain}");
    }

    #[test]
    fn loud_speech_is_untouched_and_peaks_are_limited() {
        let mut agc = Agc::default();
        for n in 0..100 {
            let mut frame = tone(-12.0, n * 960);
            let before = frame;
            assert_eq!(agc.apply(&mut frame), 0.0);
            assert_eq!(frame, before);
        }
        // A raised quiet voice followed by a shout: the shout stays under the ceiling.
        let mut agc = Agc::default();
        for n in 0..150 {
            agc.apply(&mut tone(-40.0, n * 960));
        }
        let mut shout = tone(-6.0, 0);
        agc.apply(&mut shout);
        assert!(shout.iter().all(|sample| sample.abs() <= PEAK + 1e-4));
    }
}
