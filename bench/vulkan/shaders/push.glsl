// Shared by every shader of the benchmark. Pixels, origin at the top left.
layout(push_constant) uniform Push {
    vec4 rect;   // x, y, width, height of the quad
    vec4 uv;     // u, v, du, dv
    vec4 tint;
    vec4 shape;  // centre and half size of the rounded shape
    float radius;
    float alpha;
    uint flags;
    float saturation;
    vec2 target;
    vec2 texel;  // blur: one source step
} pc;
