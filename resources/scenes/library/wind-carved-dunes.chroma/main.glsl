// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity
#version 450
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 fragColor;

layout(set = 0, binding = 0) uniform Uniforms {
    vec4 chroma_Time;        // .x = elapsed seconds, .y = dt, .z = frame, .w = aspect
    vec4 chroma_Resolution;  // .x = width, .y = height, .z = 1/w, .w = 1/h
    vec4 chroma_BPM;         // .x = BPM
    vec4 chroma_AudioRMS;    // .x = RMS [0..1]
    vec4 chroma_AudioPeak;   // .x = Peak [0..1]
    float chroma_AudioFFT[8];// 8 log-spaced FFT bands [0..1]
    vec4 chroma_Ctrl0;       // .x=speed, .y=intensity, .z=warp, .w=invert
    vec4 chroma_Ctrl1;       // .x=tint blend, .yz=focus
};

layout(set = 1, binding = 3) uniform texture2D _chroma_spectrum_tex;
layout(set = 1, binding = 4) uniform sampler _chroma_spectrum_samp;
#define chroma_Spectrum sampler2D(_chroma_spectrum_tex, _chroma_spectrum_samp)

const float TAU = 6.28318530;

float hash21(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

float vnoise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash21(i), hash21(i + vec2(1.0, 0.0)), u.x),
        mix(hash21(i + vec2(0.0, 1.0)), hash21(i + vec2(1.0, 1.0)), u.x),
        u.y
    );
}

float fbm(vec2 p) {
    float v = 0.0;
    float a = 0.5;
    for (int i = 0; i < 4; i++) {
        v += a * vnoise(p);
        p = p * 2.04 + vec2(3.1, 7.4);
        a *= 0.5;
    }
    return v;
}

float sampleSpec(float x) {
    return texture(chroma_Spectrum, vec2(clamp(x, 0.0, 1.0), 0.5)).r;
}

// Sculpted sharp-crested star-dune profile with parallax lateral wind glide
float duneRidge(float x, float layer, float depth, float ts, float warp) {
    float parallax = 0.85 + depth * 2.45;
    float px = x * (1.35 + depth * 0.85) + ts * parallax * 1.45;
    // Sharp wind-carved ridge harmonics (triangular-ish sharpened waves)
    float w1 = sin(px * 1.72 + layer * 2.13);
    float crest1 = 1.0 - abs(w1);
    float w2 = sin(px * 3.25 - ts * 1.15 + layer * 4.7) * 0.44;
    float n3 = (vnoise(vec2(px * 1.95, layer * 5.7 + ts * 0.65)) - 0.5) * (0.78 + warp * 0.95);
    return (crest1 * 0.64 + w2 * 0.34 + n3 * 0.46 - 0.28) * (0.135 + 0.042 * depth);
}

vec3 acesToneMap(vec3 x) {
    vec3 a = x * (2.51 * x + 0.03);
    vec3 b = x * (2.43 * x + 0.59) + 0.14;
    return clamp(a / max(b, vec3(0.0001)), 0.0, 1.0);
}

void main() {
    float aspect = chroma_Time.w > 0.01 ? chroma_Time.w : (chroma_Resolution.x / max(chroma_Resolution.y, 1.0));
    float t = chroma_Time.x;
    float bpm = chroma_BPM.x > 1.0 ? chroma_BPM.x : 120.0;
    float beatPulse = pow(max(0.5 + 0.5 * sin(t * (bpm / 60.0) * TAU), 0.0001), 4.0);

    float speed = 1.05 + chroma_Ctrl0.x * 1.95;
    float intensity = 0.68 + chroma_Ctrl0.y * 0.56;
    float warp = chroma_Ctrl0.z;
    float invertFlag = chroma_Ctrl0.w;

    float rms = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float peak = clamp(chroma_AudioPeak.x, 0.0, 1.0);
    float bass = 0.5 * (chroma_AudioFFT[0] + chroma_AudioFFT[1]);
    float mid = 0.5 * (chroma_AudioFFT[3] + chroma_AudioFFT[4]);
    float high = 0.5 * (chroma_AudioFFT[6] + chroma_AudioFFT[7]);

    float ts = t * speed;

    // Sweeping low-altitude flyover camera glide
    float camSwayX = 0.28 * sin(ts * 0.72);
    float camBobY = 0.055 * sin(ts * 1.05) + 0.026 * bass;
    float x = uv.x * aspect + camSwayX;
    float y = (1.0 - uv.y) + camBobY;

    // Dune (2021) golden-hour / twilight sky: midnight cobalt-indigo -> burnt violet-crimson -> molten amber-gold
    vec3 skyZenith = vec3(0.008, 0.012, 0.068);
    vec3 skyMid = vec3(0.18, 0.018, 0.095);
    vec3 skyAmber = vec3(0.72, 0.16, 0.012);
    vec3 skyHorizon = vec3(0.95, 0.32, 0.018);

    vec3 col = mix(skyHorizon, skyAmber, smoothstep(0.38, 0.58, y));
    col = mix(col, skyMid, smoothstep(0.52, 0.74, y));
    col = mix(col, skyZenith, smoothstep(0.70, 0.98, y));

    // Bass-synced molten amber horizon atmospheric bloom
    float horizonGlow = exp(-abs(y - 0.52) * 11.0) * (0.20 + 0.45 * bass + 0.28 * beatPulse);
    col += vec3(0.88, 0.24, 0.015) * horizonGlow;

    // Emerging twilight stars high in the zenith sky
    vec2 starUv = vec2(x + ts * 0.08, y) * 32.0;
    vec2 sCell = floor(starUv);
    vec2 sLoc = fract(starUv) - 0.5;
    float sh = hash21(sCell);
    if (sh > 0.94 && y > 0.62) {
        float sd = length(sLoc - (vec2(hash21(sCell + 7.1), hash21(sCell + 19.3)) - 0.5) * 0.6);
        float twinkle = 0.55 + 0.45 * sin(t * 4.5 + sh * 40.0);
        col += vec3(0.72, 0.84, 1.25) * exp(-sd * sd * 240.0) * smoothstep(0.64, 0.92, y) * twinkle * 0.75;
    }

    // Sweeping high-altitude twilight cirrus clouds catching crimson-amber sun light
    float cloudNoise = fbm(vec2(x * 1.45 - ts * 0.85, y * 5.2 + sin(x * 0.8) * 0.2));
    float cloudMask = smoothstep(0.50, 0.84, cloudNoise) * smoothstep(0.52, 0.76, y) * smoothstep(1.02, 0.78, y);
    vec3 cloudCol = mix(vec3(0.24, 0.032, 0.12), vec3(0.85, 0.26, 0.03), smoothstep(0.82, 0.56, y));
    col = mix(col, cloudCol, cloudMask * 0.48);

    // Smooth limb-darkened golden sun disc + soft Mie corona (zero clipping)
    vec2 sunPos = vec2((0.64 + 0.09 * sin(ts * 0.36)) * aspect + camSwayX, 0.65 + 0.035 * cos(ts * 0.44));
    vec2 sunDelta = vec2(x, y) - sunPos;
    float sunDist = length(sunDelta);
    float sunAng = atan(sunDelta.y, sunDelta.x);

    // Subtle crepuscular sunbeams fanning across the sky
    float sunRays = 0.5 + 0.5 * sin(sunAng * 12.0 + ts * 1.45);
    col += vec3(0.88, 0.28, 0.02) * exp(-sunDist * 3.6) * (0.20 + 0.18 * sunRays * (0.5 + 0.5 * mid));

    // Limb-darkened solar disc (deep amber edge -> molten gold core)
    float sunRad = 0.072 + 0.006 * bass;
    float sunDisc = smoothstep(sunRad + 0.012, sunRad - 0.014, sunDist);
    float limb = sqrt(max(1.0 - clamp(sunDist / sunRad, 0.0, 1.0) * clamp(sunDist / sunRad, 0.0, 1.0), 0.0));
    vec3 sunColor = mix(vec3(0.98, 0.26, 0.015), vec3(1.28, 0.68, 0.12), pow(limb, 0.6));
    col = mix(col, sunColor, sunDisc * 0.90);

    // 7 layered wind-carved sand dune ranges from distant horizon to foreground
    for (int i = 0; i < 7; i++) {
        float fi = float(i);
        float depth = fi / 6.0; // 0 = distant, 1 = close foreground
        float baseH = 0.60 - depth * 0.47;

        float specU = clamp(0.1 + fract(x * 0.35 + fi * 0.13) * 0.8, 0.04, 0.96);
        float specH = sampleSpec(specU);
        float audioLift = (0.016 + 0.042 * depth) * (bass * sin(x * 2.8 + fi + ts * 1.6) + specH * 0.52);

        float h = baseH + duneRidge(x, fi, depth, ts, warp) + audioLift;
        float hNext = baseH + duneRidge(x + 0.018, fi, depth, ts, warp) + audioLift;
        float slope = (hNext - h) * 34.0;

        float mask = smoothstep(h + 0.004, h - 0.004, y);
        if (mask > 0.001) {
            // Animated wind-carved sand ripples flowing rapidly across each dune face
            float ripSpeed = (5.5 + 8.5 * depth) * ts;
            float ripple = sin((x * (24.0 + 18.0 * depth) + y * 58.0 - ripSpeed) + sin(x * 7.0 + fi) * 2.0) * 0.5 + 0.5;
            float crestDist = max(h - y, 0.0);
            float crestGlow = exp(-crestDist * (62.0 - 16.0 * depth));

            // Deep dark plum-indigo leeward shadows vs rich terracotta-gold windward crests
            vec3 litSand = mix(vec3(0.54, 0.14, 0.015), vec3(0.88, 0.28, 0.022), depth);
            vec3 shadeSand = mix(vec3(0.032, 0.012, 0.068), vec3(0.014, 0.006, 0.036), depth);
            float sunLit = smoothstep(-0.24, 0.40, slope);

            vec3 duneCol = mix(shadeSand, litSand, sunLit);
            duneCol *= 0.72 + 0.38 * ripple * (0.45 + 0.55 * depth);

            // Crisp grazing rim highlights along sharp dune crests (pulses on highs & spectrum)
            float windPulse = 0.50 + 0.78 * high + 0.48 * peak + 0.55 * specH;
            vec3 crestCol = mix(vec3(1.15, 0.44, 0.035), vec3(1.28, 0.68, 0.10), depth);
            duneCol += crestCol * crestGlow * windPulse * (0.38 + 0.62 * sunLit);

            // Atmospheric twilight aerial perspective haze on distant ridges
            vec3 hazeCol = mix(vec3(0.14, 0.025, 0.085), vec3(0.45, 0.11, 0.022), smoothstep(0.0, 0.6, 1.0 - depth));
            duneCol = mix(hazeCol * 0.72, duneCol, 0.54 + 0.46 * depth);

            col = mix(col, duneCol, mask);
        }

        // Wind-blown glowing gold/cyan sand ribbons lifting off dune crests on audio hits
        float ribbonBand = exp(-abs(y - (h + 0.018 + 0.020 * sin(x * 5.2 - ts * 6.4 + fi))) * (48.0 - 12.0 * depth));
        float ribbonNoise = vnoise(vec2(x * 4.8 - ts * (6.2 + 4.8 * depth), fi * 7.3 + y * 12.0));
        float ribbonMask = ribbonBand * smoothstep(0.38, 0.84, ribbonNoise);
        float cyanMix = smoothstep(0.35, 0.85, sin(x * 2.4 - ts * 2.2 + fi * 1.9) * 0.5 + 0.5) * (0.35 + 0.65 * high);
        vec3 ribbonCol = mix(vec3(1.18, 0.48, 0.04), vec3(0.03, 0.78, 1.15), cyanMix);
        col += ribbonCol * ribbonMask * (0.22 + 0.78 * high + 0.48 * peak + 0.35 * beatPulse) * (0.40 + 0.60 * depth);
    }

    // Fast foreground glowing gold & cyan sand-ember streaks driven by wind & hi-hats
    float gust = vnoise(vec2(x * 3.4 - ts * 8.5, y * 16.0 + sin(x * 3.5 - ts * 3.2) * 0.85));
    float gust2 = vnoise(vec2(x * 6.8 - ts * 11.5, y * 24.0 - cos(x * 4.2 + ts * 2.2) * 0.55));
    vec3 gustCol = mix(vec3(1.05, 0.42, 0.04), vec3(0.04, 0.72, 1.08), smoothstep(0.45, 0.85, gust2) * 0.55);
    col += gustCol * smoothstep(0.60, 0.92, gust * 0.6 + gust2 * 0.4) * (0.14 + 0.32 * high + 0.22 * rms);

    // Optional twilight cobalt-amethyst palette shift via tint control (Ctrl1.x)
    float tintMix = clamp(chroma_Ctrl1.x, 0.0, 1.0);
    vec3 coolTwilight = vec3(col.b * 0.72 + col.r * 0.22, col.g * 0.65 + col.b * 0.35, col.r * 0.88 + col.b * 0.52);
    col = mix(col, coolTwilight, tintMix * 0.45);

    col *= intensity * (0.90 + 0.20 * rms);
    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(0.4545));
    col = mix(col, vec3(1.0) - col, step(0.5, invertFlag));

    fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
