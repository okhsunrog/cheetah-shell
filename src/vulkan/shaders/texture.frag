#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
layout(binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() { color = texture(tex, v_uv) * pc.color; }
