#version 100
//_DEFINES_
precision highp float;
uniform sampler2D tex;
uniform vec2 origin;
uniform vec2 extent;
uniform vec2 sigma;
uniform float alpha;
varying vec2 v_coords;

void main() {
    // The wallpaper occupies a subrectangle of a shared texture. Clamp each
    // tap to that sprite, never sample the clock, icons or settings page.
    vec3 sum = vec3(0.0);
    float total = 0.0;
    for (int j = -4; j <= 4; ++j) {
        for (int i = -4; i <= 4; ++i) {
            vec2 offset = vec2(float(i), float(j)) * 0.6;
            float weight = exp(-0.5 * dot(offset, offset));
            vec2 uv = clamp(v_coords + offset * sigma, origin, origin + extent);
            sum += weight * texture2D(tex, uv).rgb;
            total += weight;
        }
    }
    gl_FragColor = vec4(sum * (0.72 / total) + vec3(0.009, 0.021, 0.032), 1.) * alpha;
}
