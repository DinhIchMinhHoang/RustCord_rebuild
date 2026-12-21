//! "Crowded-room voice isolation": Nearfield (16 kHz) around the 48 kHz microphone frames.
//!
//! A frame is band-limited down to 16 kHz, cleaned, and band-limited back up. The network
//! answers `LATENCY` samples late, so the queue of cleaned samples starts with that much
//! silence and every frame takes out exactly as many samples as it put in: about 52 ms of
//! delay in all, and nothing above 8 kHz.

use std::collections::VecDeque;

use nearfield::{LATENCY, Nearfield};

use crate::Frame;
use crate::mic::Resampler;

/// One 20 ms frame at 16 kHz.
const FRAME_16K: usize = 320;

pub(crate) struct Stage {
    down: Resampler,
    up: Resampler,
    nf: Nearfield,
    fifo: VecDeque<f32>,
    low: Vec<f32>,
    cleaned: Vec<f32>,
    out: Vec<f32>,
}
impl Stage {
    pub fn new() -> Self {
        let mut stage = Self {
            down: Resampler::between(48_000, 16_000).expect("48 to 16 kHz"),
            up: Resampler::between(16_000, 48_000).expect("16 to 48 kHz"),
            nf: Nearfield::new(),
            fifo: VecDeque::with_capacity(LATENCY + 4 * FRAME_16K),
            low: Vec::with_capacity(FRAME_16K + 2),
            cleaned: Vec::with_capacity(FRAME_16K + 2 * nearfield::HOP),
            out: Vec::with_capacity(960 + 4),
        };
        stage.reset();
        stage
    }
    /// Starts over: no history anywhere, and the delay queue is full of silence again.
    pub fn reset(&mut self) {
        self.down.reset();
        self.up.reset();
        self.nf.reset();
        self.fifo.clear();
        self.fifo.resize(LATENCY, 0.0);
    }
    pub fn process(&mut self, frame: &mut Frame) {
        self.low.clear();
        for &sample in frame.iter() {
            self.down.process(sample, |m| self.low.push(m));
        }
        self.cleaned.clear();
        self.nf.process(&self.low, &mut self.cleaned);
        self.fifo.extend(self.cleaned.iter());
        self.out.clear();
        for _ in 0..self.low.len() {
            // Short of samples (never expected): silence rather than waiting.
            let m = self.fifo.pop_front().unwrap_or(0.0);
            self.up.process(m, |y| self.out.push(y));
        }
        // The resamplers' fractional phase may leave one sample over or short.
        for (n, sample) in frame.iter_mut().enumerate() {
            *sample = self.out.get(n).copied().unwrap_or(0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_keep_their_length_and_stay_finite() {
        let mut stage = Stage::new();
        let mut seed = 1u32;
        for _ in 0..30 {
            let mut frame: Frame = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / 16_777_216.0 * 0.1 - 0.05
            });
            stage.process(&mut frame);
            assert!(frame.iter().all(|s| s.is_finite()));
        }
        stage.reset();
        assert_eq!(stage.fifo.len(), LATENCY);
    }

    // Nearfield mutes tones and plain synthetic harmonics, so use the golden voice+noise signal the model is known to pass.
    #[test]
    fn speech_like_input_comes_out_delayed_at_a_sane_level_with_a_bounded_queue() {
        let x16: Vec<f32> = include_bytes!("../../nearfield/tests/golden/in16k.f32")
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let x48: Vec<f32> = (0..x16.len() * 3)
            .map(|i| {
                let (j, f) = (i / 3, (i % 3) as f32 / 3.0);
                x16[j] + (x16[(j + 1).min(x16.len() - 1)] - x16[j]) * f
            })
            .collect();
        let rms = |s: &[f32]| (s.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / s.len() as f64).sqrt();
        let in_rms: Vec<f64> = x48.chunks_exact(960).map(rms).collect();
        let max = in_rms.iter().cloned().fold(0.0, f64::max);
        let mut stage = Stage::new();
        let (mut out_sq, mut in_sq, mut n) = (0.0f64, 0.0f64, 0usize);
        for (k, chunk) in x48.chunks_exact(960).enumerate() {
            let mut frame: Frame = std::array::from_fn(|i| chunk[i]);
            stage.process(&mut frame);
            assert!(frame.iter().all(|s| s.is_finite()));
            assert!((1..1000).contains(&stage.fifo.len()), "fifo {}", stage.fifo.len());
            // Output frame k carries input from ~52 ms (~3 frames) earlier.
            if k >= 6 && in_rms[k - 3] > 0.05 * max {
                out_sq += rms(&frame).powi(2);
                in_sq += in_rms[k - 3].powi(2);
                n += 1;
            }
        }
        assert!(n > 0);
        let ratio = (out_sq / in_sq).sqrt();
        assert!((0.3..1.2).contains(&ratio), "out/in rms {ratio}");
    }
}
