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
    vec4 chroma_AudioFFT[2];
    vec4 chroma_Ctrl0;
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

const float PI = 3.14159265;

mat2 rot2(float a) {
    float c = cos(a);
    float s = sin(a);
    return mat2(c, -s, s, c);
}

// Filmic ACES tonemapping keeping highlights luminous while preventing clipping.
vec3 acesFilm(vec3 x) {
    const float a = 2.51;
    const float b = 0.03;
    const float c = 2.43;
    const float d = 0.59;
    const float e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), 0.0, 1.0) * 0.94;
}

vec3 studioPalette(float u, float palMode, float t) {
    // 0: Sunrise (amber / coral / magenta / gold)
    vec3 sunA = mix(vec3(1.00, 0.36, 0.14), vec3(0.95, 0.18, 0.56), smoothstep(0.0, 0.65, u));
    vec3 sunB = mix(sunA, vec3(1.00, 0.78, 0.24), smoothstep(0.55, 1.0, u));

    // 1: Midnight (cobalt / electric cyan / ultraviolet)
    vec3 midA = mix(vec3(0.16, 0.52, 1.00), vec3(0.08, 0.92, 0.96), smoothstep(0.0, 0.55, u));
    vec3 midB = mix(midA, vec3(0.68, 0.26, 1.00), smoothstep(0.50, 1.0, u));

    // 2: Precision Lab (emerald / clinical teal / ice white)
    vec3 labA = mix(vec3(0.06, 0.88, 0.54), vec3(0.14, 0.82, 0.94), smoothstep(0.0, 0.60, u));
    vec3 labB = mix(labA, vec3(0.84, 0.96, 1.00), smoothstep(0.60, 1.0, u));

    vec3 col;
    if (palMode < 0.33) {
        col = sunB;
    } else if (palMode < 0.78) {
        col = midB;
    } else {
        col = labB;
    }
    // Gentle harmonic hue shimmer
    col *= 0.92 + 0.08 * sin(u * 6.0 - t * 1.4);
    return col;
}

// Sample real 64-band chroma_Spectrum FFT (.r) with 3-band EQ trim
float sampleBand(float u, float lowGain, float midGain, float highGain) {
    float su = clamp(u * 0.92 + 0.02, 0.015, 0.985);
    float raw = texture(chroma_Spectrum, vec2(su, 0.5)).r;
    float neighL = texture(chroma_Spectrum, vec2(max(su - 0.016, 0.015), 0.5)).r;
    float neighR = texture(chroma_Spectrum, vec2(min(su + 0.016, 0.985), 0.5)).r;
    float smoothSpec = raw * 0.64 + (neighL + neighR) * 0.18;

    float wLow  = 1.0 - smoothstep(0.18, 0.42, u);
    float wHigh = smoothstep(0.55, 0.82, u);
    float wMid  = clamp(1.0 - wLow - wHigh, 0.0, 1.0);
    float eqGain = wLow * lowGain + wMid * midGain + wHigh * highGain;

    // Gentle perceptual tilt so highs remain crisp and expressive
    float tilt = mix(0.95, 1.38, u);
    return clamp(smoothSpec * eqGain * tilt, 0.0, 1.15);
}

// Evaluate the mirrored 32-band studio spectrum bars + peak-hold caps + live oscilloscope
vec3 renderStage(
    vec2 sp,
    float horizon,
    float lowGain,
    float midGain,
    float highGain,
    float palMode,
    float bass,
    float rms,
    float beat,
    float t,
    bool isReflection
) {
    float stageH = max(1.0 - horizon, 0.001);
    float yRel = (sp.y - horizon) / stageH; // 0 at horizon, 1 at top
    vec3 col = vec3(0.0);

    // 1. Concentric radial spectrum halo behind the analyzer bars
    vec2 rp = vec2((sp.x - 0.5) * max(chroma_Time.w, 1.0), yRel - 0.34);
    float rr = length(rp);
    float ra = abs(atan(rp.x, max(rp.y + 0.38, 0.001))) / PI;
    float radSpec = sampleBand(clamp(ra * 1.15, 0.0, 1.0), lowGain, midGain, highGain);
    float ringR = 0.30 + 0.15 * radSpec + 0.03 * bass;
    float radialArc = exp(-abs(rr - ringR) * 34.0) * smoothstep(0.0, 0.12, yRel);
    float radialBloom = exp(-abs(rr - ringR) * 7.5) * 0.24 * smoothstep(0.0, 0.15, yRel);
    vec3 radialCol = studioPalette(clamp(ra + 0.15, 0.0, 1.0), palMode, t);
    col += radialCol * (radialArc * (0.55 + 0.45 * beat) + radialBloom * (0.45 + 0.65 * rms));

    // 2. Stereo-mirrored 32-band precision LED/crystal spectrum bars
    float mirrorX = abs(sp.x - 0.5) * 2.0; // 0 at center (sub-bass), 1 at edges (highs)
    float numBars = 28.0;
    float barCoord = mirrorX * numBars;
    float barIdx = floor(barCoord);
    float barFrac = fract(barCoord);
    float bandU = clamp((barIdx + 0.5) / numBars, 0.0, 1.0);

    float energy = sampleBand(bandU, lowGain, midGain, highGain);
    // Neighbor max for floating peak-hold cap
    float peakEnergy = max(
        energy,
        max(
            sampleBand(clamp(bandU - 1.0 / numBars, 0.0, 1.0), lowGain, midGain, highGain),
            sampleBand(clamp(bandU + 1.0 / numBars, 0.0, 1.0), lowGain, midGain, highGain)
        ) * 0.94
    );

    float barH = clamp(0.05 + energy * 0.68, 0.04, 0.84);
    float capH = clamp(barH + 0.045 + 0.035 * max(peakEnergy - energy, 0.0) + 0.015 * beat, 0.08, 0.90);

    // Crisp bar width with clean gutter
    float barMaskX = smoothstep(0.11, 0.20, barFrac) * smoothstep(0.11, 0.20, 1.0 - barFrac);
    // Segmented precision LED cells along vertical axis
    float segCount = 26.0;
    float segFrac = fract(yRel * segCount);
    float segMask = smoothstep(0.10, 0.22, segFrac) * smoothstep(0.08, 0.20, 1.0 - segFrac);
    float cellMask = mix(0.86, 1.0, segMask);

    // Bar body
    float barMaskY = smoothstep(0.0, 0.012, yRel) * smoothstep(barH + 0.010, barH - 0.008, yRel);
    float inBar = barMaskX * barMaskY * step(0.0, yRel);

    // Vertical luminance gradient inside bar (deep base -> luminous tip)
    float vGrad = clamp(yRel / max(barH, 0.01), 0.0, 1.0);
    vec3 barCol = studioPalette(bandU, palMode, t);
    vec3 barTipCol = mix(barCol, vec3(1.0, 0.97, 0.92), 0.35 * vGrad * vGrad);
    float bevelX = 0.82 + 0.28 * sin(barFrac * PI);

    col += barTipCol * inBar * cellMask * bevelX * (0.42 + 0.85 * vGrad) * (0.95 + 0.25 * beat);

    // Soft atmospheric bloom around active bar top
    float tipGlow = exp(-abs(yRel - barH) * 18.0) * barMaskX * (0.28 + 0.45 * energy) * step(0.0, yRel);
    col += barCol * tipGlow;

    // Crisp floating peak-hold cap
    float capY = smoothstep(0.012, 0.003, abs(yRel - capH));
    float capHalo = exp(-abs(yRel - capH) * 32.0) * 0.35;
    vec3 capCol = mix(barCol, vec3(1.0, 0.98, 0.95), 0.62);
    col += capCol * barMaskX * (capY * 1.15 + capHalo) * step(0.0, yRel);

    // 3. Live 64-sample Oscilloscope Ribbon (chroma_Spectrum.g centered at 0.5)
    float waveU = clamp(sp.x, 0.01, 0.99);
    float waveRaw = (texture(chroma_Spectrum, vec2(waveU, 0.5)).g - 0.5) * 2.0;
    float waveL   = (texture(chroma_Spectrum, vec2(max(waveU - 0.015, 0.01), 0.5)).g - 0.5) * 2.0;
    float waveR   = (texture(chroma_Spectrum, vec2(min(waveU + 0.015, 0.99), 0.5)).g - 0.5) * 2.0;
    float waveVal = waveRaw * 0.55 + (waveL + waveR) * 0.225;

    // Subtle harmonic carrier so the oscilloscope always stays alive even in quiet rests
    float waveIdle = 0.025 * sin(sp.x * 18.0 + t * 3.8) * cos(sp.x * 5.0 - t * 1.6);
    float oscCenter = 0.74;
    float oscY = oscCenter + waveVal * (0.26 + 0.12 * bass) + waveIdle;

    float dOsc = abs(yRel - oscY);
    float oscCore = smoothstep(0.011, 0.002, dOsc);
    float oscBloom = exp(-dOsc * 22.0) * 0.45;

    // Subtle chromatic dispersion on the oscilloscope laser trace
    float oscR = smoothstep(0.014, 0.003, abs(yRel - (oscY + 0.005)));
    float oscB = smoothstep(0.014, 0.003, abs(yRel - (oscY - 0.005)));
    vec3 oscCol = mix(studioPalette(waveU, palMode, t), vec3(0.96, 0.99, 1.0), 0.58);
    vec3 oscDisp = vec3(oscR, oscCore, oscB) * 0.85 + oscCol * (oscCore * 0.55 + oscBloom);

    // Fade oscilloscope gracefully at screen left/right edges
    float edgeFade = smoothstep(0.0, 0.08, sp.x) * smoothstep(0.0, 0.08, 1.0 - sp.x);
    col += oscDisp * edgeFade * (isReflection ? 0.55 : 1.0);

    return col;
}

void main() {
    float t = chroma_Time.x;
    float aspect = max(chroma_Time.w, 0.5);

    // Controls: low_band, mid_band, high_band, palette
    float lowGain  = mix(0.35, 1.65, clamp(chroma_Ctrl0.x, 0.0, 1.0));
    float midGain  = mix(0.35, 1.65, clamp(chroma_Ctrl0.y, 0.0, 1.0));
    float highGain = mix(0.35, 1.65, clamp(chroma_Ctrl0.z, 0.0, 1.0));
    float palMode  = clamp(chroma_Ctrl0.w, 0.0, 1.0);

    // Audio features
    float bass = clamp(chroma_AudioFFT[0].x * 0.55 + chroma_AudioFFT[0].y * 0.35 + chroma_AudioPeak.x * 0.18, 0.0, 1.2);
    float rms  = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float beat = clamp(chroma_BPM.z, 0.0, 1.0);

    // Flip Y so yUp = 0 is bottom, yUp = 1 is top
    vec2 st = vec2(uv.x, 1.0 - uv.y);

    // Dynamic camera tilt & subtle roll on bass hits
    vec2 centered = st - 0.5;
    float roll = 0.032 * sin(t * 0.55) + 0.028 * bass * sin(t * 1.9);
    centered = rot2(roll) * centered;
    // Slight perspective pitch tilt
    float persp = 1.0 + centered.y * (0.14 + 0.08 * bass);
    vec2 sp = vec2(centered.x / persp, centered.y) + 0.5;

    float horizon = 0.36 - 0.025 * bass;

    // Deep studio obsidian background gradient
    vec3 bgTop = vec3(0.015, 0.022, 0.045);
    vec3 bgHor = vec3(0.035, 0.048, 0.085) + 0.04 * studioPalette(0.5, palMode, t) * (0.4 + rms);
    vec3 bg = mix(bgTop, bgHor, exp(-abs(sp.y - horizon) * 4.5));

    vec3 col = bg;

    if (sp.y >= horizon) {
        // Upper live analyzer stage
        col += renderStage(sp, horizon, lowGain, midGain, highGain, palMode, bass, rms, beat, t, false);
    } else {
        // Lower 3D perspective glossy reflection floor
        float depth = max(horizon - sp.y, 0.002);
        float z = 0.34 / depth;
        float gx = (sp.x - 0.5) * z * aspect;
        float gz = z + t * (1.2 + 0.8 * bass);

        // Perspective studio grid lines
        vec2 gridCell = abs(fract(vec2(gx * 0.65, gz * 0.45) - 0.5) - 0.5);
        float lineX = smoothstep(0.045, 0.010, gridCell.x);
        float lineZ = smoothstep(0.055, 0.012, gridCell.y);
        float grid = max(lineX, lineZ) * exp(-z * 0.22);
        vec3 gridCol = studioPalette(clamp(abs(sp.x - 0.5) * 1.8, 0.0, 1.0), palMode, t);
        col += gridCol * grid * (0.20 + 0.30 * rms + 0.22 * beat);

        // Micro-roughness shimmer on the glossy floor reflection
        float ripple = 0.004 * sin(gx * 12.0 + t * 2.2) * cos(gz * 6.0 - t * 1.5);
        vec2 reflSp = vec2(sp.x + ripple, horizon + depth * 1.15);
        vec3 refl = renderStage(reflSp, horizon, lowGain, midGain, highGain, palMode, bass, rms, beat, t, true);

        // Fresnel attenuation & depth fog
        float fresnel = mix(0.68, 0.14, smoothstep(0.0, 0.34, depth));
        col += refl * fresnel;
    }

    // Crisp luminous horizon laser line anchoring the 3D floor
    float horLine = smoothstep(0.0055, 0.001, abs(sp.y - horizon));
    float horGlow = exp(-abs(sp.y - horizon) * 42.0) * 0.45;
    vec3 horCol = mix(studioPalette(abs(sp.x - 0.5) * 2.0, palMode, t), vec3(0.95, 0.98, 1.0), 0.55);
    col += horCol * (horLine * 0.95 + horGlow * (0.5 + 0.5 * beat));

    // Subtle studio micro-scanline sheen
    float scan = 0.96 + 0.04 * sin(uv.y * max(chroma_Resolution.y, 360.0) * 1.2);
    col *= scan;

    // Soft studio vignette
    float vig = smoothstep(0.92, 0.24, length((st - 0.5) * vec2(1.12, 1.05)));
    col *= mix(0.32, 1.0, vig);

    // ACES filmic tonemapping -> crisp studio highlights with zero clipping
    col = acesFilm(col * 1.15);
    fragColor = vec4(col, 1.0);
}
