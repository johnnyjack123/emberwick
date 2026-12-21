"""Static int8 (QDQ) quantization of the PP-OCRv5 rec model, calibrated on
preprocessed crops dumped by `ocr-paddle dump-rec`."""
import sys, glob
import numpy as np
from onnxruntime.quantization import (CalibrationDataReader, CalibrationMethod, QuantFormat,
                                      QuantType, quantize_static)
from onnxruntime.quantization.shape_inference import quant_pre_process


class Reader(CalibrationDataReader):
    def __init__(self, files, name):
        self.files = iter(files)
        self.name = name

    def get_next(self):
        f = next(self.files, None)
        return None if f is None else {self.name: np.load(f)}


src, dst, npy_dir = sys.argv[1:4]
per_channel = len(sys.argv) <= 4 or sys.argv[4] != "tensor"
pre = dst.replace(".onnx", ".pre.onnx")
quant_pre_process(src, pre, skip_symbolic_shape=True)
files = sorted(glob.glob(npy_dir + "/*.npy"))
print("calibration tensors:", len(files))
quantize_static(pre, dst, Reader(files, "x"), quant_format=QuantFormat.QDQ,
                activation_type=QuantType.QUInt8, weight_type=QuantType.QInt8,
                per_channel=per_channel, calibrate_method=CalibrationMethod.MinMax)
print("saved", dst)
