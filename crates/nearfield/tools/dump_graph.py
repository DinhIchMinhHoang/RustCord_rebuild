import onnx, sys, collections
from onnx import numpy_helper, helper
M = r"venv\Lib\site-packages\nearfield\nearfield-v2.3.1.onnx"
m = onnx.load(M)
g = m.graph
inits = {i.name: i for i in g.initializer}
out = []
def attrs(n):
    r = []
    for a in n.attribute:
        v = helper.get_attribute_value(a)
        if isinstance(v, onnx.TensorProto):
            arr = numpy_helper.to_array(v); v = f"tensor{list(arr.shape)} {arr.dtype} " + (str(arr.tolist()) if arr.size <= 8 else "...")
        elif isinstance(v, bytes): v = v.decode()
        elif isinstance(v, onnx.GraphProto): v = f"<graph {v.name}>"
        elif isinstance(v, list): v = [x.decode() if isinstance(x, bytes) else x for x in v]
        r.append(f"{a.name}={v}")
    return ", ".join(r)
def dump(graph, ind, seen):
    for n in graph.node:
        out.append(f"{ind}[{n.op_type}] {n.name}  in={list(n.input)} out={list(n.output)}")
        if n.attribute: out.append(f"{ind}    attrs: {attrs(n)}")
        for i in n.input:
            if i in inits and i not in seen:
                seen.add(i); t = inits[i]
                out.append(f"{ind}    init {i}: shape={list(t.dims)} dtype={onnx.TensorProto.DataType.Name(t.data_type)}")
        for a in n.attribute:
            if a.type == onnx.AttributeProto.GRAPH:
                out.append(f"{ind}  --- subgraph attr '{a.name}' ---")
                dump(a.g, ind + "    ", seen)
out.append(f"opset={[(o.domain,o.version) for o in m.opset_import]} ir={m.ir_version} producer={m.producer_name}")
for t, nm in ((g.input, "INPUT"), (g.output, "OUTPUT")):
    for v in t:
        d = [x.dim_param or x.dim_value for x in v.type.tensor_type.shape.dim]
        out.append(f"{nm} {v.name} {d} {onnx.TensorProto.DataType.Name(v.type.tensor_type.elem_type)}")
dump(g, "", set())
unused = [k for k in inits]
out.append("OPCOUNTS(top): " + str(dict(collections.Counter(n.op_type for n in g.node))))
def allnodes(gr):
    for n in gr.node:
        yield n
        for a in n.attribute:
            if a.type == onnx.AttributeProto.GRAPH: yield from allnodes(a.g)
out.append("OPCOUNTS(all): " + str(dict(collections.Counter(n.op_type for n in allnodes(g)))))
open(r"port\graph.txt", "w").write("\n".join(out))
print(len(out), "lines")

ARCH = r"""
=== ARCHITECTURE (T = frames; golden hop = 1 frame, 128-sample hop, 512 FFT, 257 bins) ===
No top-level If exists in this ONNX (opset 17, 0 subgraphs): frames==1 and frames>1 run the identical graph;
all Reshape/Shape plumbing is dynamic in T, so T=1 chained == T=8 batch (verified, max diff 2e-9).
(Shape/Gather/Unsqueeze/Concat/Constant/Reshape/Transpose/Squeeze nodes are pure plumbing; real math below.)
Layout below is per frame, batch 1.
1. Features (x[T,257,2] = re,im): mag=clip(sqrt(re^2+im^2), min=1e-8); p=mag^0.3; ch0=re/mag*p, ch1=im/mag*p, ch2=p
   -> [1,3,T,257]. (xd is NOT used here.)
2. Encoder: 3 Conv2d (kernel 1xK along freq) on disjoint bin ranges (bins 0:64, 64:128, 128:256; bin 256 dropped):
   enc.0 k4 s2 p1 on [0:64]   -> [1,64,T,32]; enc.1 k8 s4 p2 on [64:128] -> [1,64,T,16]; enc.2 k16 s8 p4 on [128:256] -> [1,64,T,16].
   concat last axis -> [1,64ch,T,64 bands]; transpose perm[0,2,3,1] -> h[1,T,64 bands,64 ch]. (No activation after enc convs.)
3. 4 identical blocks b=0..3 (weights m.blocks.b.*), residual, on h[1,T,F=64,C=64]:
   a) n1 = LayerNorm(h over C, eps 1e-5, affine). intra: for each (t) a bidirectional GRU (hid 64, in 64) runs ALONG the 64
      bands (seq=F, batch=T), zero initial state; output [F,T,2,64] -> concat(fwd,bwd) -> [T,F,128]; p1 Linear 128->64 (MatMul W[128,64] + bias).
      h = h + p1(...)
   b) n2 = LayerNorm(h). inter: forward GRU (hid 128, in 64) runs ALONG TIME (seq=T, batch=F=64 bands), initial hidden
      = state[b] ([64,128]); output [T,F,128]; final hidden -> new_state[b]. p2 Linear 128->64 (+bias). h = h + p2(...)
   new_state = concat over b of final hidden of inter GRU b: [4,64,128].
4. Decoder: h -> [1,64ch,T,64 bands]; 3 ConvTranspose2d (1xK) on band slices [0:32],[32:48],[48:64]:
   dec.0 k4 s2 p1 -> [32ch,64]; dec.1 k8 s4 p2 -> [32,64]; dec.2 k16 s8 p4 -> [32,128]; (no output_padding) concat freq -> [32,256].
   GELU exact: 0.5*x*(1+erf(x/sqrt2)); out Conv 1x1 32->2 -> [2,T,256]; bin 256 = copy of last (bin 255) -> [2,T,257].
5. Mask: m=(mr,mi); |m|=clip(sqrt(mr^2+mi^2),1e-8); g=2*tanh(|m|/2)/|m|; (Mr,Mi)=(mr*g, mi*g)  (magnitude squashed to (0,2)).
   y = complex(xd) * complex(M): yr = xdr*Mr - xdi*Mi ; yi = xdr*Mi + xdi*Mr  -> y[T,257,2]. Mask is applied to the DELAYED
   spectrum xd (caller supplies xd = x delayed by 2 hops for 'fast'), not to x.
"""
NOTES = r"""
=== NUMERICALLY SUBTLE ===
- GRU (ONNX): gate order in W/R/B is z, r, h (update, reset, hidden). Activations default sigmoid, tanh. linear_before_reset=1:
  z=s(Wz x+Rz h+Wbz+Rbz); r=s(Wr x+Rr h+Wbr+Rbr); n=tanh(Wh x+Wbh + r*(Rh h+Rbh)); h'=(1-z)*n+z*h.
- B shape [dirs,6H] = per dir [Wb(z,r,h) | Rb(z,r,h)]. W [dirs,3H,in], R [dirs,3H,H], row-major (out,in) -> y=W@x.
  Intra GRU: dirs=2, index 0 forward, 1 reverse (seq reversed, outputs stored at original positions); concat order = [fwd(64), bwd(64)].
  Intra initial state zero (ConstantOfShape 0.0); inter initial h = state[b] [1,64,128] (batch=64 bands).
- Linear weights are MatMul inits onnx::MatMul_* [128,64] (in,out): y = x @ W + bias (bias added after, separate init m.blocks.b.p1/p2.bias).
- LayerNorm eps = 9.999999747e-06 (1e-5 as f32), axis=-1 (64 ch), biased variance, stash_type default.
- Erf-GELU exact (not tanh approx). Clip: only min=1e-8 (f32 9.99999993922529e-09), no max, applied to magnitude before pow/div.
- Pow 0.3 on clipped mag; compress dir = re/mag.
- ConvTranspose: no output_padding attr (0); weight layout [Cin,Cout,1,K]; pads [0,p,0,p] shrink the output: out=(in-1)*s-2p+K.
- Conv pads are zero-pad both sides (p), weights [Cout,Cin=3,1,K].
- tanh mask: 2*tanh(|m|/2)/|m| with |m| clipped >=1e-8.
- Output bin 256 duplicated from bin 255 (Slice [-1:] concat). Input bin 256 ignored by encoder.
- Weights count: all f32; no int64 initializers (shape consts are Constant nodes, folded in the port).
"""
open(r"port\graph.txt", "a").write(ARCH + NOTES)
