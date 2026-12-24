"""Quantized and half-precision variants of the exported graphs."""
import argparse
import sys
from pathlib import Path

import numpy as np
import onnx
from onnx import numpy_helper, helper, TensorProto


def int8(src: Path, dst: Path, per_channel: bool):
    from onnxruntime.quantization import QuantType, quantize_dynamic
    quantize_dynamic(str(src), str(dst), weight_type=QuantType.QInt8, op_types_to_quantize=["MatMul"],
                     per_channel=per_channel)


def int4(src: Path, dst: Path, block: int):
    from onnxruntime.quantization.matmul_nbits_quantizer import DefaultWeightOnlyQuantConfig, MatMulNBitsQuantizer
    model = onnx.load(str(src))
    cfg = DefaultWeightOnlyQuantConfig(block_size=block, is_symmetric=True, accuracy_level=4)
    q = MatMulNBitsQuantizer(model, algo_config=cfg)
    q.process()
    q.model.save_model_to_file(str(dst), use_external_data_format=False)


def fp16_storage(src: Path, dst: Path):
    """Weights stored as fp16, Cast to fp32 in the graph: ORT folds the casts at load (fp32 compute)."""
    model = onnx.load(str(src))
    g = model.graph
    new_inits, casts = [], []
    for init in list(g.initializer):
        if init.data_type != TensorProto.FLOAT:
            new_inits.append(init)
            continue
        arr = numpy_helper.to_array(init)
        if arr.size < 1024:
            new_inits.append(init)
            continue
        half = arr.astype(np.float16)
        new_inits.append(numpy_helper.from_array(half, init.name + "_fp16"))
        casts.append(helper.make_node("Cast", [init.name + "_fp16"], [init.name], to=TensorProto.FLOAT,
                                      name=init.name + "_cast"))
    del g.initializer[:]
    g.initializer.extend(new_inits)
    nodes = list(g.node)
    del g.node[:]
    g.node.extend(casts + nodes)
    onnx.save(model, str(dst))


def fp16_compute(src: Path, dst: Path):
    from onnxconverter_common import float16
    model = onnx.load(str(src))
    m16 = float16.convert_float_to_float16(model, keep_io_types=True, disable_shape_infer=False)
    onnx.save(m16, str(dst))


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("mode", choices=["int8", "int8pc", "int4", "fp16w", "fp16"])
    ap.add_argument("src")
    ap.add_argument("dst")
    ap.add_argument("--block", type=int, default=32)
    a = ap.parse_args()
    src, dst = Path(a.src), Path(a.dst)
    {"int8": lambda: int8(src, dst, False), "int8pc": lambda: int8(src, dst, True),
     "int4": lambda: int4(src, dst, a.block), "fp16w": lambda: fp16_storage(src, dst),
     "fp16": lambda: fp16_compute(src, dst)}[a.mode]()
    print(f"{dst.name}: {dst.stat().st_size / 1e6:.1f} MB")
