// Shared by all programs of the compositor. Positions are framebuffer pixels
// with the origin at the top left.
layout(push_constant) uniform Push {
    vec4 rect;      // x, y, width, height
    vec4 uv;        // texture coordinates of the first corner, step along x
    vec2 uv_y;      // step along y
    vec2 target;    // framebuffer size
    vec4 color;     // solid colour, or what a texture is multiplied by
    vec4 a;         // see the program
    vec4 b;
} pc;
