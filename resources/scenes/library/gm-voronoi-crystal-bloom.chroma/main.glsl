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
    vec4 chroma_Ctrl0; // .x=speed, .y=cellScale, .z=hueShift, .w=intensity
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

vec2 hash22(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.xx + p3.yz) * p3.zy);
}

vec3 crystalPalette(float t) {
    return 0.5 + 0.5 * cos(6.28318 * (t + vec3(0.08, 0.42, 0.78)));
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0);

    float t = chroma_Time.x * (0.35 + chroma_Ctrl0.x * 1.1);
    float scale = mix(3.5, 9.5, chroma_Ctrl0.y);
    float hue = chroma_Ctrl0.z;
    float intensity = mix(0.5, 1.35, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5;
    float beat = chroma_AudioPeak.x;

    vec2 g = p * scale;
    vec2 cell = floor(g);
    vec2 f = fract(g);

    float f1 = 8.0;
    float f2 = 8.0;
    vec2 bestVec = vec2(0.0);
    float bestId = 0.0;

    for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
            vec2 neighbor = vec2(float(x), float(y));
            vec2 rnd = hash22(cell + neighbor);
            vec2 offset = 0.5 + 0.42 * sin(t + 6.28318 * rnd);
            vec2 diff = neighbor + offset - f;
            float d = length(diff);
            if (d < f1) {
                f2 = f1;
                f1 = d;
                bestVec = diff;
                bestId = rnd.x;
            } else if (d < f2) {
                f2 = d;
            }
        }
    }

    float edge = f2 - f1;
    float ridge = exp(-edge * (11.0 - bass * 4.0));
    vec3 facetN = normalize(vec3(bestVec * 2.2, 0.55));
    float spec = pow(max(dot(facetN, normalize(vec3(0.4, 0.6, 0.7))), 0.0), 16.0);

    vec3 baseCol = crystalPalette(hue + bestId * 0.45 + f1 * 0.35 + t * 0.04);
    vec3 col = baseCol * (0.28 + 0.65 * (1.0 - f1)) * (0.85 + bass * 0.5);
    col += crystalPalette(hue + 0.25 + edge * 0.4) * ridge * (1.1 + beat * 1.1);
    col += vec3(0.95, 0.98, 1.0) * spec * 0.55;

    col *= intensity;
    col = col / (1.0 + col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
