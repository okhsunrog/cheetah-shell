#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// frost.frag on the rounded ends of a pane. a: its centre and half size in
// framebuffer pixels. b.x: radius.
layout(binding = 0) uniform mediump sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    vec2 q = abs(gl_FragCoord.xy - pc.a.xy) - pc.a.zw + pc.b.x;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - pc.b.x;
    float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
    color = vec4(texture(tex, v_uv).rgb + (noise - 0.5) / 255.0, 1.0) * clamp(0.5 - d, 0.0, 1.0);
}
