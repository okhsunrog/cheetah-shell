#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// Every effect a layer may need, in one program. FEATURES cuts the unused
// ones out when the pipeline is built; without it they stay dynamic branches.
layout(constant_id = 0) const uint FEATURES = 0xffffffffu;
#define HAS(bit) ((FEATURES & bit) != 0u && (pc.flags & bit) != 0u)
layout(binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;

mediump float coverage() {
    vec2 q = abs(gl_FragCoord.xy - pc.shape.xy) - pc.shape.zw + pc.radius;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - pc.radius;
    return clamp(0.5 - d, 0.0, 1.0);
}
float pq(float nits) {
    float l = pow(clamp(nits / 10000.0, 0.0, 1.0), 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * l) / (1.0 + 18.6875 * l), 78.84375);
}
vec3 linear(vec3 c) {
    return mix(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, lessThan(c, vec3(0.04045)));
}
void main() {
    vec2 uv = v_uv;
    if (HAS(8u)) { // edge refraction
        vec2 p = (gl_FragCoord.xy - pc.shape.xy) / pc.shape.zw;
        float edge = smoothstep(0.8, 1.0, max(abs(p.x), abs(p.y)));
        uv -= p * edge * 0.02;
    }
    mediump vec4 c = texture(tex, uv);
    if (HAS(2u)) c *= pc.tint;
    if (HAS(4u)) c.rgb = mix(vec3(dot(c.rgb, vec3(0.2126, 0.7152, 0.0722))), c.rgb, pc.saturation);
    if (HAS(16u)) {
        vec3 l = linear(c.rgb) * 203.0;
        c.rgb = vec3(pq(l.r), pq(l.g), pq(l.b));
    }
    if (HAS(1u)) c *= coverage();
    color = c * pc.alpha;
}
