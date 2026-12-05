// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;        // .x = elapsed seconds, .y = dt, .z = frame, .w = aspect
    vec4 chroma_Resolution;  // .x = width, .y = height, .z = 1/w, .w = 1/h
    vec4 chroma_BPM;         // .x = BPM, .y = beat_time, .z = on_beat, .w = bpm_sin
    vec4 chroma_AudioRMS;    // .x = RMS [0..1]
    vec4 chroma_AudioPeak;   // .x = Peak [0..1]
    float chroma_AudioFFT[8];// 8 log-spaced FFT bands [0..1]
    vec4 chroma_Ctrl0;       // .x=speed, .y=cellScale, .z=hueShift, .w=intensity
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

const float TAU = 6.2831853;

mat2 rot2(float a) {
    float c = cos(a);
    float s = sin(a);
    return mat2(c, -s, s, c);
}

vec2 hash22(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.xx + p3.yz) * p3.zy);
}

float sampleFFT(float x) {
    float s = clamp(x, 0.0, 1.0) * 7.0;
    float idx = floor(s);
    float f = fract(s);
    if (idx < 0.5) return mix(chroma_AudioFFT[0], chroma_AudioFFT[1], f);
    if (idx < 1.5) return mix(chroma_AudioFFT[1], chroma_AudioFFT[2], f);
    if (idx < 2.5) return mix(chroma_AudioFFT[2], chroma_AudioFFT[3], f);
    if (idx < 3.5) return mix(chroma_AudioFFT[3], chroma_AudioFFT[4], f);
    if (idx < 4.5) return mix(chroma_AudioFFT[4], chroma_AudioFFT[5], f);
    if (idx < 5.5) return mix(chroma_AudioFFT[5], chroma_AudioFFT[6], f);
    return mix(chroma_AudioFFT[6], chroma_AudioFFT[7], f);
}

// Deep saturated gemstone spectrum in linear HDR space
vec3 crystalPalette(float t) {
    vec3 c = 0.5 + 0.5 * cos(TAU * (t + vec3(0.04, 0.34, 0.68)));
    return pow(max(c, vec3(0.0001)), vec3(2.35)) * 1.08;
}

vec3 acesToneMap(vec3 x) {
    vec3 num = x * (2.51 * x + 0.03);
    vec3 den = x * (2.43 * x + 0.59) + 0.14;
    return clamp(num / max(den, vec3(0.0001)), 0.0, 1.0);
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0);

    float speedCtrl = chroma_Ctrl0.x;
    float speedDir = speedCtrl < 0.0 ? -1.0 : 1.0;
    float t = chroma_Time.x * (0.45 + abs(speedCtrl) * 1.35) * speedDir;
    float scale = mix(3.4, 8.6, chroma_Ctrl0.y);
    float hue = chroma_Ctrl0.z;
    float intensity = mix(0.48, 1.12, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5;
    float mid = (chroma_AudioFFT[2] + chroma_AudioFFT[3] + chroma_AudioFFT[4]) * 0.333;
    float high = (chroma_AudioFFT[5] + chroma_AudioFFT[6] + chroma_AudioFFT[7]) * 0.333;
    float beat = max(chroma_AudioPeak.x, chroma_BPM.z * 0.85);

    // Gentle orbital camera drift + bass zoom pulse
    vec2 camP = rot2(sin(t * 0.22) * 0.18 + t * 0.06) * p;
    camP *= 1.0 - 0.07 * bass - 0.03 * beat;
    camP += vec2(t * 0.14, sin(t * 0.28) * 0.12);

    vec2 g = camP * scale;
    vec2 cell = floor(g);
    vec2 f = fract(g);

    // Pass 1: find nearest Voronoi crystal nucleus
    float md = 8.0;
    vec2 mr = vec2(0.0);
    vec2 mg = vec2(0.0);
    vec2 bestRnd = vec2(0.0);

    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            vec2 neighbor = vec2(float(x), float(y));
            vec2 rnd = hash22(cell + neighbor);
            vec2 offset = 0.5 + 0.42 * sin(t * (0.95 + 0.35 * rnd.y) + TAU * rnd);
            vec2 r = neighbor + offset - f;
            float d = dot(r, r);
            if (d < md) {
                md = d;
                mr = r;
                mg = neighbor;
                bestRnd = rnd;
            }
        }
    }

    // Pass 2: exact straight-edge Euclidean distance to Voronoi facet border
    float edgeDist = 8.0;
    vec2 edgeDir = vec2(1.0, 0.0);
    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            vec2 neighbor = mg + vec2(float(x), float(y));
            vec2 rnd = hash22(cell + neighbor);
            vec2 offset = 0.5 + 0.42 * sin(t * (0.95 + 0.35 * rnd.y) + TAU * rnd);
            vec2 r = neighbor + offset - f;
            vec2 diff = r - mr;
            if (dot(diff, diff) > 0.00001) {
                vec2 dir = normalize(diff);
                float d = dot(0.5 * (mr + r), dir);
                if (d < edgeDist) {
                    edgeDist = d;
                    edgeDir = dir;
                }
            }
        }
    }

    float f1 = sqrt(md);
    float cellSpec = sampleFFT(bestRnd.x);

    // Deep obsidian crevice mask: carves wider dark geometric channels between crystals
    float crystalMask = smoothstep(0.055, 0.175, edgeDist);
    float bevelMask = smoothstep(0.06, 0.19, edgeDist) * (1.0 - smoothstep(0.19, 0.33, edgeDist));

    // Faceted 3D crystal normal (tilted crystal crown + sharp chamfered bevel)
    vec2 tilt = (bestRnd - 0.5) * 1.15;
    vec2 bevelSlope = edgeDir * (1.0 - smoothstep(0.055, 0.25, edgeDist)) * 1.65;
    vec3 N = normalize(vec3(mr * 1.45 + tilt + bevelSlope, 0.72));
    vec3 V = normalize(vec3(-p * 0.45, 1.45));
    float NdotV = clamp(dot(N, V), 0.001, 1.0);
    float fresnel = pow(1.0 - NdotV, 3.4);

    // Orbiting studio key & rim lights for sharp gemstone specular glints
    vec3 L1 = normalize(vec3(cos(t * 0.72) * 1.1, sin(t * 0.58) * 0.9 + 0.4, 1.0));
    vec3 L2 = normalize(vec3(-sin(t * 0.51) * 1.2, cos(t * 0.66) * 0.8 - 0.2, 0.85));
    vec3 H1 = normalize(L1 + V);
    vec3 H2 = normalize(L2 + V);

    float diff1 = max(dot(N, L1), 0.0);
    float diff2 = max(dot(N, L2), 0.0);
    float spec1 = pow(max(dot(N, H1), 0.0), 72.0) * (0.92 + bass * 0.68);
    float spec2 = pow(max(dot(N, H2), 0.0), 128.0) * (0.82 + high * 0.78);

    // Internal refracted crystal caustics
    vec2 refrUv = mr * 3.8 + N.xy * 1.85;
    float caustic1 = sin(refrUv.x * 4.5 + t * 1.8 + bestRnd.y * TAU)
                   * cos(refrUv.y * 4.5 - t * 1.5 + bestRnd.x * TAU);
    float caustic2 = sin((refrUv.x - refrUv.y) * 6.0 - t * 2.2);
    float caustic = pow(max(0.5 + 0.5 * (caustic1 * 0.65 + caustic2 * 0.35), 0.0), 3.6);

    // Near-black obsidian crevice base (~vec3(0.015, 0.018, 0.032) post-ACES/sRGB)
    vec3 obsidian = vec3(0.0005, 0.0007, 0.0022);

    // Deeply saturated faceted gemstone body (~0.52x base fill, crisp jewel glints)
    float colorPhase = hue + bestRnd.x * 0.42 + dot(N.xy, vec2(0.28, -0.22)) + t * 0.05;
    vec3 gemCol = crystalPalette(colorPhase);
    vec3 causticCol = crystalPalette(colorPhase + 0.26 + f1 * 0.25);

    vec3 body = obsidian * 1.2
              + gemCol * (0.036 + 0.20 * diff1 + 0.085 * diff2) * (0.58 + 0.52 * (1.0 - f1)) * (0.68 + cellSpec * 0.68)
              + causticCol * caustic * (0.19 + mid * 0.36 + cellSpec * 0.30);

    // Crisp jewel rim & bevel specular glints
    body += causticCol * (fresnel * 0.44 + bevelMask * 0.38) * (0.60 + high * 0.75);
    body += mix(gemCol, vec3(0.95, 0.97, 1.0), 0.42) * spec1 + mix(causticCol, vec3(1.0), 0.32) * spec2;

    // Combine crystal face with deep obsidian crevices
    vec3 col = mix(obsidian, body, crystalMask);

    // Incandescent fracture vein along crevices — erupts on bass & beat hits
    float fracture = exp(-edgeDist * (52.0 - bass * 14.0));
    float fracturePulse = pow(max(0.5 + 0.5 * sin(edgeDist * 18.0 + bestRnd.y * TAU - t * 2.8), 0.0), 2.0);
    vec3 veinCol = mix(crystalPalette(hue + 0.18 + bestRnd.y * 0.3), vec3(1.0, 0.90, 0.78), 0.28 * beat);
    col += veinCol * fracture * (0.24 + bass * 0.72 + beat * 0.95) * (0.55 + 0.45 * fracturePulse);

    // Radial vignette to anchor deep gallery contrast
    float vig = 1.0 - smoothstep(0.42, 1.22, length(p));
    col *= (0.36 + 0.64 * vig) * intensity;

    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
