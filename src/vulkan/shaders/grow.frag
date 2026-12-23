#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// Twice the size, for a blur. a.xy: half a texel.
layout(binding = 0) uniform mediump sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    vec2 h = pc.a.xy;
    mediump vec3 sum = texture(tex, v_uv + vec2(-2.0 * h.x, 0.0)).rgb;
    sum += texture(tex, v_uv + vec2(2.0 * h.x, 0.0)).rgb;
    sum += texture(tex, v_uv + vec2(0.0, 2.0 * h.y)).rgb;
    sum += texture(tex, v_uv + vec2(0.0, -2.0 * h.y)).rgb;
    sum += texture(tex, v_uv + vec2(-h.x, h.y)).rgb * 2.0;
    sum += texture(tex, v_uv + vec2(h.x, h.y)).rgb * 2.0;
    sum += texture(tex, v_uv + vec2(h.x, -h.y)).rgb * 2.0;
    sum += texture(tex, v_uv + vec2(-h.x, -h.y)).rgb * 2.0;
    color = vec4(sum / 12.0, 1.0);
}
