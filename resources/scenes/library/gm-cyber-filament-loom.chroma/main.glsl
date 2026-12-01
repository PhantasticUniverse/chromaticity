// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;
    vec4 chroma_Resolution;
    vec4 chroma_BPM;
    vec4 chroma_AudioRMS;
    vec4 chroma_AudioPeak;
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0; // .x=speed, .y=weaveDensity, .z=hueShift, .w=intensity
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

vec3 palette(float t) {
    return 0.5 + 0.5 * cos(6.28318 * (t + vec3(0.0, 0.35, 0.72)));
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.0;

    float t = chroma_Time.x * (0.4 + chroma_Ctrl0.x * 1.1);
    float freq = mix(1.8, 4.8, chroma_Ctrl0.y);
    float hue = chroma_Ctrl0.z;
    float intensity = mix(0.5, 1.35, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5;
    float mid = (chroma_AudioFFT[2] + chroma_AudioFFT[3] + chroma_AudioFFT[4]) * 0.33;
    float high = (chroma_AudioFFT[5] + chroma_AudioFFT[6] + chroma_AudioFFT[7]) * 0.33;

    vec3 col = vec3(0.015, 0.012, 0.032);

    // Subtle perspective cyber floor/ceiling grid
    float gy = abs(p.y) + 0.12;
    vec2 gridUv = vec2(p.x / gy, 1.2 / gy - t * 1.1);
    vec2 g = abs(fract(gridUv * 1.2 - 0.5) - 0.5) / max(fwidth(gridUv * 1.2), vec2(0.015));
    float gridLine = 1.0 - min(min(g.x, g.y), 1.0);
    col += palette(hue + 0.55) * gridLine * smoothstep(0.05, 0.9, abs(p.y)) * (0.14 + bass * 0.25);

    // 8 interwoven audio-reactive filaments
    for (int i = 0; i < 8; i++) {
        float fi = float(i);
        float band = chroma_AudioFFT[i];
        float phase = fi * 0.785398 + t * (0.8 + fi * 0.09);
        float wave = 0.42 * sin(p.x * (freq + fi * 0.22) + phase)
                   + 0.16 * cos(p.x * (freq * 2.1) - phase * 1.3) * (0.5 + mid);
        float y = wave * (0.55 + band * 0.85) + (fi - 3.5) * 0.11;
        float dist = abs(p.y - y);
        float core = 0.008 / (dist + 0.006);
        float halo = exp(-dist * 11.0) * (0.35 + high * 0.6);
        vec3 strandCol = palette(hue + fi * 0.11 + p.x * 0.15 + t * 0.05);
        col += strandCol * (core * 0.22 + halo * 0.32) * (0.7 + band * 1.1);
    }

    col *= intensity;
    col = col / (1.0 + col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
