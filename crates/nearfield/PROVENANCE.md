# Provenance

- Model: Nearfield v2.3.1, "fast" network (2 frames look-ahead), by Ground State Foundry.
  Source: https://github.com/Ground-State-Foundry/nearfield, tag `v2.3.1`,
  commit `6cf7da486b225a6e926b58b08c4f2ee837f39d50`. Licence: Apache-2.0 (`LICENSE-APACHE`, `NOTICE`
  copied from that checkout).
- Upstream file: `nearfield-v2.3.1.onnx`, sha256 `9dc6dfd7ad45b22b20a5de58bb56bcd3865faabc2afc8b6c3ef8a2d6833c293d`.
  The ONNX file is not shipped here.
- `src/nearfield-v2.3.1.weights`: 627,810 little-endian f32 (2,511,240 bytes), sha256
  `30b55ee23c0e0535fd063fb7292d9cc0fad824d94479d07725f71f3fcdab7402`. Produced by `tools/export_weights.py`
  (initializers in order of first use in the graph; `weights_index.txt` of that run gives each name,
  shape and offset). `tools/dump_graph.py` printed the graph that `src/net.rs` follows.
- `tests/golden/layers/*.f32`: the first 3 hops of per-node tensors from onnxruntime, made by
  `tools/golden_layers.py` and cut to 3 hops. `tests/golden/gen.py` made the other files there.
- `src/net.rs` and `src/dsp.rs` are a clean hand port of the graph and of `nearfield/core.py` (post=None).
