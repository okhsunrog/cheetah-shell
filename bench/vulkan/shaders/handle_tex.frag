#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// What the shell does now: nine votes on a copied row of the frame.
layout(binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    float light = 0.0;
    for (int i = 0; i < 9; i++)
        light += step(0.52, dot(texture(tex, vec2((float(i) + 0.5) / 9.0, 0.5)).rgb, vec3(0.2126, 0.7152, 0.0722)));
    vec2 p = abs(gl_FragCoord.xy - pc.shape.xy);
    p.x = max(0.0, p.x - (pc.shape.z - pc.radius));
    float a = clamp(pc.radius + 0.5 - length(p), 0.0, 1.0);
    color = vec4(vec3(light >= 5.0 ? 0.39 : 0.93) * a, a);
}
