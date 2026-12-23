"""Dynamic int8 quantisation (per channel) of an fp32 ONNX model.

    python -I quantize.py in.onnx out.onnx

Same scheme as the Xenova/onnx-community "model_quantized" files that worked
best in embed-bench: int8 weights per output channel, activations quantised at
run time. Gather (token embeddings) is quantised too, which is what shrinks
the XLM-R text tower.
"""
import os
import sys

from onnxruntime.quantization import QuantType, quantize_dynamic

src, dst = sys.argv[1], sys.argv[2]
quantize_dynamic(src, dst, per_channel=True, weight_type=QuantType.QInt8, op_types_to_quantize=["MatMul", "Gemm", "Gather"])
print(f"{src}: {os.path.getsize(src) / 1e6:.1f} MB -> {dst}: {os.path.getsize(dst) / 1e6:.1f} MB")
