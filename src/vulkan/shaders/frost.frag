#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// The picture of glass.frag at the size of the screen. The noise hides the steps
// that a slow gradient has in eight bits.
layout(binding = 0) uniform mediump sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    float noise = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715))));
    color = vec4(texture(tex, v_uv).rgb + (noise - 0.5) / 255.0, 1.0);
}
