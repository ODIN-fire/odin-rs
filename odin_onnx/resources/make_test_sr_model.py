# Copyright 2026 Peter Mehlitz
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#    http://apache.org
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

# creates test_sr_nearest_x2.onnx - a minimal "super resolution" test model (2x nearest neighbor Resize of a [1,3,H,W]
# float input) for the odin_onnx img2img and odin_image super_res tests (copy). The protobuf is encoded directly so that this does not need the
# onnx python package. Usage: python3 make_test_sr_model.py <output-file>
import struct, sys

def varint(n):
    out = bytearray()
    while True:
        b = n & 0x7f; n >>= 7
        if n: out.append(b | 0x80)
        else: out.append(b); return bytes(out)

def key(field, wire): return varint((field << 3) | wire)
def vint(field, n): return key(field, 0) + varint(n)
def ldelim(field, data): return key(field, 2) + varint(len(data)) + data
def string(field, s): return ldelim(field, s.encode())

def dim_value(n): return ldelim(1, vint(1, n))      # TensorShapeProto.dim { dim_value }
def dim_param(s): return ldelim(1, string(2, s))    # TensorShapeProto.dim { dim_param }

def value_info(name, dims):
    shape = b"".join(dims)
    tensor_type = vint(1, 1) + ldelim(2, shape)      # elem_type FLOAT, shape
    return string(1, name) + ldelim(2, ldelim(1, tensor_type))

scales = string(8, "scales") + vint(1, 4) + vint(2, 1) + ldelim(9, struct.pack("<4f", 1, 1, 2, 2)) # name, dims, FLOAT, raw_data
mode = string(1, "mode") + ldelim(4, b"nearest") + vint(20, 3)                                   # name, s, type STRING
node = string(1, "x") + string(1, "") + string(1, "scales") + string(2, "y") + string(3, "upscale") + string(4, "Resize") + ldelim(5, mode)

graph = (ldelim(1, node) + string(2, "nearest_x2") + ldelim(5, scales)
         + ldelim(11, value_info("x", [dim_value(1), dim_value(3), dim_param("h"), dim_param("w")]))
         + ldelim(12, value_info("y", [dim_value(1), dim_value(3), dim_param("h2"), dim_param("w2")])))
model = vint(1, 8) + string(2, "odin_image test") + ldelim(7, graph) + ldelim(8, string(1, "") + vint(2, 17))

with open(sys.argv[1], "wb") as f: f.write(model)
