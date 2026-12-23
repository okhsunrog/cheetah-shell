#version 450
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_shader_tile_image : require
#include "push.glsl"
// The navigation handle takes its shade from the pixel below it, which is still
// in the tile: no copy of the frame and no second pass. a: centre and half size.
layout(location = 0) tileImageEXT highp attachmentEXT below;
layout(location = 0) out mediump vec4 color;
void main() {
    vec4 under = colorAttachmentReadEXT(below);
    float light = smoothstep(0.47, 0.57, dot(under.rgb, vec3(0.2126, 0.7152, 0.0722)));
    vec2 half_size = pc.a.zw;
    float radius = min(half_size.x, half_size.y);
    vec2 p = max(vec2(0.0), abs(gl_FragCoord.xy - pc.a.xy) - (half_size - radius));
    float a = clamp(radius + 0.5 - length(p), 0.0, 1.0);
    color = vec4(mix(under.rgb, vec3(mix(0.93, 0.39, light)), a), 1.0);
}
