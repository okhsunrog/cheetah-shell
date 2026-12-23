#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// A picture of two planes: brightness, and colour at half the size. a: scale and
// offset of the brightness, offset of the colour, half a pixel to the right
// (colour is sampled at the left pixel of each pair). b: red from Cr, green from
// Cb and Cr, blue from Cb.
layout(binding = 0) uniform sampler2D luma;
layout(binding = 1) uniform sampler2D chroma;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    float y = texture(luma, v_uv).r * pc.a.x + pc.a.y;
    vec2 c = texture(chroma, v_uv + vec2(pc.a.w, 0.0)).rg + pc.a.z;
    vec3 rgb = y + vec3(pc.b.x * c.y, pc.b.y * c.x + pc.b.z * c.y, pc.b.w * c.x);
    color = vec4(clamp(rgb, 0.0, 1.0), 1.0) * pc.color;
}
