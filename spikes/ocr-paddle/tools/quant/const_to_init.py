"""Prepares a Paddle2ONNX export for ORT's quantizer.

Paddle2ONNX stores weights as Constant nodes (often behind Identity nodes),
which the quantizer does not recognize as weights, so it would only quantize
activations. This moves them into initializers, bypasses the Identities and
upgrades to opset 13, which per-channel QDQ needs.

usage: python -I const_to_init.py <in.onnx> <out.onnx>
"""
import sys
import onnx

m = onnx.load(sys.argv[1])
keep = []
moved = 0
for n in m.graph.node:
    if n.op_type == "Constant" and len(n.attribute) == 1 and n.attribute[0].name == "value":
        t = n.attribute[0].t
        t.name = n.output[0]
        m.graph.initializer.append(t)
        moved += 1
    else:
        keep.append(n)
del m.graph.node[:]
m.graph.node.extend(keep)
# Identity(initializer) -> rename consumers to read the initializer directly.
inits = {i.name for i in m.graph.initializer}
alias = {}
nodes = []
for n in m.graph.node:
    if n.op_type == "Identity" and n.input[0] in inits and n.output[0] not in {o.name for o in m.graph.output}:
        alias[n.output[0]] = n.input[0]
    else:
        nodes.append(n)
for n in nodes:
    for i, name in enumerate(n.input):
        while name in alias:
            name = alias[name]
        n.input[i] = name
del m.graph.node[:]
m.graph.node.extend(nodes)
# IR < 4 requires every initializer to be a graph input as well.
m.ir_version = max(m.ir_version, 7)
# Per-channel QDQ needs opset 13 (axis attribute on DequantizeLinear).
from onnx import version_converter
m = version_converter.convert_version(m, 13)
onnx.save(m, sys.argv[2])
print("moved", moved, "constants, removed", len(alias), "identities")
