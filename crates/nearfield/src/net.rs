//! Nearfield v2.3.1 "fast" network for one 8 ms hop, ported from the ONNX graph
//! (`tools/dump_graph.py`). Features and encoder maps are `[band][channel]`; every weight
//! matrix is repacked into panels of `P` outputs so each inner loop streams contiguous memory
//! into `P` register accumulators.
use crate::{BINS, WEIGHTS_BYTES};

/// Outputs per weight panel.
const P: usize = 32;
const BANDS: usize = 64;
const CH: usize = 64;
const H_INTRA: usize = 64;
const H_INTER: usize = 128;
const BLOCKS: usize = 4;
const LN_EPS: f32 = 1e-5;
/// Floats in the weight blob.
pub const WEIGHT_FLOATS: usize = 627_810;
/// Rotate-xor-multiply checksum over the blob's little-endian words.
const WEIGHT_CHECKSUM: u32 = 0xa3b9_8e38;
/// Floats of recurrent state.
pub const STATE_LEN: usize = BLOCKS * BANDS * H_INTER;

/// `y = x @ W + bias`, `W` repacked as `[out / P][in][P]`.
struct Mat {
	inp: usize,
	out: usize,
	w: Vec<f32>,
	bias: Vec<f32>,
}
impl Mat {
	fn new(inp: usize, out: usize, bias: &[f32], at: impl Fn(usize, usize) -> f32) -> Self {
		assert!(out.is_multiple_of(P) && bias.len() == out);
		let mut w = Vec::with_capacity(inp * out);
		for panel in 0..out / P {
			for i in 0..inp {
				w.extend((0..P).map(|l| at(i, panel * P + l)));
			}
		}
		Self {
			inp,
			out,
			w,
			bias: bias.to_vec(),
		}
	}
	/// `w` is `[out][in]`, like the ONNX GRU and Conv weights.
	fn from_rows(w: &[f32], inp: usize, out: usize, bias: &[f32]) -> Self {
		Self::new(inp, out, bias, |i, o| w[o * inp + i])
	}
	/// `w` is `[in][out]`, like the ONNX MatMul weights.
	fn from_cols(w: &[f32], inp: usize, out: usize, bias: &[f32]) -> Self {
		Self::new(inp, out, bias, |i, o| w[i * out + o])
	}
	fn panel(&self, p: usize) -> &[f32] {
		&self.w[p * self.inp * P..][..self.inp * P]
	}
	fn run_panel(&self, p: usize, x: &[f32], y: &mut [f32]) {
		let mut acc = [0.0f32; P];
		acc.copy_from_slice(&self.bias[p * P..][..P]);
		for (&xi, row) in x.iter().zip(self.panel(p).as_chunks::<P>().0) {
			for (a, w) in acc.iter_mut().zip(row) {
				*a += xi * w;
			}
		}
		y.copy_from_slice(&acc);
	}
	fn matvec(&self, x: &[f32], y: &mut [f32]) {
		for (p, y) in y[..self.out].as_chunks_mut::<P>().0.iter_mut().enumerate() {
			self.run_panel(p, &x[..self.inp], y);
		}
	}
	/// `rows` inputs of `inp` floats to `rows` outputs of `out` floats. Panel outer, row inner:
	/// each panel is read from memory once and then stays in L1 for every row.
	fn gemm(&self, x: &[f32], rows: usize, y: &mut [f32]) {
		for p in 0..self.out / P {
			for r in 0..rows {
				self.run_panel(
					p,
					&x[r * self.inp..][..self.inp],
					&mut y[r * self.out + p * P..][..P],
				);
			}
		}
	}
}

/// Rational tanh with a relative error near 1e-7 (Eigen's single precision form), branch-free so
/// loops over it vectorise.
fn tanh_fast(x: f32) -> f32 {
	let x = x.clamp(-7.905_311, 7.905_311);
	let x2 = x * x;
	let mut p = -2.760_768_5e-16f32;
	for c in [
		2.000_188e-13,
		-8.604_672e-11,
		5.122_297e-8,
		1.485_722_4e-5,
		6.372_619_3e-4,
		4.893_524_6e-3,
	] {
		p = p * x2 + c;
	}
	let mut q = 1.198_258_4e-6f32;
	for c in [1.185_347e-4, 2.268_434_6e-3, 4.893_525e-3] {
		q = q * x2 + c;
	}
	x * p / q
}
fn sigmoid_fast(x: f32) -> f32 {
	0.5 + 0.5 * tanh_fast(0.5 * x)
}

/// Abramowitz and Stegun 7.1.26, absolute error under 1.5e-7.
fn erf(x: f32) -> f32 {
	let a = x.abs();
	let t = 1.0 / (1.0 + 0.327_591_1 * a);
	let poly = t
		* (0.254_829_6
			+ t * (-0.284_496_72 + t * (1.421_413_8 + t * (-1.453_152_1 + t * 1.061_405_4))));
	(1.0 - poly * (-a * a).exp()).copysign(x)
}

/// One GRU step with the ONNX `linear_before_reset` form. `gi` and `gh` hold the z, r and
/// h gate pre-activations of the input and of the hidden state.
fn gru_cell(gi: &[f32], gh: &[f32], h: &mut [f32]) {
	let n = h.len();
	let (iz, ir, ic) = (&gi[..n], &gi[n..2 * n], &gi[2 * n..3 * n]);
	let (hz, hr, hc) = (&gh[..n], &gh[n..2 * n], &gh[2 * n..3 * n]);
	for k in 0..n {
		let z = sigmoid_fast(iz[k] + hz[k]);
		let r = sigmoid_fast(ir[k] + hr[k]);
		let c = tanh_fast(ic[k] + r * hc[k]);
		h[k] = (1.0 - z) * c + z * h[k];
	}
}

fn layer_norm(x: &[f32], gain: &[f32], bias: &[f32], out: &mut [f32]) {
	for (x, out) in x.as_chunks::<CH>().0.iter().zip(out.as_chunks_mut::<CH>().0.iter_mut()) {
		let mean = x.iter().sum::<f32>() / CH as f32;
		let var = x.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / CH as f32;
		let scale = 1.0 / (var + LN_EPS).sqrt();
		for (((o, v), g), b) in out.iter_mut().zip(x).zip(gain).zip(bias) {
			*o = (v - mean) * scale * g + b;
		}
	}
}

struct Block {
	n1: [Vec<f32>; 2],
	/// Per direction, input then recurrent.
	intra_wx: [Mat; 2],
	intra_rh: [Mat; 2],
	p1: Mat,
	n2: [Vec<f32>; 2],
	inter_wx: Mat,
	inter_rh: Mat,
	p2: Mat,
}

/// One convolution of the encoder (and, mirrored, of the decoder) over a range of bins.
struct Conv {
	k: usize,
	stride: usize,
	pad: usize,
	/// First bin, bins in the range, first band, bands it produces.
	lo: usize,
	len: usize,
	band: usize,
	count: usize,
}
const CONVS: [Conv; 3] = [
	Conv { k: 4, stride: 2, pad: 1, lo: 0, len: 64, band: 0, count: 32 },
	Conv { k: 8, stride: 4, pad: 2, lo: 64, len: 64, band: 32, count: 16 },
	Conv { k: 16, stride: 8, pad: 4, lo: 128, len: 128, band: 48, count: 16 },
];
const DEC_CH: usize = 32;

struct Weights {
	enc: [Mat; 3],
	blocks: Vec<Block>,
	/// Transposed convolutions as `[64 in][K * 32]` matrices, and their biases.
	dec: [Mat; 3],
	dec_bias: [Vec<f32>; 3],
	out_w: Vec<f32>,
	out_b: [f32; 2],
}

struct Reader<'a>(&'a [f32]);
impl<'a> Reader<'a> {
	fn take(&mut self, n: usize) -> &'a [f32] {
		let (head, rest) = self.0.split_at(n);
		self.0 = rest;
		head
	}
}

impl Weights {
	fn load() -> Self {
		assert_eq!(WEIGHTS_BYTES.len(), WEIGHT_FLOATS * 4, "weight blob size");
		let words: Vec<u32> = WEIGHTS_BYTES
			.as_chunks::<4>()
			.0
			.iter()
			.map(|b| u32::from_le_bytes(*b))
			.collect();
		let sum = words.iter().fold(0u32, |h, &w| {
			(h.rotate_left(5) ^ w).wrapping_mul(0x9E37_79B1)
		});
		assert_eq!(sum, WEIGHT_CHECKSUM, "weight blob checksum");
		let floats: Vec<f32> = words.iter().map(|&w| f32::from_bits(w)).collect();
		let mut r = Reader(&floats);

		let enc = CONVS.each_ref().map(|c| {
			let w = r.take(CH * 3 * c.k);
			let b = r.take(CH);
			Mat::from_rows(w, 3 * c.k, CH, b)
		});
		let blocks = (0..BLOCKS)
			.map(|_| {
				let n1 = [r.take(CH).to_vec(), r.take(CH).to_vec()];
				let (w, rec, b) = (r.take(2 * 192 * 64), r.take(2 * 192 * 64), r.take(2 * 384));
				let dir = |m: &[f32], d: usize| m[d * 192 * 64..][..192 * 64].to_vec();
				let intra_wx = [0, 1].map(|d| Mat::from_rows(&dir(w, d), 64, 192, &b[d * 384..][..192]));
				let intra_rh = [0, 1]
					.map(|d| Mat::from_rows(&dir(rec, d), 64, 192, &b[d * 384 + 192..][..192]));
				let lin = r.take(128 * CH);
				let p1 = Mat::from_cols(lin, 128, CH, r.take(CH));
				let n2 = [r.take(CH).to_vec(), r.take(CH).to_vec()];
				let (w, rec, b) = (r.take(384 * 64), r.take(384 * 128), r.take(768));
				let inter_wx = Mat::from_rows(w, 64, 384, &b[..384]);
				let inter_rh = Mat::from_rows(rec, 128, 384, &b[384..]);
				let lin = r.take(128 * CH);
				let p2 = Mat::from_cols(lin, 128, CH, r.take(CH));
				Block { n1, intra_wx, intra_rh, p1, n2, inter_wx, inter_rh, p2 }
			})
			.collect();
		let mut dec_bias = [vec![], vec![], vec![]];
		let mut dec_mats = Vec::new();
		for (c, bias) in CONVS.iter().zip(&mut dec_bias) {
			let w = r.take(CH * DEC_CH * c.k);
			*bias = r.take(DEC_CH).to_vec();
			let k = c.k;
			dec_mats.push(Mat::new(CH, k * DEC_CH, &vec![0.0; k * DEC_CH], |i, o| {
				w[i * DEC_CH * k + (o % DEC_CH) * k + o / DEC_CH]
			}));
		}
		let out_w = r.take(2 * DEC_CH).to_vec();
		let b = r.take(2);
		assert!(r.0.is_empty(), "weight blob fully consumed");
		Self {
			enc,
			blocks,
			dec: dec_mats.try_into().ok().expect("three decoder convolutions"),
			dec_bias,
			out_w,
			out_b: [b[0], b[1]],
		}
	}
}

/// Intermediate tensors kept when tracing is on, in the layout noted at each call.
#[derive(Default)]
pub struct Trace(pub Option<Vec<(&'static str, usize, Vec<f32>)>>);
impl Trace {
	fn put(&mut self, name: &'static str, block: usize, data: &[f32]) {
		if let Some(v) = &mut self.0 {
			v.push((name, block, data.to_vec()));
		}
	}
}

struct Scratch {
	feat: Vec<f32>,
	patch: Vec<f32>,
	h: Vec<f32>,
	xin: Vec<f32>,
	tmp: Vec<f32>,
	gi_intra: [Vec<f32>; 2],
	gh_intra: [Vec<f32>; 2],
	hid_intra: [Vec<f32>; 2],
	intra_out: Vec<f32>,
	gi_inter: Vec<f32>,
	gh_inter: Vec<f32>,
	dec: Vec<f32>,
	step: Vec<f32>,
}

pub struct Network {
	w: Weights,
	s: Scratch,
	state: Vec<f32>,
	/// Set `trace.0 = Some(vec![])` to record the tensors the parity tests compare.
	pub trace: Trace,
}
impl Default for Network {
	fn default() -> Self {
		Self::new()
	}
}

impl Network {
	pub fn new() -> Self {
		let z = |n: usize| vec![0.0f32; n];
		Self {
			w: Weights::load(),
			s: Scratch {
				feat: z(3 * BINS),
				patch: z(3 * 16),
				h: z(BANDS * CH),
				xin: z(BANDS * CH),
				tmp: z(BANDS * CH),
				gi_intra: [z(BANDS * 192), z(BANDS * 192)],
				gh_intra: [z(192), z(192)],
				hid_intra: [z(H_INTRA), z(H_INTRA)],
				intra_out: z(BANDS * 2 * H_INTRA),
				gi_inter: z(BANDS * 384),
				gh_inter: z(BANDS * 384),
				dec: z(256 * DEC_CH),
				step: z(16 * DEC_CH),
			},
			state: z(STATE_LEN),
			trace: Trace(None),
		}
	}

	pub fn reset(&mut self) {
		self.state.fill(0.0);
	}

	/// `[4][64][128]` recurrent state.
	pub fn state(&self) -> &[f32] {
		&self.state
	}

	/// One hop. `x` and `xd` are `[257][re, im]`; writes `y` the same way. When any output is not
	/// finite the state is zeroed and `y` is silence.
	pub fn forward(&mut self, x: &[f32], xd: &[f32], y: &mut [f32]) {
		let Self { w, s, state, trace } = self;
		assert!(x.len() == 2 * BINS && xd.len() == 2 * BINS && y.len() == 2 * BINS);

		// Features: compressed magnitude, direction scaled by it.
		for k in 0..BINS {
			let (re, im) = (x[2 * k], x[2 * k + 1]);
			let mag = (re * re + im * im).sqrt().max(1e-8);
			let p = mag.powf(0.3);
			s.feat[k] = re / mag * p;
			s.feat[BINS + k] = im / mag * p;
			s.feat[2 * BINS + k] = p;
		}
		trace.put("feat", 0, &s.feat);

		// Encoder: convolutions along frequency over three bin ranges.
		for (conv, mat) in CONVS.iter().zip(&w.enc) {
			for j in 0..conv.count {
				for ci in 0..3 {
					for k in 0..conv.k {
						let r = (conv.stride * j + k).wrapping_sub(conv.pad);
						s.patch[ci * conv.k + k] = if r < conv.len {
							s.feat[ci * BINS + conv.lo + r]
						} else {
							0.0
						};
					}
				}
				let o = (conv.band + j) * CH;
				mat.matvec(&s.patch, &mut s.h[o..o + CH]);
			}
		}
		trace.put("enc", 0, &s.h);

		for (b, blk) in w.blocks.iter().enumerate() {
			let st = &mut state[b * BANDS * H_INTER..][..BANDS * H_INTER];

			// Intra: bidirectional GRU along the bands.
			layer_norm(&s.h, &blk.n1[0], &blk.n1[1], &mut s.xin);
			trace.put("ln1", b, &s.xin);
			for d in 0..2 {
				blk.intra_wx[d].gemm(&s.xin, BANDS, &mut s.gi_intra[d]);
				s.hid_intra[d].fill(0.0);
			}
			for step in 0..BANDS {
				let bwd = BANDS - 1 - step;
				for (d, band) in [(0, step), (1, bwd)] {
					blk.intra_rh[d].matvec(&s.hid_intra[d], &mut s.gh_intra[d]);
					gru_cell(
						&s.gi_intra[d][band * 192..][..192],
						&s.gh_intra[d],
						&mut s.hid_intra[d],
					);
					s.intra_out[band * 128 + d * H_INTRA..][..H_INTRA]
						.copy_from_slice(&s.hid_intra[d]);
				}
			}
			trace.put("intra", b, &s.intra_out);
			blk.p1.gemm(&s.intra_out, BANDS, &mut s.tmp);
			for (h, t) in s.h.iter_mut().zip(&s.tmp) {
				*h += t;
			}
			trace.put("res1", b, &s.h);

			// Inter: forward GRU along time, one independent 128-wide state per band.
			layer_norm(&s.h, &blk.n2[0], &blk.n2[1], &mut s.xin);
			trace.put("ln2", b, &s.xin);
			blk.inter_wx.gemm(&s.xin, BANDS, &mut s.gi_inter);
			blk.inter_rh.gemm(st, BANDS, &mut s.gh_inter);
			for (band, h) in st.as_chunks_mut::<H_INTER>().0.iter_mut().enumerate() {
				gru_cell(
					&s.gi_inter[band * 384..][..384],
					&s.gh_inter[band * 384..][..384],
					h,
				);
			}
			trace.put("inter", b, st);
			blk.p2.gemm(st, BANDS, &mut s.tmp);
			for (h, t) in s.h.iter_mut().zip(&s.tmp) {
				*h += t;
			}
			trace.put("out", b, &s.h);
		}

		// Decoder: transposed convolutions over band slices, written as `[bin][channel]`.
		for (conv, (mat, bias)) in CONVS.iter().zip(w.dec.iter().zip(&w.dec_bias)) {
			let (bins, out0) = (conv.count * conv.stride, conv.lo);
			for row in s.dec[out0 * DEC_CH..(out0 + bins) * DEC_CH]
				.as_chunks_mut::<DEC_CH>()
				.0
				.iter_mut()
			{
				row.copy_from_slice(bias);
			}
			for j in 0..conv.count {
				let o = (conv.band + j) * CH;
				mat.matvec(&s.h[o..o + CH], &mut s.step[..conv.k * DEC_CH]);
				for k in 0..conv.k {
					let pos = (conv.stride * j + k).wrapping_sub(conv.pad);
					if pos < bins {
						let dst = &mut s.dec[(out0 + pos) * DEC_CH..][..DEC_CH];
						for (d, v) in dst.iter_mut().zip(&s.step[k * DEC_CH..]) {
							*d += v;
						}
					}
				}
			}
		}
		trace.put("dec", 0, &s.dec);
		for v in &mut s.dec {
			*v = 0.5 * *v * (1.0 + erf(*v * std::f32::consts::FRAC_1_SQRT_2));
		}

		// 1x1 convolution to a complex mask, squashed to magnitude below 2, applied to `xd`.
		for k in 0..BINS {
			let g = &s.dec[k.min(255) * DEC_CH..][..DEC_CH];
			let dot = |o: usize| {
				w.out_b[o]
					+ g.iter()
						.zip(&w.out_w[o * DEC_CH..])
						.map(|(a, b)| a * b)
						.sum::<f32>()
			};
			let (mr, mi) = (dot(0), dot(1));
			let mag = (mr * mr + mi * mi).sqrt().max(1e-8);
			let gain = 2.0 * (mag / 2.0).tanh() / mag;
			let (mr, mi) = (mr * gain, mi * gain);
			let (dr, di) = (xd[2 * k], xd[2 * k + 1]);
			y[2 * k] = dr * mr - di * mi;
			y[2 * k + 1] = dr * mi + di * mr;
		}

		if !y.iter().all(|v| v.is_finite()) {
			state.fill(0.0);
			y.fill(0.0);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn approximations_match_std() {
		let (mut et, mut ee) = (0.0f32, 0.0f32);
		for i in -4000..=4000 {
			let x = i as f32 * 0.005;
			et = et.max((tanh_fast(x) - x.tanh()).abs());
		}
		for i in -600..=600 {
			let x = i as f32 * 0.005;
			ee = ee.max((erf(x) - maclaurin_erf(f64::from(x)) as f32).abs());
		}
		eprintln!("max tanh err {et:e}, max erf err {ee:e}");
		assert!(et < 1e-6 && ee < 1e-6);
	}

	/// erf from its Maclaurin series in f64, accurate for |x| < 3 (test only).
	fn maclaurin_erf(x: f64) -> f64 {
		let (mut sum, mut term) = (0.0, x);
		for n in 0..200 {
			sum += term / (2 * n + 1) as f64;
			term *= -x * x / (n + 1) as f64;
		}
		sum * 2.0 / std::f64::consts::PI.sqrt()
	}
}
