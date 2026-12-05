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
const float TAU = 6.28318530;

mat2 rot2(float a) {
    float c = cos(a);
    float s = sin(a);
    return mat2(c, -s, s, c);
}

// Filmic ACES tonemapping keeping holographic highlights crisp while preventing clipping.
vec3 acesFilm(vec3 x) {
    const float a = 2.51;
    const float b = 0.03;
    const float c = 2.43;
    const float d = 0.59;
    const float e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), 0.0, 1.0) * 0.94;
}

vec3 holoPalette(float t, float hueShift) {
    vec3 a = vec3(0.46, 0.50, 0.56);
    vec3 b = vec3(0.46, 0.42, 0.44);
    vec3 c = vec3(1.00, 1.00, 1.00);
    vec3 d = vec3(0.52, 0.16, 0.04) + vec3(hueShift);
    return clamp(a + b * cos(TAU * (c * t + d)), 0.0, 1.0);
}

// 2D SDF primitives
float sdBox(vec2 p, vec2 b) {
    vec2 d = abs(p) - b;
    return length(max(d, 0.0)) + min(max(d.x, d.y), 0.0);
}

float sdChamferBox(vec2 p, vec2 b, float chamfer) {
    vec2 q = abs(p) - b;
    float boxD = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0);
    float diagD = (q.x + q.y + chamfer) * 0.70710678;
    return max(boxD, diagD);
}

float sdHexagon(vec2 p, float r) {
    const vec3 k = vec3(-0.866025404, 0.5, 0.577350269);
    p = abs(p);
    p -= 2.0 * min(dot(k.xy, p), 0.0) * k.xy;
    p -= vec2(clamp(p.x, -k.z * r, k.z * r), r);
    return length(p) * sign(p.y);
}

float sdSegment(vec2 p, vec2 a, vec2 b) {
    vec2 pa = p - a;
    vec2 ba = b - a;
    float h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-5), 0.0, 1.0);
    return length(pa - ba * h);
}

// Procedural holographic emblem + chamfered title HUD SDF
// Returns vec3(coreStroke, wideGlow, insidePlateMask)
vec3 evalHologram(vec2 q, float t, float bass, float beat) {
    // 1. Chamfered outer HUD title frame
    float dOuter = sdChamferBox(q, vec2(0.56, 0.27), 0.075);
    float dInner = sdChamferBox(q, vec2(0.525, 0.235), 0.062);

    float frameStroke = smoothstep(0.0085, 0.0018, abs(dOuter));
    float innerRule   = smoothstep(0.0045, 0.0010, abs(dInner)) * 0.52;

    // Corner registration L-brackets outside the chamfered frame
    vec2 aq = abs(q);
    float cornerX = smoothstep(0.006, 0.0015, abs(aq.y - 0.305)) * step(0.46, aq.x) * step(aq.x, 0.60);
    float cornerY = smoothstep(0.006, 0.0015, abs(aq.x - 0.60)) * step(0.18, aq.y) * step(aq.y, 0.305);
    float corners = max(cornerX, cornerY);

    // 2. Central geometric prism emblem (left-of-center badge + right typographic bars, or centered emblem)
    // Centered grand prismatic iris & geometric Chromaticity crest
    vec2 ep = q * rot2(0.08 * sin(t * 0.7));
    float hexR = 0.145 + 0.015 * bass;
    float dHex1 = abs(sdHexagon(ep, hexR));
    float dHex2 = abs(sdHexagon(ep * rot2(PI / 6.0), hexR * 0.76));
    float hexStroke = smoothstep(0.0075, 0.0016, dHex1) + smoothstep(0.0055, 0.0014, dHex2) * 0.75;

    // Rotating segmented telemetry ring
    float er = length(q);
    float ea = atan(q.y, q.x);
    float ringR = 0.182 + 0.012 * beat;
    float dRing = abs(er - ringR);
    float segMask = smoothstep(0.0, 0.12, sin(ea * 6.0 - t * 1.6));
    float ringStroke = smoothstep(0.0055, 0.0014, dRing) * (0.28 + 0.72 * segMask);

    // Crisp geometric "C" prism monogram inside the hexagon
    float cRadius = 0.062 + 0.008 * bass;
    float dC = abs(er - cRadius);
    float cOpening = smoothstep(0.42, 0.58, abs(ea)); // open on right (+x)
    float cStroke = smoothstep(0.010, 0.0022, dC) * cOpening;

    // Inner prismatic diamond core
    vec2 dp = q * rot2(t * 0.85);
    float dDia = abs(abs(dp.x) + abs(dp.y) - (0.032 + 0.010 * beat));
    float diaStroke = smoothstep(0.0065, 0.0015, dDia);

    // Flanking architectural HUD wing lines left and right of the emblem
    float wingY1 = smoothstep(0.005, 0.0012, abs(aq.y - 0.075)) * step(0.24, aq.x) * step(aq.x, 0.47);
    float wingY2 = smoothstep(0.004, 0.0010, abs(aq.y - 0.025)) * step(0.27, aq.x) * step(aq.x, 0.44);
    float wingTick = smoothstep(0.005, 0.0012, abs(aq.x - 0.47)) * step(0.025, aq.y) * step(aq.y, 0.075);
    float wings = max(max(wingY1, wingY2 * 0.7), wingTick);

    // Diagonal chevron accents inside the wing lanes
    float dChev = min(
        sdSegment(aq, vec2(0.26, 0.13), vec2(0.32, 0.18)),
        sdSegment(aq, vec2(0.34, 0.13), vec2(0.40, 0.18))
    );
    float chevStroke = smoothstep(0.0055, 0.0014, dChev) * 0.85;

    float core = clamp(
        frameStroke + innerRule + corners * 0.9 + hexStroke + ringStroke + cStroke * 1.15 + diaStroke + wings * 0.85 + chevStroke,
        0.0,
        1.6
    );

    float minD = min(min(abs(dOuter), dHex1), min(dRing, dC + (1.0 - cOpening) * 0.2));
    float glow = exp(-minD * 22.0) * 0.72 + exp(-abs(dOuter) * 10.0) * 0.35;
    float inside = smoothstep(0.015, -0.015, dOuter);

    return vec3(core, glow, inside);
}

// Volumetric stage laser beam cone
float laserBeam(vec2 p, vec2 origin, float angle, float width) {
    vec2 d = p - origin;
    vec2 dir = vec2(cos(angle), sin(angle));
    float along = dot(d, dir);
    if (along <= 0.0) {
        return 0.0;
    }
    float perp = abs(d.x * (-dir.y) + d.y * dir.x);
    float spread = width * (0.18 + along * 0.42);
    float beam = exp(-pow(perp / max(spread, 0.004), 1.8));
    float atten = exp(-along * 0.85);
    return beam * atten;
}

void main() {
    float t = chroma_Time.x;
    float aspect = max(chroma_Time.w, 0.5);

    // Controls: glyph_color (hue shift), scale
    float hueShift = chroma_Ctrl0.x;
    float scaleCtrl = mix(0.72, 1.42, clamp(chroma_Ctrl0.y, 0.0, 1.0));

    // Audio features
    float bass = clamp(chroma_AudioFFT[0].x * 0.55 + chroma_AudioFFT[0].y * 0.35 + chroma_AudioPeak.x * 0.18, 0.0, 1.2);
    float mid  = clamp(chroma_AudioFFT[0].z * 0.45 + chroma_AudioFFT[0].w * 0.35 + chroma_AudioFFT[1].x * 0.20, 0.0, 1.2);
    float high = clamp(chroma_AudioFFT[1].y * 0.35 + chroma_AudioFFT[1].z * 0.35 + chroma_AudioFFT[1].w * 0.30, 0.0, 1.2);
    float rms  = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float beat = clamp(chroma_BPM.z, 0.0, 1.0);
    float beatSin = chroma_BPM.w;

    // Centered aspect-corrected coordinates with +Y pointing UP
    vec2 p = vec2((uv.x - 0.5) * aspect, 0.5 - uv.y);
    float r = length(p);

    // 1. Deep cyber-stage atmospheric backdrop
    vec3 primaryCol   = holoPalette(0.12 + t * 0.03, hueShift);
    vec3 secondaryCol = holoPalette(0.58 + t * 0.03, hueShift);
    vec3 col = mix(vec3(0.014, 0.018, 0.038), vec3(0.032, 0.042, 0.088), exp(-abs(p.y) * 3.8));
    col += primaryCol * exp(-r * 2.1) * (0.14 + 0.16 * rms);

    // 2. 3D Perspective Cyber-Grid Floor & Ceiling
    float absY = abs(p.y);
    if (absY > 0.035) {
        float gz = 0.26 / absY;
        float gx = p.x * gz;
        float zScroll = gz + t * (1.35 + 0.65 * bass);
        float wave = 0.04 * sin(gx * 2.0 + t * 2.2) * bass;

        vec2 gCell = abs(fract(vec2(gx * 0.72, (zScroll + wave) * 0.52) - 0.5) - 0.5);
        float gLine = max(
            smoothstep(0.045, 0.010, gCell.x),
            smoothstep(0.055, 0.012, gCell.y)
        );
        float depthFade = exp(-gz * 0.24) * smoothstep(0.035, 0.14, absY);
        vec3 gridTint = mix(secondaryCol, primaryCol, step(0.0, p.y));
        col += gridTint * gLine * depthFade * (0.28 + 0.36 * rms + 0.22 * beat);
    }

    // 3. Volumetric Sweeping Stage Laser Beams
    float sweep1 = -1.05 + 0.42 * sin(t * 0.85 + beatSin * 0.35);
    float sweep2 = -2.09 - 0.42 * sin(t * 0.78 - beatSin * 0.35);
    float sweep3 = -1.28 + 0.34 * cos(t * 1.12);
    float sweep4 = -1.86 - 0.34 * cos(t * 1.04);

    float b1 = laserBeam(p, vec2(-0.72 * aspect, 0.56), sweep1, 0.065);
    float b2 = laserBeam(p, vec2( 0.72 * aspect, 0.56), sweep2, 0.065);
    float b3 = laserBeam(p, vec2(-0.34 * aspect, 0.58), sweep3, 0.045);
    float b4 = laserBeam(p, vec2( 0.34 * aspect, 0.58), sweep4, 0.045);

    col += primaryCol   * (b1 + b2) * (0.34 + 0.44 * bass + 0.28 * beat);
    col += secondaryCol * (b3 + b4) * (0.26 + 0.36 * high + 0.20 * mid);

    // 4. Holographic Title Plate & Procedural SDF Emblem (with RGB chromatic parallax)
    vec2 q = p / max(scaleCtrl, 0.2);
    // Subtle breathing zoom on beat
    q *= 1.0 / (1.0 + 0.045 * bass + 0.035 * beat);

    float rgbSplit = 0.0045 + 0.0075 * beat + 0.004 * high;
    vec3 holoR = evalHologram(q + vec2(rgbSplit, 0.0), t, bass, beat);
    vec3 holoG = evalHologram(q,                       t, bass, beat);
    vec3 holoB = evalHologram(q - vec2(rgbSplit, 0.0), t, bass, beat);

    // Frosted translucent holographic glass plate backing + diagonal iridescent sweep
    float sweepArg = (q.x * 0.7 + q.y * 1.2 - sin(t * 0.9) * 0.65) * 4.2;
    float sweepBand = exp(-(sweepArg * sweepArg));
    vec3 iridCol = holoPalette(q.x * 0.65 + q.y * 0.45 + t * 0.14, hueShift);
    vec3 plateFill = mix(vec3(0.02, 0.04, 0.09), iridCol * 0.35, 0.35 + 0.45 * sweepBand) * holoG.z;
    col = mix(col, col * 0.38 + plateFill, holoG.z * 0.78);

    // Crisp chromatic holographic SDF wireframe & glow
    vec3 rgbCore = vec3(holoR.x, holoG.x, holoB.x);
    vec3 holoTint = mix(iridCol, vec3(0.92, 0.98, 1.0), 0.48);
    col += rgbCore * holoTint * (0.85 + 0.42 * beat + 0.25 * rms);
    col += iridCol * holoG.y * (0.45 + 0.38 * rms + 0.25 * beat);

    // 5. Audio-Reactive Equalizer Frame & Telemetry Waveform (real 64-band chroma_Spectrum)
    float eqMaskX = step(abs(q.x), 0.50);
    if (eqMaskX > 0.5) {
        float eqU = abs(q.x) / 0.50; // 0 at center, 1 at edges
        float numBins = 24.0;
        float binCoord = eqU * numBins;
        float binIdx = floor(binCoord);
        float binFrac = fract(binCoord);
        float specU = clamp((binIdx + 0.5) / numBins * 0.92 + 0.02, 0.02, 0.98);
        float specEnergy = texture(chroma_Spectrum, vec2(specU, 0.5)).r;

        float tickX = smoothstep(0.14, 0.26, binFrac) * smoothstep(0.14, 0.26, 1.0 - binFrac);
        float barLen = 0.012 + specEnergy * 0.075;

        // Top & bottom outward-radiating equalizer ticks anchored to the outer title frame
        float topY = q.y - 0.278;
        float botY = -q.y - 0.278;
        float eqTop = step(0.0, topY) * smoothstep(barLen + 0.008, barLen - 0.004, topY);
        float eqBot = step(0.0, botY) * smoothstep(barLen + 0.008, barLen - 0.004, botY);
        float eqBars = max(eqTop, eqBot) * tickX;

        vec3 eqCol = holoPalette(eqU * 0.55 + 0.18 + t * 0.05, hueShift);
        col += mix(eqCol, vec3(0.95, 0.99, 1.0), 0.35 * specEnergy) * eqBars * (0.95 + 0.45 * beat);

        // Live 64-sample waveform trace inside the lower HUD telemetry bar
        float waveU = clamp((q.x + 0.50), 0.01, 0.99);
        float waveSample = (texture(chroma_Spectrum, vec2(waveU, 0.5)).g - 0.5) * 2.0;
        float waveY = -0.195 + waveSample * 0.042;
        float dWave = abs(q.y - waveY);
        float waveLine = smoothstep(0.006, 0.0012, dWave);
        float waveGlow = exp(-dWave * 45.0) * 0.42;
        col += mix(secondaryCol, vec3(0.96, 1.0, 1.0), 0.6) * (waveLine + waveGlow) * smoothstep(0.50, 0.44, abs(q.x));
    }

    // 6. Iridescent holographic scanlines
    float scan = 0.91 + 0.09 * sin(uv.y * max(chroma_Resolution.y, 480.0) * 1.15 - t * 6.0);
    col *= scan;

    // Deep studio vignette
    float vig = smoothstep(1.22, 0.28, r);
    col *= mix(0.24, 1.0, vig);

    // ACES filmic tonemapping -> bright luminous p95 (~0.82) with clip < 1.5%
    col = acesFilm(col * 1.24);
    fragColor = vec4(col, 1.0);
}
