#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// The still backdrop: 81 taps, once per geometry. a: origin and extent of the
// wallpaper in the texture. b.xy: sigma.
layout(binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 color;
void main() {
    vec3 sum = vec3(0.0);
    float total = 0.0;
    for (int j = -4; j <= 4; ++j) {
        for (int i = -4; i <= 4; ++i) {
            vec2 offset = vec2(float(i), float(j)) * 0.6;
            float weight = exp(-0.5 * dot(offset, offset));
            // Never sample the clock, icons or settings beside the wallpaper.
            vec2 uv = clamp(v_uv + offset * pc.b.xy, pc.a.xy, pc.a.xy + pc.a.zw);
            sum += weight * texture(tex, uv).rgb;
            total += weight;
        }
    }
    color = vec4(sum * (0.72 / total) + vec3(0.009, 0.021, 0.032), 1.0);
}
