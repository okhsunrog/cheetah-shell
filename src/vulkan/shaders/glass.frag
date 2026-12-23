#version 450
#extension GL_GOOGLE_include_directive : require
#include "push.glsl"
// The last step of a blur, as grow.frag, and the glass in front of it. Here it
// costs a 64th of what it would on the screen. a.xy: half a texel, a.z: how much
// of the picture, a.w: how colourful. color: the tint and how much of it. Bright
// pictures come through less, so that light text stays readable over them.
layout(binding = 0) uniform mediump sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out mediump vec4 color;
void main() {
    vec2 h = pc.a.xy;
    mediump vec3 sum = texture(tex, v_uv + vec2(-2.0 * h.x, 0.0)).rgb;
    sum += texture(tex, v_uv + vec2(2.0 * h.x, 0.0)).rgb;
    sum += texture(tex, v_uv + vec2(0.0, 2.0 * h.y)).rgb;
    sum += texture(tex, v_uv + vec2(0.0, -2.0 * h.y)).rgb;
    sum += texture(tex, v_uv + vec2(-h.x, h.y)).rgb * 2.0;
    sum += texture(tex, v_uv + vec2(h.x, h.y)).rgb * 2.0;
    sum += texture(tex, v_uv + vec2(h.x, -h.y)).rgb * 2.0;
    sum += texture(tex, v_uv + vec2(-h.x, -h.y)).rgb * 2.0;
    vec3 rgb = sum / 12.0;
    float grey = dot(rgb, vec3(0.2126, 0.7152, 0.0722));
    rgb = max(mix(vec3(grey), rgb, pc.a.w), 0.0) * pc.a.z / (1.0 + 1.5 * grey);
    rgb += pc.color.rgb * pc.color.a;
    color = vec4(rgb, 1.0);
}
