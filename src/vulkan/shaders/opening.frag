#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// The card of an application that starts. a: its size, corner radius, badge
// radius. b.x: alpha.
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    vec2 size = pc.a.xy;
    float corner = pc.a.z, badge = pc.a.w;
    vec2 p = (v_uv - 0.5) * size;
    vec2 edge = abs(p) - size * 0.5 + corner;
    float distance = length(max(edge, 0.0)) + min(max(edge.x, edge.y), 0.0) - corner;
    float coverage = clamp(0.5 - distance, 0.0, 1.0) * pc.b.x;
    float radial = length(p) / badge;
    vec3 surface = mix(vec3(0.080, 0.144, 0.170), vec3(0.155, 0.291, 0.285),
                       1.0 - smoothstep(0.5, 4.5, radial));
    vec3 c = mix(surface, vec3(0.827, 0.922, 0.894), clamp(badge - length(p) + 0.5, 0.0, 1.0));
    color = vec4(c * coverage, coverage);
}
