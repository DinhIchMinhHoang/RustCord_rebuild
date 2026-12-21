import onnx, os, re, numpy as np, onnxruntime as ort
from onnx import TensorProto, helper
R = r"D:\00_Workspace\Code_Playground\Discord_Rust"
G = R + r"\RustCord-improved\crates\nearfield\tests\golden"
M = r"venv\Lib\site-packages\nearfield\nearfield-v2.3.1.onnx"
OUT = r"port\golden"; os.makedirs(OUT, exist_ok=True)
N_FFT, HOP, T = 512, 128, 12
m = onnx.load(M)
names = []
for n in m.graph.node:
    if n.op_type == "Constant": continue
    for o in n.output:
        if o and o not in [x.name for x in m.graph.output]: names.append(o)
vi = {v.name: v for v in onnx.shape_inference.infer_shapes(m).graph.value_info}
m.graph.output.extend(helper.make_tensor_value_info(o, vi[o].type.tensor_type.elem_type, None) for o in names)
sess = ort.InferenceSession(m.SerializeToString(), providers=["CPUExecutionProvider"])
outn = [o.name for o in sess.get_outputs()]
x = np.fromfile(G + r"\in16k.f32", "<f4")
win = 0.5 - 0.5 * np.cos(2 * np.pi * np.arange(N_FFT) / N_FFT)
buf = np.concatenate([np.zeros(N_FFT // 2, np.float32), x[:(T - 1) * HOP + N_FFT - N_FFT // 2]])
X = np.stack([np.fft.rfft(buf[i * HOP:i * HOP + N_FFT] * win) for i in range(T)]).astype(np.complex64)
Xd = np.zeros_like(X); Xd[2:] = X[:-2]
ri = lambda Z: np.stack([Z.real, Z.imag], -1).astype("<f4")
Xr, Xdr = ri(X), ri(Xd)
st = np.zeros((4, 64, 128), np.float32)
acc = {k: [] for k in outn}; states = []
for t in range(T):
    r = sess.run(None, {"x": Xr[t:t+1], "xd": Xdr[t:t+1], "state": st})
    for k, v in zip(outn, r): acc[k].append(v)
    st = r[outn.index("new_state")]; states.append(st)
idx, seen = [], {}
for k, v in acc.items():
    a = np.stack(v)  # [T, per-hop shape...]
    if a.dtype != np.float32: idx.append(f"{k} | {a.dtype} | {list(a.shape)} | not saved (shape/index plumbing)"); continue
    fn = re.sub(r"[^A-Za-z0-9_.\-]", "_", k.strip("/")); assert fn not in seen, fn; seen[fn] = k
    a.astype("<f4").tofile(f"{OUT}\\{fn}.f32"); idx.append(f"{k} | f32 | {list(a.shape)} | {fn}.f32")
for fn, a in (("in_x", Xr), ("in_xd", Xdr), ("state_after_each_hop", np.stack(states))):
    a.astype("<f4").tofile(f"{OUT}\\{fn}.f32"); idx.append(f"{fn} | f32 | {list(a.shape)} | {fn}.f32")
open(f"{OUT}\\index.txt", "w").write("# tensor | dtype | shape=[hops=12, per-hop shape...] | file\n" + "\n".join(idx) + "\n")
y = np.concatenate(acc["y"]); gy = np.fromfile(G + r"\model_y.f32", "<f4").reshape(8, 257, 2)
gs = np.fromfile(G + r"\model_state_out.f32", "<f4").reshape(4, 64, 128)
print("max|y-golden| (8 hops):", np.abs(y[:8] - gy).max(), " state@8:", np.abs(states[7] - gs).max())
print("input check x vs golden model_x:", np.abs(Xr[:8] - np.fromfile(G + r"\model_x.f32", "<f4").reshape(8, 257, 2)).max())
assert np.abs(y[:8] - gy).max() < 1e-5
