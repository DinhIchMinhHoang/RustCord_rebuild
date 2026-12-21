//! Nearfield v2.3.1 "fast" noise and background-voice suppression for 16 kHz mono speech, in
//! plain Rust: a port of the network (`net`) and of the streaming loop of `nearfield/core.py`
//! with no post-processing. The weights are embedded in the binary; nothing is loaded,
//! downloaded or allocated per hop.
mod dsp;
pub mod net;

use dsp::{OLA_SCALE, Stft};
use net::Network;

pub const SR: usize = 16_000;
/// Samples per hop: 8 ms.
pub const HOP: usize = 128;
pub const N_FFT: usize = 512;
pub const BINS: usize = N_FFT / 2 + 1;
/// Frames the model looks ahead.
pub const LOOKAHEAD: usize = 2;
/// Samples between an input sample and its output.
pub const LATENCY: usize = N_FFT + LOOKAHEAD * HOP;

pub(crate) static WEIGHTS_BYTES: &[u8; 2_511_240] = include_bytes!("nearfield-v2.3.1.weights");
#[cfg(target_endian = "big")]
compile_error!("the embedded Nearfield weights are little-endian");

pub struct Nearfield {
	stft: Stft,
	network: Network,
	/// Input not yet consumed, starting with `N_FFT / 2` zeros.
	buf: Vec<f32>,
	/// Spectra of the last `LOOKAHEAD` frames, oldest at `past_at`; the model reads the oldest as `xd`.
	past: [Vec<f32>; LOOKAHEAD],
	past_at: usize,
	x: Vec<f32>,
	y: Vec<f32>,
	ola: Vec<f32>,
	/// Emitted samples still to drop (the pre-padding).
	skip: usize,
	frames: usize,
	n_in: usize,
	n_out: usize,
}
impl Default for Nearfield {
	fn default() -> Self {
		Self::new()
	}
}
impl Nearfield {
	pub fn new() -> Self {
		let mut nf = Self {
			stft: Stft::new(),
			network: Network::new(),
			buf: Vec::with_capacity(1 << 14),
			past: [vec![0.0; 2 * BINS], vec![0.0; 2 * BINS]],
			past_at: 0,
			x: vec![0.0; 2 * BINS],
			y: vec![0.0; 2 * BINS],
			ola: vec![0.0; N_FFT],
			skip: 0,
			frames: 0,
			n_in: 0,
			n_out: 0,
		};
		nf.reset();
		nf
	}

	/// Drops all audio and network history, so the next sample starts a new stream.
	pub fn reset(&mut self) {
		self.network.reset();
		self.buf.clear();
		self.buf.resize(N_FFT / 2, 0.0);
		for p in &mut self.past {
			p.fill(0.0);
		}
		self.past_at = 0;
		self.ola.fill(0.0);
		self.skip = N_FFT / 2;
		self.frames = 0;
		self.n_in = 0;
		self.n_out = 0;
	}

	/// Feeds any number of samples and appends the cleaned samples that are ready to `out`.
	/// Output sample `i` is input sample `i`, `LATENCY` samples later.
	pub fn process(&mut self, audio: &[f32], out: &mut Vec<f32>) {
		self.n_in += audio.len();
		self.buf.extend_from_slice(audio);
		self.run(out);
	}

	/// Pushes silence through so the samples still inside come out; afterwards as many samples
	/// have come out as went in. Call `reset` before a new stream.
	pub fn flush(&mut self, out: &mut Vec<f32>) {
		let want = self.n_in - self.n_out;
		let pad = LATENCY + N_FFT + (HOP - self.buf.len() % HOP) % HOP;
		self.buf.resize(self.buf.len() + pad, 0.0);
		let start = out.len();
		self.run(out);
		let kept = (out.len() - start).min(want);
		self.n_out -= out.len() - start - kept;
		out.truncate(start + kept);
	}

	fn run(&mut self, out: &mut Vec<f32>) {
		let mut used = 0;
		while self.buf.len() - used >= N_FFT {
			self.hop(used, out);
			used += HOP;
		}
		self.buf.drain(..used);
	}

	fn hop(&mut self, at: usize, out: &mut Vec<f32>) {
		self.stft.analyze(&self.buf[at..at + N_FFT], &mut self.x);
		self.network
			.forward(&self.x, &self.past[self.past_at], &mut self.y);
		self.past[self.past_at].copy_from_slice(&self.x);
		self.past_at = (self.past_at + 1) % LOOKAHEAD;
		self.frames += 1;
		if self.frames <= LOOKAHEAD {
			return;
		}
		self.stft.synthesize(&self.y, &mut self.ola);
		let drop = self.skip.min(HOP);
		self.skip -= drop;
		let start = out.len();
		out.extend(self.ola[drop..HOP].iter().map(|v| v * OLA_SCALE));
		self.n_out += out.len() - start;
		self.ola.copy_within(HOP.., 0);
		self.ola[N_FFT - HOP..].fill(0.0);
	}
}
