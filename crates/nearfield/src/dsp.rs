//! 512-point real FFT with a periodic Hann window, as `nearfield/core.py` does it.
use crate::{BINS, HOP, N_FFT};
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex, num_complex::Complex32};
use std::sync::Arc;

pub struct Stft {
	forward: Arc<dyn RealToComplex<f32>>,
	inverse: Arc<dyn ComplexToReal<f32>>,
	forward_scratch: Vec<Complex32>,
	inverse_scratch: Vec<Complex32>,
	window: Vec<f32>,
	frame: Vec<f32>,
	spectrum: Vec<Complex32>,
}
impl Stft {
	pub fn new() -> Self {
		let mut planner = RealFftPlanner::<f32>::new();
		let forward = planner.plan_fft_forward(N_FFT);
		let inverse = planner.plan_fft_inverse(N_FFT);
		Self {
			forward_scratch: forward.make_scratch_vec(),
			inverse_scratch: inverse.make_scratch_vec(),
			window: (0..N_FFT)
				.map(|n| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / N_FFT as f64).cos()) as f32)
				.collect(),
			frame: vec![0.0; N_FFT],
			spectrum: vec![Complex32::ZERO; BINS],
			forward,
			inverse,
		}
	}

	/// Windowed spectrum of `samples` (`N_FFT` of them), unnormalised, written as `[bin][re, im]`.
	pub fn analyze(&mut self, samples: &[f32], out: &mut [f32]) {
		for ((f, s), w) in self.frame.iter_mut().zip(samples).zip(&self.window) {
			*f = s * w;
		}
		let _ = self.forward.process_with_scratch(
			&mut self.frame,
			&mut self.spectrum,
			&mut self.forward_scratch,
		);
		for (o, c) in out.as_chunks_mut::<2>().0.iter_mut().zip(&self.spectrum) {
			o[0] = c.re;
			o[1] = c.im;
		}
	}

	/// Adds the windowed inverse transform of `spectrum` (`[bin][re, im]`) to `ola`, not yet
	/// divided by `N_FFT`.
	pub fn synthesize(&mut self, spectrum: &[f32], ola: &mut [f32]) {
		for (c, s) in self.spectrum.iter_mut().zip(spectrum.as_chunks::<2>().0.iter()) {
			*c = Complex32::new(s[0], s[1]);
		}
		self.spectrum[0].im = 0.0;
		self.spectrum[BINS - 1].im = 0.0;
		let _ = self.inverse.process_with_scratch(
			&mut self.spectrum,
			&mut self.frame,
			&mut self.inverse_scratch,
		);
		for ((o, f), w) in ola.iter_mut().zip(&self.frame).zip(&self.window) {
			*o += f * w;
		}
	}
}

/// Scale from the summed overlap-add to samples: inverse FFT normalisation and window gain.
pub const OLA_SCALE: f32 = 1.0 / (1.5 * N_FFT as f32);
const _: () = assert!(HOP * 4 == N_FFT);
