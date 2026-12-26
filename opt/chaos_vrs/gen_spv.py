#!/usr/bin/env python3
"""Generate valid SPIR-V 1.0 vertex & heavy ALU fragment shaders for chaos_vk_bench."""
import struct
import sys

MAGIC = 0x07230203
VERSION = 0x00010000

def op(opcode, *words):
    return [((len(words) + 1) << 16) | opcode, *words]

def enc_str(s):
    b = s.encode("utf-8") + b"\x00"
    while len(b) % 4:
        b += b"\x00"
    return list(struct.unpack(f"<{len(b)//4}I", b))

def f32(v):
    return struct.unpack("<I", struct.pack("<f", v))[0]

def emit_header(bound, body):
    return [MAGIC, VERSION, 0, bound, 0] + body

def build_vert_spv():
    """
    #version 450
    void main() {
        vec2 p = vec2((gl_VertexIndex & 1) * 4.0 - 1.0, (gl_VertexIndex & 2) * 2.0 - 1.0);
        gl_Position = vec4(p, 0.5, 1.0);
    }
    """
    # IDs
    T_VOID, T_FN, T_F32, T_VEC4, T_I32 = 1, 2, 3, 4, 5
    T_PTR_IN_I32, T_PTR_OUT_VEC4 = 6, 7
    V_VID, V_POS = 8, 9
    C_I1, C_I2 = 10, 11
    C_F4, C_F2, C_F1, C_F05 = 12, 13, 14, 15
    FN_MAIN, L_ENTRY = 16, 17
    R_VID, R_A1, R_A2, R_FX, R_FY, R_X0, R_X, R_Y0, R_Y, R_POS = 18, 19, 20, 21, 22, 23, 24, 25, 26, 27
    # BuiltIn Position needs struct gl_PerVertex for Vulkan SPIR-V 1.0 compliance!
    T_PERVERT, T_PTR_OUT_PV, V_PV, C_I0, R_PTR_POS = 28, 29, 30, 31, 32

    w = []
    w += op(17, 1)  # OpCapability Shader
    w += op(14, 0, 1)  # OpMemoryModel Logical GLSL450
    w += op(15, 0, FN_MAIN, *enc_str("main"), V_PV, V_VID)  # OpEntryPoint Vertex
    w += op(72, T_PERVERT, 0, 11, 0)  # OpMemberDecorate %PerVert 0 BuiltIn Position
    w += op(71, T_PERVERT, 2)  # OpDecorate %PerVert Block
    w += op(71, V_VID, 11, 42)  # OpDecorate %vid BuiltIn VertexIndex

    w += op(19, T_VOID)  # OpTypeVoid
    w += op(33, T_FN, T_VOID)  # OpTypeFunction
    w += op(22, T_F32, 32)  # OpTypeFloat 32
    w += op(23, T_VEC4, T_F32, 4)  # OpTypeVector vec4
    w += op(21, T_I32, 32, 1)  # OpTypeInt 32 1
    w += op(30, T_PERVERT, T_VEC4)  # OpTypeStruct
    w += op(32, T_PTR_IN_I32, 1, T_I32)  # Input
    w += op(32, T_PTR_OUT_PV, 3, T_PERVERT)  # Output struct
    w += op(32, T_PTR_OUT_VEC4, 3, T_VEC4)  # Output vec4

    w += op(59, T_PTR_IN_I32, V_VID, 1)
    w += op(59, T_PTR_OUT_PV, V_PV, 3)

    w += op(43, T_I32, C_I0, 0)
    w += op(43, T_I32, C_I1, 1)
    w += op(43, T_I32, C_I2, 2)
    w += op(43, T_F32, C_F4, f32(4.0))
    w += op(43, T_F32, C_F2, f32(2.0))
    w += op(43, T_F32, C_F1, f32(1.0))
    w += op(43, T_F32, C_F05, f32(0.5))

    w += op(54, T_VOID, FN_MAIN, 0, T_FN)
    w += op(248, L_ENTRY)
    w += op(61, T_I32, R_VID, V_VID)
    w += op(199, T_I32, R_A1, R_VID, C_I1)  # BitwiseAnd 1
    w += op(199, T_I32, R_A2, R_VID, C_I2)  # BitwiseAnd 2
    w += op(111, T_F32, R_FX, R_A1)  # ConvertSToF
    w += op(111, T_F32, R_FY, R_A2)
    w += op(133, T_F32, R_X0, R_FX, C_F4)  # FMul
    w += op(131, T_F32, R_X, R_X0, C_F1)   # FSub
    w += op(133, T_F32, R_Y0, R_FY, C_F2)
    w += op(131, T_F32, R_Y, R_Y0, C_F1)
    w += op(80, T_VEC4, R_POS, R_X, R_Y, C_F05, C_F1)  # OpCompositeConstruct
    w += op(65, T_PTR_OUT_VEC4, R_PTR_POS, V_PV, C_I0)  # OpAccessChain
    w += op(62, R_PTR_POS, R_POS)  # OpStore
    w += op(253)  # OpReturn
    w += op(56)   # OpFunctionEnd
    return emit_header(33, w)

def build_frag_spv(iters=96):
    """
    Heavy deterministic per-fragment ALU shader (96 iterations of trig/FMA lighting)
    that reads gl_FragCoord and outputs RGBA color. Pure fragment-ALU bound!
    """
    EXT_GLSL = 1
    T_VOID, T_FN, T_F32, T_VEC4, T_I32, T_BOOL = 2, 3, 4, 5, 6, 7
    T_PTR_IN_VEC4, T_PTR_OUT_VEC4, T_PTR_FN_F32, T_PTR_FN_I32 = 8, 9, 10, 11
    V_FC, V_OUT = 12, 13
    C_I0, C_I1, C_N = 14, 15, 16
    C_F001, C_F073, C_F05, C_F1 = 17, 18, 19, 20
    FN_MAIN, L_ENTRY, L_HEAD, L_BODY, L_CONT, L_MERGE = 21, 22, 23, 24, 25, 26
    LV_I, LV_X, LV_Y = 27, 28, 29
    R_FC, R_FX, R_FY, R_SX, R_SY = 30, 31, 32, 33, 34
    R_I, R_CMP, R_X, R_Y, R_S, R_C, R_NX, R_NY, R_NI = 35, 36, 37, 38, 39, 40, 41, 42, 43
    R_FX2, R_FY2, R_R, R_G, R_B, R_OUT = 44, 45, 46, 47, 48, 49

    w = []
    w += op(17, 1)  # OpCapability Shader
    w += op(11, EXT_GLSL, *enc_str("GLSL.std.450"))  # OpExtInstImport
    w += op(14, 0, 1)  # OpMemoryModel Logical GLSL450
    w += op(15, 4, FN_MAIN, *enc_str("main"), V_FC, V_OUT)  # OpEntryPoint Fragment
    w += op(16, FN_MAIN, 7)  # OpExecutionMode OriginUpperLeft
    w += op(71, V_FC, 11, 15)  # OpDecorate %fc BuiltIn FragCoord
    w += op(71, V_OUT, 30, 0)  # OpDecorate %out Location 0

    w += op(19, T_VOID)
    w += op(33, T_FN, T_VOID)
    w += op(22, T_F32, 32)
    w += op(23, T_VEC4, T_F32, 4)
    w += op(21, T_I32, 32, 1)
    w += op(20, T_BOOL)
    w += op(32, T_PTR_IN_VEC4, 1, T_VEC4)
    w += op(32, T_PTR_OUT_VEC4, 3, T_VEC4)
    w += op(32, T_PTR_FN_F32, 7, T_F32)
    w += op(32, T_PTR_FN_I32, 7, T_I32)

    w += op(59, T_PTR_IN_VEC4, V_FC, 1)
    w += op(59, T_PTR_OUT_VEC4, V_OUT, 3)

    w += op(43, T_I32, C_I0, 0)
    w += op(43, T_I32, C_I1, 1)
    w += op(43, T_I32, C_N, iters)
    w += op(43, T_F32, C_F001, f32(0.01))
    w += op(43, T_F32, C_F073, f32(0.73))
    w += op(43, T_F32, C_F05, f32(0.5))
    w += op(43, T_F32, C_F1, f32(1.0))

    w += op(54, T_VOID, FN_MAIN, 0, T_FN)
    w += op(248, L_ENTRY)
    w += op(59, T_PTR_FN_I32, LV_I, 7)
    w += op(59, T_PTR_FN_F32, LV_X, 7)
    w += op(59, T_PTR_FN_F32, LV_Y, 7)
    w += op(61, T_VEC4, R_FC, V_FC)
    w += op(81, T_F32, R_FX, R_FC, 0)
    w += op(81, T_F32, R_FY, R_FC, 1)
    w += op(133, T_F32, R_SX, R_FX, C_F001)
    w += op(133, T_F32, R_SY, R_FY, C_F001)
    w += op(62, LV_I, C_I0)
    w += op(62, LV_X, R_SX)
    w += op(62, LV_Y, R_SY)
    w += op(249, L_HEAD)

    # Loop header (DontUnroll = 2 so driver doesn't fold away ALU work)
    w += op(248, L_HEAD)
    w += op(61, T_I32, R_I, LV_I)
    w += op(177, T_BOOL, R_CMP, R_I, C_N)  # SLessThan
    w += op(246, L_MERGE, L_CONT, 2)  # OpLoopMerge DontUnroll
    w += op(250, R_CMP, L_BODY, L_MERGE)

    # Body: x = sin(x * 0.73 + y); y = cos(y * 0.73 + x);
    w += op(248, L_BODY)
    w += op(61, T_F32, R_X, LV_X)
    w += op(61, T_F32, R_Y, LV_Y)
    w += op(12, T_F32, R_S, EXT_GLSL, 50, R_X, C_F073, R_Y)  # Fma(x, 0.73, y)
    w += op(12, T_F32, R_NX, EXT_GLSL, 13, R_S)  # Sin
    w += op(12, T_F32, R_C, EXT_GLSL, 50, R_Y, C_F073, R_NX)  # Fma(y, 0.73, nx)
    w += op(12, T_F32, R_NY, EXT_GLSL, 14, R_C)  # Cos
    w += op(62, LV_X, R_NX)
    w += op(62, LV_Y, R_NY)
    w += op(249, L_CONT)

    w += op(248, L_CONT)
    w += op(128, T_I32, R_NI, R_I, C_I1)  # IAdd
    w += op(62, LV_I, R_NI)
    w += op(249, L_HEAD)

    w += op(248, L_MERGE)
    w += op(61, T_F32, R_FX2, LV_X)
    w += op(61, T_F32, R_FY2, LV_Y)
    w += op(12, T_F32, R_R, EXT_GLSL, 50, R_FX2, C_F05, C_F05)
    w += op(12, T_F32, R_G, EXT_GLSL, 50, R_FY2, C_F05, C_F05)
    w += op(129, T_F32, R_B, R_R, R_G)
    w += op(80, T_VEC4, R_OUT, R_R, R_G, R_B, C_F1)
    w += op(62, V_OUT, R_OUT)
    w += op(253)
    w += op(56)
    return emit_header(50, w)

def fmt_arr(name, words):
    lines = [f"static const uint32_t {name}[] = {{"]
    for i in range(0, len(words), 8):
        lines.append("\t" + ", ".join(f"0x{x:08x}U" for x in words[i:i+8]) + ",")
    lines.append("};")
    return "\n".join(lines)

def main():
    out = sys.argv[1]
    vert = build_vert_spv()
    frag = build_frag_spv(96)
    with open(out, "w") as f:
        f.write("/* Auto-generated SPIR-V 1.0 shaders for chaos_vk_bench. */\n")
        f.write("#pragma once\n#include <stdint.h>\n\n")
        f.write(fmt_arr("CHAOS_VERT_SPV", vert) + "\n\n")
        f.write(fmt_arr("CHAOS_FRAG_SPV", frag) + "\n")

if __name__ == "__main__":
    main()
