"""Blob = float32 LE initializers concatenated in order of first use in the graph (topological node order),
each tensor row-major in its ONNX shape. int64 initializers go to the index as values only."""
import onnx, hashlib, numpy as np
from onnx import numpy_helper
m = onnx.load(r"venv\Lib\site-packages\nearfield\nearfield-v2.3.1.onnx")
inits = {i.name: i for i in m.graph.initializer}
order = []
for n in m.graph.node:
    for i in n.input:
        if i in inits and i not in order: order.append(i)
order += [k for k in inits if k not in order]  # unused ones last
blob, idx, off = [], ["# name | dtype | shape | offset_floats (or value for int64)"], 0
for k in order:
    a = numpy_helper.to_array(inits[k])
    if a.dtype == np.float32:
        idx.append(f"{k} | f32 | {list(a.shape)} | {off}")
        blob.append(a.astype("<f4").ravel()); off += a.size
    elif a.dtype == np.int64:
        idx.append(f"{k} | i64 | {list(a.shape)} | value={a.tolist()}")
    else: raise SystemExit(f"unexpected dtype {k} {a.dtype}")
b = np.concatenate(blob).astype("<f4").tobytes()
open(r"port\nearfield-v2.3.1.weights", "wb").write(b)
open(r"port\weights_index.txt", "w").write("\n".join(idx) + "\n")
print("floats", off, "bytes", len(b), "sha256", hashlib.sha256(b).hexdigest())
