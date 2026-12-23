#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// Test patterns for scanout. The tint picks the order of the channels.
layout(location = 0) out vec4 color;
void main() {
    vec3 c = pc.tint.rgb;
    uvec2 p = uvec2(gl_FragCoord.xy);
    if (pc.flags == 1u) c *= float((p.x / 16u + p.y / 16u) & 1u);
    if (pc.flags == 2u) c *= fract(gl_FragCoord.x / 256.0);
    if (pc.flags == 3u) c *= fract(gl_FragCoord.y / 256.0);
    if (pc.flags == 4u) c *= float((p.x * 37u ^ p.y * 91u) & 255u) / 255.0;
    if (pc.flags == 5u) {
        // Bars down the screen: white, red, green, blue, orange, grey steps.
        uint bar = p.y / 520u;
        c = bar == 0u ? vec3(1) : bar == 1u ? vec3(1, 0, 0) : bar == 2u ? vec3(0, 1, 0)
          : bar == 3u ? vec3(0, 0, 1) : bar == 4u ? vec3(1, 0.5, 0.25) : vec3(floor(gl_FragCoord.x / 180.0) / 8.0);
    }
    color = vec4(c, 1.0);
}
