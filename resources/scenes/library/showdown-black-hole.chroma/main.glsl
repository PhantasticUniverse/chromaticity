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
    vec4 chroma_Ctrl0; // .x=spin, .y=lensing, .z=temperature, .w=intensity
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

float hash21(vec2 p) {
    p = fract(p * vec2(127.1, 311.7));
    p += dot(p, p + 34.345);
    return fract(p.x * p.y);
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.0;

    float t = chroma_Time.x * (0.45 + abs(chroma_Ctrl0.x) * 1.2);
    float lens = mix(0.25, 0.85, chroma_Ctrl0.y);
    float temp = chroma_Ctrl0.z;
    float intensity = mix(0.5, 1.4, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5;
    float beat = chroma_AudioPeak.x;

    float r = length(p);
    float horizon = 0.32 + bass * 0.04;
    float warp = lens * 0.14 / max(r * r, 0.04);
    vec2 wp = p * (1.0 - warp);

    // Tilted accretion disk coordinates
    vec2 dp = vec2(wp.x, wp.y * 3.2);
    float dr = length(dp);
    float ang = atan(dp.y, dp.x);
    float swirl = 0.5 + 0.5 * sin(dr * 18.0 - t * 4.5 + ang * 3.0);
    float swirl2 = 0.5 + 0.5 * cos(dr * 31.0 + t * 3.0 - ang * 5.0);
    float diskMask = exp(-abs(dr - 0.72) * 5.0) * smoothstep(horizon * 0.9, horizon * 1.25, r);

    // Gravitationally lensed upper/lower Einstein halo
    float halo = exp(-abs(r - (horizon + 0.14)) * 12.0) * (0.7 + 0.3 * sin(ang * 4.0 + t * 2.5));
    float photonRing = exp(-abs(r - (horizon + 0.03)) * 42.0) * (1.3 + beat * 1.2);

    // Doppler beaming (left side brighter/hotter, right side deeper amber-crimson)
    float doppler = clamp(0.75 - 0.35 * (p.x / max(r, 0.15)), 0.3, 1.45);
    vec3 amber = vec3(1.0, 0.42, 0.08);
    vec3 gold = vec3(1.0, 0.78, 0.32);
    vec3 magenta = vec3(0.82, 0.22, 0.95);
    vec3 plasma = mix(mix(amber, gold, clamp(doppler - 0.4, 0.0, 1.0)), magenta, temp * 0.45);

    // Pinpoint circular warped background stars
    vec2 starUv = (wp + vec2(t * 0.008, 0.0)) * 34.0;
    vec2 starCell = floor(starUv);
    vec2 starLocal = fract(starUv) - 0.5;
    float starHash = hash21(starCell);
    float starMask = step(0.955, starHash);
    vec2 starPos = (vec2(hash21(starCell + 13.7), hash21(starCell + 29.3)) - 0.5) * 0.65;
    float starDot = exp(-length(starLocal - starPos) * 18.0) * starMask * smoothstep(horizon, horizon + 0.35, r);

    vec3 col = vec3(0.006, 0.008, 0.02) + vec3(0.85, 0.92, 1.0) * starDot * 1.1;
    col += plasma * diskMask * (0.45 + 0.55 * swirl * swirl2) * doppler * (1.2 + bass * 1.1);
    col += mix(plasma, vec3(1.0, 0.92, 0.82), 0.35) * halo * (0.9 + bass * 0.8);
    col += vec3(1.0, 0.96, 0.9) * photonRing;

    // Event horizon shadow
    col *= smoothstep(horizon - 0.015, horizon + 0.02, r);

    col *= intensity;
    col = col / (1.0 + col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
