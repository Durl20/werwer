#include <metal_stdlib>
using namespace metal;

struct VertexOut {
    float4 position [[position]];
    float2 uv;
};

struct VrUniforms {
    float eyeOffset;
    float2 timewarpOffset;
};

vertex VertexOut vrVertexShader(uint vid [[vertex_id]]) {
    constexpr float2 positions[4] = {
        float2(-1.0, -1.0),
        float2( 1.0, -1.0),
        float2(-1.0,  1.0),
        float2( 1.0,  1.0)
    };
    constexpr float2 uvs[4] = {
        float2(0.0, 1.0),
        float2(1.0, 1.0),
        float2(0.0, 0.0),
        float2(1.0, 0.0)
    };
    VertexOut out;
    out.position = float4(positions[vid], 0.0, 1.0);
    out.uv = uvs[vid];
    return out;
}

inline float2 distort(float2 centered, float k1, float k2, float scale) {
    float r2 = dot(centered, centered);
    float factor = 1.0 + k1 * r2 + k2 * r2 * r2;
    return centered * factor * scale;
}

fragment float4 vrFragmentShader(
    VertexOut in [[stage_in]],
    texture2d<float> tex [[texture(0)]],
    constant VrUniforms &u [[buffer(0)]]
) {
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);

    float2 centered = (in.uv - 0.5) * 2.0;
    float2 uvR = distort(centered, 0.22, 0.14, 0.88) * 0.5 + 0.5 + u.timewarpOffset;
    float2 uvG = distort(centered, 0.22, 0.14, 0.89) * 0.5 + 0.5 + u.timewarpOffset;
    float2 uvB = distort(centered, 0.22, 0.14, 0.90) * 0.5 + 0.5 + u.timewarpOffset;

    if (uvR.x < 0.0 || uvR.x > 1.0 || uvR.y < 0.0 || uvR.y > 1.0 ||
        uvG.x < 0.0 || uvG.x > 1.0 || uvG.y < 0.0 || uvG.y > 1.0 ||
        uvB.x < 0.0 || uvB.x > 1.0 || uvB.y < 0.0 || uvB.y > 1.0) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    float minX = 0.001;
    float maxX = 0.999;
    float r = tex.sample(s, float2(u.eyeOffset + clamp(uvR.x, minX, maxX) * 0.5, uvR.y)).r;
    float g = tex.sample(s, float2(u.eyeOffset + clamp(uvG.x, minX, maxX) * 0.5, uvG.y)).g;
    float b = tex.sample(s, float2(u.eyeOffset + clamp(uvB.x, minX, maxX) * 0.5, uvB.y)).b;
    return float4(r, g, b, 1.0);
}
