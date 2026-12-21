"""Golden data for Nearfield. Run: latency-bench/nearfield/venv/Scripts/python.exe -I gen.py"""
import os
import numpy as np
import onnxruntime as ort
from nearfield import Nearfield
from nearfield.core import SR, HOP, N_FFT, N_BINS
from nearfield.weights import model_path

D = os.path.dirname(os.path.abspath(__file__))
rng = np.random.default_rng(1234)
n = 3 * SR
t = np.arange(n) / SR
f0 = 120 + 30 * np.sin(2 * np.pi * 0.7 * t)                 # F0 contour
ph = 2 * np.pi * np.cumsum(f0) / SR
am = 0.5 * (1 + np.sin(2 * np.pi * 4 * t - np.pi / 2))      # 4 Hz syllable AM
voice = np.zeros(n)
for k in range(1, 40):
    fk = k * f0
    g = sum(np.exp(-0.5 * ((fk - c) / b) ** 2) for c, b in ((700, 150), (1200, 200)))
    voice += g / k * np.sin(k * ph) * (fk < 7500)
voice = 0.2 * voice / np.abs(voice).max() * am
x = voice + 0.01 * rng.standard_normal(n)
b0, b1 = int(1.0 * SR), int(2.0 * SR)                       # 1 s noise-only burst (voice muted)
x[b0:b1] = 0.05 * rng.standard_normal(b1 - b0) + 0.01 * rng.standard_normal(b1 - b0)
x = x.astype("<f4")
x.tofile(f"{D}/in16k.f32")

nf = Nearfield(post=None, model="fast", threads=1)
out = [nf.process(x[i:i + HOP]) for i in range(0, n, HOP)] + [nf.flush()]
y = np.concatenate(out).astype("<f4")
assert len(y) == len(x), (len(y), len(x))
y.tofile(f"{D}/out16k.f32")
v = np.ones(n, bool); v[b0:b1] = False
r = np.sqrt((y[v] ** 2).mean() / (x[v] ** 2).mean())
print("rms ratio voiced", r)
assert r >= 0.3, "output too quiet"

# model I/O, 8 hops, state zeros
T = 8
win = 0.5 - 0.5 * np.cos(2 * np.pi * np.arange(N_FFT) / N_FFT)
buf = np.concatenate([np.zeros(N_FFT // 2, np.float32), x[:(T - 1) * HOP + N_FFT - N_FFT // 2]])
X = np.stack([np.fft.rfft(buf[i * HOP:i * HOP + N_FFT] * win) for i in range(T)]).astype(np.complex64)
Xd = np.zeros_like(X); Xd[2:] = X[:-2]
ri = lambda Z: np.stack([Z.real, Z.imag], -1).astype("<f4")
sess = ort.InferenceSession(model_path("fast"), providers=["CPUExecutionProvider"])
yo, so = sess.run(None, {"x": ri(X), "xd": ri(Xd), "state": np.zeros((4, 64, 128), np.float32)})
for name, a in (("model_x", ri(X)), ("model_xd", ri(Xd)), ("model_y", yo), ("model_state_out", so)):
    np.asarray(a, "<f4").tofile(f"{D}/{name}.f32")
print("shapes", ri(X).shape, yo.shape, so.shape)
