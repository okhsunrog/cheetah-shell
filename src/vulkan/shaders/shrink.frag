#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// Half the size, for a blur. With grow.frag this is the dual filter of Bjørge,
// "Bandwidth-efficient rendering", made for tiled GPUs. a.xy: half a texel.
layout(binding = 0) uniform mediump sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    vec2 h = pc.a.xy;
    mediump vec3 sum = texture(tex, v_uv).rgb * 4.0;
    sum += texture(tex, v_uv - h).rgb;
    sum += texture(tex, v_uv + h).rgb;
    sum += texture(tex, v_uv + vec2(h.x, -h.y)).rgb;
    sum += texture(tex, v_uv - vec2(h.x, -h.y)).rgb;
    color = vec4(sum / 8.0, 1.0);
}
