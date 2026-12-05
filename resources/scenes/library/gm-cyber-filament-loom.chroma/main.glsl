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
    vec4 chroma_Ctrl0;       // .x=speed, .y=weaveDensity, .z=hueShift, .w=intensity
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

// High-saturation electric silk palette in linear HDR space
vec3 silkPalette(float t) {
    vec3 c = 0.5 + 0.5 * cos(TAU * (t + vec3(0.0, 0.30, 0.66)));
    return pow(max(c, vec3(0.0001)), vec3(1.65)) * 1.35;
}

vec3 acesToneMap(vec3 x) {
    vec3 num = x * (2.51 * x + 0.03);
    vec3 den = x * (2.43 * x + 0.59) + 0.14;
    return clamp(num / max(den, vec3(0.0001)), 0.0, 1.0);
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.0;

    float speedCtrl = chroma_Ctrl0.x;
    float speedDir = speedCtrl < 0.0 ? -1.0 : 1.0;
    float t = chroma_Time.x * (0.55 + abs(speedCtrl) * 1.45) * speedDir;
    float freq = mix(1.9, 5.2, chroma_Ctrl0.y);
    float hue = chroma_Ctrl0.z;
    float intensity = mix(0.55, 1.35, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5;
    float mid = (chroma_AudioFFT[2] + chroma_AudioFFT[3] + chroma_AudioFFT[4]) * 0.333;
    float high = (chroma_AudioFFT[5] + chroma_AudioFFT[6] + chroma_AudioFFT[7]) * 0.333;
    float rms = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float peak = clamp(chroma_AudioPeak.x, 0.0, 1.0);
    float beatPulse = max(chroma_BPM.z, peak * 0.85);

    // Subtle kinetic loom camera sway & bass breath
    vec2 q = rot2(sin(t * 0.32) * 0.09) * p;
    q *= 1.0 - 0.06 * bass - 0.03 * beatPulse;

    // Deep indigo-black studio void
    float rad = length(p * vec2(0.75, 1.05));
    vec3 col = mix(vec3(0.004, 0.003, 0.016), vec3(0.001, 0.001, 0.004), smoothstep(0.0, 1.6, rad));

    // Volumetric horizon loom aura pulsing with bass
    float horizonGlow = exp(-abs(q.y) * (3.8 - bass * 1.2)) * exp(-abs(q.x) * 0.38);
    col += silkPalette(hue + 0.52 + t * 0.06) * horizonGlow * (0.14 + bass * 0.32 + beatPulse * 0.16);

    // Perspective 3D cyber loom floor & ceiling with kinetic light pulses
    float gy = abs(q.y) + 0.06;
    vec2 gridUv = vec2(q.x / gy, 1.15 / gy - t * 2.15);
    vec2 gridScale = gridUv * vec2(0.85, 1.15);
    vec2 fw = max(fwidth(gridScale), vec2(0.012));
    vec2 g = abs(fract(gridScale - 0.5) - 0.5) / fw;
    float gridLine = 1.0 - min(min(g.x, g.y), 1.0);
    float depthFade = smoothstep(0.14, 0.92, abs(q.y)) * exp(-abs(q.x) * 0.25);
    float scanWave = 0.45 + 0.55 * pow(max(0.5 + 0.5 * sin(gridUv.y * 2.2 - t * 3.8), 0.0), 4.0);
    vec3 gridCol = silkPalette(hue + 0.62 + gridUv.y * 0.04);
    col += gridCol * gridLine * depthFade * scanWave * (0.10 + bass * 0.28 + peak * 0.14);

    // 4 deep parallax background silk threads for 3D loom depth
    for (int i = 0; i < 4; i++) {
        float fi = float(i);
        float zDepth = 1.45 + fi * 0.25;
        vec2 bp = q * zDepth;
        float specCoord = fract(bp.x * 0.22 + 0.5 + fi * 0.17 - t * 0.18);
        float spec = sampleFFT(specCoord);
        float phase = fi * 1.5707 + t * (1.1 + fi * 0.22);
        float wave = 0.52 * sin(bp.x * (freq * 0.68 + fi * 0.18) + phase)
                   + 0.22 * cos(bp.x * (freq * 1.35) - phase * 1.45) * (0.55 + mid * 0.9);
        float y = wave * (0.58 + spec * 0.72) + (fi - 1.5) * 0.24;
        float d = abs(bp.y - y) / zDepth;
        float halo = exp(-d * 10.5) * (0.20 + spec * 0.45);
        float core = 0.0028 / (d + 0.006);
        vec3 c = silkPalette(hue + 0.48 + fi * 0.16 + bp.x * 0.12 - t * 0.08);
        col += c * (core * 0.22 + halo * 0.28);
    }

    // 8 foreground electric silk filaments with traveling FFT spectrum wave propagation
    float crossingAcc = 0.0;
    for (int i = 0; i < 8; i++) {
        float fi = float(i);
        float normI = fi / 7.0;
        float band = chroma_AudioFFT[i];

        // Traveling spectrum wave along filament x-axis
        float travelX = fract(abs(q.x * 0.34 - t * (0.28 + 0.06 * normI) + normI * 0.5));
        float liveSpec = mix(band, sampleFFT(travelX), 0.55);

        // 3D helical depth modulation (front strands brighter & sharper)
        float zPhase = q.x * (1.2 + normI * 0.7) - t * (1.45 + fi * 0.14) + fi * 0.92;
        float zWave = 0.5 + 0.5 * cos(zPhase);
        float depthWeight = mix(0.45, 1.25, zWave);

        // Bass-synced tension harmonic
        float tension = 1.0 + bass * 0.48 + beatPulse * 0.28;
        float phase = fi * 0.785398 + t * (1.35 + fi * 0.16);
        float wave = 0.44 * sin(q.x * (freq + fi * 0.24) + phase)
                   + 0.19 * cos(q.x * (freq * 2.15) - phase * 1.38) * (0.45 + mid * 0.95)
                   + 0.09 * sin(q.x * (freq * 3.8) + t * 3.6 + fi) * (0.35 + high * 1.15);

        float envelope = 0.55 + 0.45 * cos(q.x * 0.75);
        float y = wave * (0.48 + liveSpec * 0.88) * tension * envelope
                + (fi - 3.5) * (0.105 + 0.025 * sin(t * 0.9 + fi));

        float dist = abs(q.y - y);

        // Traveling electric surge packet along each filament
        float surge = pow(max(0.5 + 0.5 * sin(q.x * 2.4 - t * (3.2 + fi * 0.35) + fi * 1.7), 0.0), 6.0);
        float energy = (0.62 + liveSpec * 1.25 + surge * (0.45 + peak * 0.75)) * depthWeight;

        float core = 0.0052 / (dist + 0.0038);
        float innerGlow = exp(-dist * 18.0);
        float silkHalo = exp(-dist * 5.8) * (0.28 + high * 0.55 + rms * 0.25);

        vec3 strandCol = silkPalette(hue + normI * 0.58 + q.x * 0.18 + t * 0.09);
        vec3 hotCoreCol = mix(strandCol, vec3(1.0, 0.97, 0.94), 0.68);

        col += hotCoreCol * core * 0.24 * energy;
        col += strandCol * (innerGlow * 0.52 + silkHalo * 0.24) * energy;
        crossingAcc += exp(-dist * 26.0) * (0.35 + liveSpec * 0.65);
    }

    // Iridescent harmonic interference nodes where silk filaments cross
    float nodeSpark = pow(max(crossingAcc - 0.75, 0.0), 2.1);
    col += mix(silkPalette(hue + 0.22 - t * 0.12), vec3(1.0, 0.96, 1.0), 0.55)
         * nodeSpark * (0.55 + beatPulse * 0.85);

    // Subtle edge vignette to frame the loom
    float vig = 1.0 - smoothstep(0.95, 2.25, rad);
    col *= (0.42 + 0.58 * vig) * intensity;

    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
