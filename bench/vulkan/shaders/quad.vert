#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
layout(location = 0) out vec2 v_uv;
layout(constant_id = 1) const float DEPTH = 0.0;
void main() {
    vec2 c = vec2(gl_VertexIndex & 1, gl_VertexIndex >> 1);
    v_uv = pc.uv.xy + pc.uv.zw * c;
    gl_Position = vec4((pc.rect.xy + pc.rect.zw * c) / pc.target * 2.0 - 1.0, DEPTH, 1.0);
}
