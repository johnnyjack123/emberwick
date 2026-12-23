"""Weight-only quantisation that keeps activations in fp32.

    python -I quantize_q4.py q4      in.onnx out.onnx   (MatMul -> 4-bit MatMulNBits, block 32)
    python -I quantize_q4.py gather8 in.onnx out.onnx   (token embedding table -> int8)

Dynamic int8 (`quantize.py`) also quantises activations per tensor at run time,
which costs vision transformers a lot of accuracy (see RESULTS.md). 4-bit
weights with fp32 activations are what the onnx-community `*_q4` files use.
`gather8` shrinks the large multilingual vocabularies (SigLIP 2: 256k x 768),
which `*_q4` leaves in fp32; only the looked-up rows are dequantised.
"""
import os
import sys

import onnx
from onnxruntime.quantization import QuantType, quantize_dynamic
from onnxruntime.quantization.matmul_nbits_quantizer import MatMulNBitsQuantizer

mode, src, dst = sys.argv[1], sys.argv[2], sys.argv[3]
if mode == "q4":
    q = MatMulNBitsQuantizer(onnx.load(src), block_size=32, is_symmetric=True)
    q.process()
    q.model.save_model_to_file(dst, use_external_data_format=False)
elif mode == "gather8":
    quantize_dynamic(src, dst, weight_type=QuantType.QInt8, op_types_to_quantize=["Gather"])
else:
    raise SystemExit(f"unknown mode {mode}")
print(f"{src}: {os.path.getsize(src) / 1e6:.1f} MB -> {dst}: {os.path.getsize(dst) / 1e6:.1f} MB")
