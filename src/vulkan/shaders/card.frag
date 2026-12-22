#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// The backdrop over everything outside a rounded card, with a bright rim and a
// soft shadow. a: size of the work area, centre of the card in it. b: half size
// of the card, radius, alpha. Drawn on the strips around the card only.
layout(binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    vec2 p = (v_uv - pc.a.zw) * pc.a.xy;
    float radius = pc.b.z;
    vec2 q = abs(p) - pc.b.xy + radius;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    float mask = smoothstep(-1.0, 0.0, d);
    float rim = (1.0 - smoothstep(0.0, 1.8, abs(d + 1.0))) * 0.21;
    float shade = 0.40 * (1.0 - smoothstep(0.0, min(radius, pc.a.x * 0.022), max(0.0, d)));
    vec3 bg = texture(tex, v_uv).rgb * (1.0 - shade);
    color = vec4(mix(bg * mask, vec3(0.91, 0.98, 1.0), rim), mix(mask, 1.0, rim)) * pc.b.w;
}
