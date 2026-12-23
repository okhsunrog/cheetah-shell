#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
layout(location = 0) out mediump vec4 color;
void main() { color = pc.color; }
