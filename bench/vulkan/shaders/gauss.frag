#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// One axis, radius 8, sigma 4: nine bilinear taps cover 17 texels.
layout(binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
const float O[4] = float[](1.4765797, 3.4455295, 5.4148988, 7.3849121);
const float W[4] = float[](0.1910108, 0.1404289, 0.0807155, 0.0362685);
void main() {
    mediump vec4 c = texture(tex, v_uv) * 0.1031526;
    for (int i = 0; i < 4; i++)
        c += (texture(tex, v_uv + O[i] * pc.texel) + texture(tex, v_uv - O[i] * pc.texel)) * W[i];
    color = c;
}
