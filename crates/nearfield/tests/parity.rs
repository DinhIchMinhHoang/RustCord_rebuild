use nearfield::net::Network;
use nearfield::{BINS, HOP, LATENCY, Nearfield};
use std::time::Instant;

fn golden(path: &str) -> Vec<f32> {
	let p = format!("{}/tests/golden/{path}", env!("CARGO_MANIFEST_DIR"));
	let bytes = std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"));
	bytes
		.as_chunks::<4>()
		.0
		.iter()
		.map(|b| f32::from_le_bytes(*b))
		.collect()
}

fn max_err(a: &[f32], b: &[f32]) -> f32 {
	assert_eq!(a.len(), b.len());
	a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

fn rel_rms(a: &[f32], reference: &[f32]) -> f32 {
	assert_eq!(a.len(), reference.len());
	let num: f32 = a.iter().zip(reference).map(|(a, b)| (a - b) * (a - b)).sum();
	let den: f32 = reference.iter().map(|b| b * b).sum();
	(num / den).sqrt()
}

fn run_all(nf: &mut Nearfield, audio: &[f32]) -> Vec<f32> {
	let mut out = Vec::new();
	nf.process(audio, &mut out);
	nf.flush(&mut out);
	out
}

#[test]
fn layers_match_onnx_for_three_hops() {
	let (x, xd) = (golden("layers/in_x.f32"), golden("layers/in_xd.f32"));
	let states = golden("layers/state_after_each_hop.f32");
	let mut net = Network::new();
	let mut worst = 0.0f32;
	let mut y = vec![0.0; 2 * BINS];
	for t in 0..3 {
		net.trace.0 = Some(vec![]);
		net.forward(&x[t * 514..][..514], &xd[t * 514..][..514], &mut y);
		let trace = net.trace.0.take().unwrap();
		let get = |name: &str, block: usize| {
			&trace
				.iter()
				.find(|(n, b, _)| *n == name && *b == block)
				.unwrap_or_else(|| panic!("no tap {name}"))
				.2
		};
		let mut check = |what: String, mine: &[f32], file: &str| {
			let g = golden(&format!("layers/{file}.f32"));
			let g = &g[t * mine.len()..][..mine.len()];
			let e = max_err(mine, g);
			println!("hop {t} {what}: max abs err {e:e}");
			worst = worst.max(e);
			assert!(e < 1e-4, "hop {t} {what}: {e}");
		};
		check("feat".into(), get("feat", 0), "Concat_output_0");
		check("enc".into(), get("enc", 0), "Transpose_output_0");
		for b in 0..4 {
			let s = if b == 0 { String::new() } else { format!("_{b}") };
			let files = [
				("ln1", format!("n1{s}_LayerNormalization_output_0")),
				("intra", format!("intra{s}_Transpose_2_output_0")),
				("res1", format!("Add_{}_output_0", 2 * b + 1)),
				("ln2", format!("n2{s}_LayerNormalization_output_0")),
				("inter", format!("inter{s}_Transpose_1_output_0")),
				("out", format!("Add_{}_output_0", 2 * b + 2)),
			];
			for (name, file) in files {
				check(format!("block {b} {name}"), get(name, b), &file);
			}
		}
		// Decoder map before GELU: mine is [bin][channel], the graph's [channel][bin].
		let dec = get("dec", 0);
		let transposed: Vec<f32> = (0..32)
			.flat_map(|c| (0..256).map(move |k| (c, k)))
			.map(|(c, k)| dec[k * 32 + c])
			.collect();
		check("decoder".into(), &transposed, "Concat_18_output_0");
		let e = max_err(net.state(), &states[t * 32768..][..32768]);
		println!("hop {t} state: max abs err {e:e}");
		assert!(e < 1e-4);
	}
	println!("worst layer error {worst:e}");
}

#[test]
fn model_matches_onnx_for_eight_hops() {
	let (x, xd) = (golden("model_x.f32"), golden("model_xd.f32"));
	let (gy, gs) = (golden("model_y.f32"), golden("model_state_out.f32"));
	let mut net = Network::new();
	let mut y = vec![0.0; 8 * 514];
	for t in 0..8 {
		net.forward(&x[t * 514..][..514], &xd[t * 514..][..514], &mut y[t * 514..][..514]);
	}
	let (ry, rs) = (rel_rms(&y, &gy), rel_rms(net.state(), &gs));
	println!("y rel_rms {ry:e} (max abs {:e}), state rel_rms {rs:e}", max_err(&y, &gy));
	assert!(ry < 1e-4 && rs < 1e-4);
}

#[test]
fn pipeline_matches_reference() {
	let (input, reference) = (golden("in16k.f32"), golden("out16k.f32"));
	let out = run_all(&mut Nearfield::new(), &input);
	assert_eq!(out.len(), reference.len());
	let r = rel_rms(&out, &reference);
	println!("pipeline rel_rms {r:e}, max abs {:e}", max_err(&out, &reference));
	assert!(r <= 0.01);
}

#[test]
fn chunk_size_does_not_matter() {
	let input = golden("in16k.f32");
	let whole = run_all(&mut Nearfield::new(), &input);
	let mut nf = Nearfield::new();
	let (mut out, mut at, mut seed) = (Vec::new(), 0, 12345u32);
	while at < input.len() {
		seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
		let n = (1 + (seed >> 8) as usize % 700).min(input.len() - at);
		nf.process(&input[at..at + n], &mut out);
		at += n;
	}
	nf.flush(&mut out);
	assert_eq!(out.len(), whole.len());
	let e = max_err(&out, &whole);
	println!("chunk invariance max abs diff {e:e}");
	assert!(e < 1e-5);
}

#[test]
fn emitted_count_follows_the_law() {
	let input = golden("in16k.f32");
	let mut nf = Nearfield::new();
	let mut out = Vec::new();
	for n in 1..4000usize {
		nf.process(&input[n - 1..n], &mut out);
		assert_eq!(out.len(), (HOP * (n / HOP)).saturating_sub(5 * HOP), "after {n} samples");
	}
	for n in [0usize, 1, 100, 127, 128, 255, 256, 257, 640, 768, 1000, 4000] {
		nf.reset();
		let mut out = Vec::new();
		nf.process(&input[..n], &mut out);
		nf.flush(&mut out);
		assert_eq!(out.len(), n, "flush after {n} samples");
	}
	assert_eq!(LATENCY, 768);
}

#[test]
fn silence_stays_silent() {
	let out = run_all(&mut Nearfield::new(), &vec![0.0; 16_000]);
	assert_eq!(out.len(), 16_000);
	assert!(out.iter().all(|v| v.abs() < 1e-4));
}

#[test]
#[ignore = "timing, run with --release -- --ignored rtf --nocapture"]
fn rtf() {
	let input = golden("in16k.f32");
	let mut nf = Nearfield::new();
	let mut out = Vec::with_capacity(HOP);
	let (mut times, mut at) = (Vec::new(), 0);
	while times.len() < 20 * 16_000 / HOP {
		let chunk: Vec<f32> = (0..HOP).map(|i| input[(at + i) % input.len()]).collect();
		at += HOP;
		out.clear();
		let t0 = Instant::now();
		nf.process(&chunk, &mut out);
		times.push(t0.elapsed().as_secs_f64() * 1e3);
	}
	let times = &times[16..]; // the first calls only fill the buffer
	let mut sorted = times.to_vec();
	sorted.sort_by(f64::total_cmp);
	let mean = times.iter().sum::<f64>() / times.len() as f64;
	let p99 = sorted[sorted.len() * 99 / 100];
	println!(
		"per hop: mean {mean:.3} ms, p99 {p99:.3} ms, max {:.3} ms; rtf {:.3} (hop = 8 ms)",
		sorted[sorted.len() - 1],
		mean / 8.0
	);
}
