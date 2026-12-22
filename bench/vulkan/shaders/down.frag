#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// 4x4 source pixels with four bilinear taps.
layout(binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    vec2 t = pc.texel;
    color = 0.25 * (texture(tex, v_uv - t) + texture(tex, v_uv + t)
          + texture(tex, v_uv + vec2(t.x, -t.y)) + texture(tex, v_uv + vec2(-t.x, t.y)));
}
