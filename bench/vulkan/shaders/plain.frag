#version 450
// PREC is mediump or highp: what 16-bit colour arithmetic is worth.
layout(binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out PREC vec4 color;
void main() { color = texture(tex, v_uv); }
