#version 100
//_DEFINES_
precision highp float;
uniform sampler2D tex;
uniform vec2 screen;
uniform vec2 center;
uniform vec2 half_size;
uniform float radius;
uniform float alpha;
varying vec2 v_coords;

void main() {
    vec2 p = (v_coords - center) * screen;
    vec2 q = abs(p) - half_size + radius;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    float mask = smoothstep(-1.0, 0.0, d);
    float rim = (1.0 - smoothstep(0.0, 1.8, abs(d + 1.0))) * 0.21;
    float shade = 0.40 * (1.0 - smoothstep(0.0, min(radius, screen.x * 0.022), max(0.0, d)));
    vec3 bg = texture2D(tex, v_coords).rgb * (1.0 - shade);
    gl_FragColor = vec4(mix(bg * mask, vec3(0.91, 0.98, 1.0), rim),
                       mix(mask, 1.0, rim)) * alpha;
}
