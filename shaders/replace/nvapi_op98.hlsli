// nvapi_op98.hlsli: NVIDIA NVAPI shader extension op98 (NvGetRayQueryCommittedTriangleObjectPosition)
// bound at u127, space99 (RWStructuredBuffer with counter). Matches the exact sequence verified by
// the boot 0-ULP self-test in crates/larp-gpu/src/nvapi.rs (from sh4rron/vcrr commit 72e89aa6).

struct NvShaderExtnStruct
{
    uint opcode;
    uint rid;
    uint sid;
    uint4 dst1u;
    uint4 src3u;
    uint4 src4u;
    uint4 src5u;
    uint4 src0u;
    uint4 src1u;
    uint4 src2u;
    uint4 dst0u;
    uint markUavRef;
    uint numOutputsForIncCounter;
    float padding1[27];
};

RWStructuredBuffer<NvShaderExtnStruct> g_NvidiaExt : register(u127, space99);

void nvapi_op98_tri(uint ray_flags, out uint3 v0, out uint3 v1, out uint3 v2)
{
    uint index = g_NvidiaExt.IncrementCounter();
    g_NvidiaExt[index].opcode = 98u;
    g_NvidiaExt[index].src0u.x = ray_flags;
    v0.x = g_NvidiaExt.IncrementCounter();
    v0.y = g_NvidiaExt.IncrementCounter();
    v0.z = g_NvidiaExt.IncrementCounter();
    v1.x = g_NvidiaExt.IncrementCounter();
    v1.y = g_NvidiaExt.IncrementCounter();
    v1.z = g_NvidiaExt.IncrementCounter();
    v2.x = g_NvidiaExt.IncrementCounter();
    v2.y = g_NvidiaExt.IncrementCounter();
    v2.z = g_NvidiaExt.IncrementCounter();
}
