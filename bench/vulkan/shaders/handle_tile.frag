#version 450
#extension GL_GOOGLE_include_directive : require
#extension GL_EXT_shader_tile_image : require
#include "push.glsl"
// Reads the pixel already in the tile buffer: no copy, no second pass.
layout(location = 0) tileImageEXT highp attachmentEXT below;
layout(location = 0) out mediump vec4 color;
void main() {
    vec4 under = colorAttachmentReadEXT(below);
    float light = smoothstep(0.42, 0.62, dot(under.rgb, vec3(0.2126, 0.7152, 0.0722)));
    vec2 p = abs(gl_FragCoord.xy - pc.shape.xy);
    p.x = max(0.0, p.x - (pc.shape.z - pc.radius));
    float a = clamp(pc.radius + 0.5 - length(p), 0.0, 1.0);
    color = vec4(mix(under.rgb, vec3(mix(0.93, 0.39, light)), a), 1.0);
}
