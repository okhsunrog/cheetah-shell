#version 100
//_DEFINES_
precision highp float;
uniform vec2 dimensions;
uniform float corner;
uniform float badge;
uniform float alpha;
varying vec2 v_coords;

void main() {
    vec2 p = (v_coords - 0.5) * dimensions;
    vec2 edge = abs(p) - dimensions * 0.5 + corner;
    float distance = length(max(edge, 0.0)) + min(max(edge.x, edge.y), 0.0) - corner;
    float coverage = clamp(0.5 - distance, 0.0, 1.0) * alpha;
    float radial = length(p) / badge;
    vec3 surface = mix(vec3(0.080, 0.144, 0.170), vec3(0.155, 0.291, 0.285),
                       1.0 - smoothstep(0.5, 4.5, radial));
    vec3 color = mix(surface, vec3(0.827, 0.922, 0.894), clamp(badge - length(p) + 0.5, 0.0, 1.0));
    gl_FragColor = vec4(color * coverage, coverage);
}
