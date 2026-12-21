"""Converts an ONNX model to fp16 weights/activations, keeping fp32 inputs/outputs."""
import sys, collections
import onnx
from onnxconverter_common import float16

src, dst = sys.argv[1], sys.argv[2]
m = onnx.load(src)
print("opset", [(o.domain, o.version) for o in m.opset_import], "ir", m.ir_version)
print("ops", collections.Counter(n.op_type for n in m.graph.node).most_common(40))
m16 = float16.convert_float_to_float16(m, keep_io_types=True)
onnx.save(m16, dst)
print("saved", dst)
