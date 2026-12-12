#version 100
//_DEFINES_
#ifdef EXTERNAL
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#ifdef EXTERNAL
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform vec2 dimensions;
uniform float adaptive;
uniform float alpha;
varying vec2 v_coords;

void main() {
    float lightSamples = 0.0;
    if (adaptive > 0.5) {
        for (int i = 0; i < 9; i++) {
            float t = (float(i) + 0.5) / 9.0;
            vec3 rgb = texture2D(tex, adaptive > 1.5 ? vec2(0.5,t) : vec2(t,0.5)).rgb;
            lightSamples += step(0.52, dot(rgb, vec3(0.2126, 0.7152, 0.0722)));
        }
    }
    float radius = 0.5 * dimensions.y;
    vec2 p = (v_coords - 0.5) * dimensions;
    p.x = max(0.0, abs(p.x) - (0.5 * dimensions.x - radius));
    float coverage = clamp(radius + 0.5 - length(p), 0.0, 1.0) * alpha;
    float ink = lightSamples >= 5.0 ? 0.39 : 0.93;
    gl_FragColor = vec4(vec3(ink) * coverage, coverage);
}
