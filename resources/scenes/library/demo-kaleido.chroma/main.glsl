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

vec2 hash22(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.xx + p3.yz) * p3.zy);
}

vec3 jewelPalette(float t, float hueShift) {
    vec3 a = vec3(0.42, 0.36, 0.48);
    vec3 b = vec3(0.44, 0.42, 0.46);
    vec3 c = vec3(1.00, 1.00, 1.00);
    vec3 d = vec3(0.06, 0.28, 0.58) + vec3(hueShift);
    return clamp(a + b * cos(TAU * (c * t + d)), 0.0, 1.0);
}

// Filmic ACES tonemapping calibrated to keep highlights luminous while preventing clipping.
vec3 acesFilm(vec3 x) {
    const float a = 2.51;
    const float b = 0.03;
    const float c = 2.43;
    const float d = 0.59;
    const float e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), 0.0, 1.0) * 0.94;
}

// Cellular crystal Voronoi returning (edgeDist, cellIdHash, F1)
vec3 crystalVoronoi(vec2 x, float phase) {
    vec2 n = floor(x);
    vec2 f = fract(x);

    float md1 = 8.0;
    float md2 = 8.0;
    vec2 bestCell = vec2(0.0);

    for (int j = -1; j <= 1; j++) {
        for (int i = -1; i <= 1; i++) {
            vec2 g = vec2(float(i), float(j));
            vec2 o = hash22(n + g);
            o = 0.5 + 0.36 * sin(phase + TAU * o);
            vec2 r = g + o - f;
            float d = dot(r, r);
            if (d < md1) {
                md2 = md1;
                md1 = d;
                bestCell = n + g;
            } else if (d < md2) {
                md2 = d;
            }
        }
    }

    float f1 = sqrt(md1);
    float f2 = sqrt(md2);
    float edge = f2 - f1;
    float id = fract(sin(dot(bestCell, vec2(127.1, 311.7))) * 43758.5453);
    return vec3(edge, id, f1);
}

// Fold point into N-fold kaleidoscopic wedge with gentle polar inversion.
vec2 kaleidoFold(vec2 p, float segs, float spin, float bassExpand) {
    float a = atan(p.y, p.x) + spin;
    float r = length(p);
    float sector = TAU / segs;
    float fa = mod(a, sector) - 0.5 * sector;
    fa = abs(fa);

    // Subtle secondary fold for crystal symmetry depth
    float rInv = r / (r * r + 0.34 - 0.08 * bassExpand);
    vec2 k = vec2(cos(fa), sin(fa)) * mix(r, rInv, 0.42);
    return k;
}

// Domain-warped crystal heightfield & facet data
vec4 evaluateCrystal(vec2 p, float segs, float spin, float warpAmt, float bass, float t) {
    vec2 k = kaleidoFold(p, segs, spin, bass);

    // Multi-octave organic domain warp inside the mirror wedge
    vec2 q = k * (2.65 - 0.32 * bass);
    vec2 w1 = vec2(
        sin(q.y * 2.1 + t * 0.65) + cos(q.x * 1.7 - t * 0.48),
        cos(q.x * 2.2 - t * 0.55) - sin(q.y * 1.9 + t * 0.72)
    );
    q += w1 * (0.16 + 0.24 * warpAmt + 0.12 * bass);

    vec2 w2 = vec2(
        sin(q.x * 3.8 - q.y * 2.4 + t * 0.9),
        cos(q.y * 3.5 + q.x * 2.7 - t * 0.8)
    );
    vec2 qFine = q * 1.85 + w2 * (0.09 + 0.15 * warpAmt);

    vec3 vPrimary = crystalVoronoi(q, t * 0.55);
    vec3 vDetail  = crystalVoronoi(qFine, -t * 0.72);

    // Combine primary stained-glass facets with secondary crystal micro-facets
    float height = vPrimary.x * 0.72 + vDetail.x * 0.28;
    float bevel = smoothstep(0.0, 0.14, vPrimary.x) * (0.65 + 0.35 * smoothstep(0.0, 0.12, vDetail.x));
    float leadLine = 1.0 - smoothstep(0.015, 0.065, vPrimary.x);
    float facetId = fract(vPrimary.y * 0.75 + vDetail.y * 0.25);

    return vec4(height, bevel, leadLine, facetId);
}

void main() {
    float t = chroma_Time.x;
    float aspect = max(chroma_Time.w, 0.5);

    // Controls: segments, rotation_speed, warp_amount, invert, tint, focus(xy)
    float segs = max(4.0, floor(4.0 + clamp(chroma_Ctrl0.x, 0.0, 1.0) * 12.0));
    float rotSpeed = mix(0.12, 0.85, clamp(chroma_Ctrl0.y, 0.0, 1.0));
    float warpAmt = clamp(chroma_Ctrl0.z, 0.0, 1.0);
    float invertMode = step(0.55, chroma_Ctrl0.w);
    float tintShift = chroma_Ctrl1.x;
    vec2 focusOffset = (vec2(chroma_Ctrl1.y, chroma_Ctrl1.z) - 0.5) * 0.28;

    // Audio features
    float bass = clamp(chroma_AudioFFT[0].x * 0.55 + chroma_AudioFFT[0].y * 0.35 + chroma_AudioPeak.x * 0.20, 0.0, 1.2);
    float mid  = clamp(chroma_AudioFFT[0].z * 0.45 + chroma_AudioFFT[0].w * 0.35 + chroma_AudioFFT[1].x * 0.20, 0.0, 1.2);
    float high = clamp(chroma_AudioFFT[1].y * 0.35 + chroma_AudioFFT[1].z * 0.35 + chroma_AudioFFT[1].w * 0.30, 0.0, 1.2);
    float rms  = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float beat = clamp(chroma_BPM.z, 0.0, 1.0);

    vec2 p = (vec2(uv.x, 1.0 - uv.y) - 0.5) * vec2(aspect, 1.0) - focusOffset;
    float r = length(p);
    float angle = atan(p.y, p.x);

    // Punchy bass-hit radial zoom breathing
    float zoom = 1.0 / (1.0 + 0.14 * bass + 0.08 * beat);
    vec2 pz = p * zoom;

    float spin = t * rotSpeed + 0.18 * sin(t * 0.42 + bass * 1.2);

    // Chromatic dispersion offsets along radial vector
    vec2 radDir = (r > 1e-4) ? (pz / r) : vec2(1.0, 0.0);
    float dispAmt = (0.008 + 0.014 * r) * (0.7 + 0.6 * bass + 0.4 * high);

    vec4 cR = evaluateCrystal(pz + radDir * dispAmt, segs, spin, warpAmt, bass, t);
    vec4 cG = evaluateCrystal(pz,                    segs, spin, warpAmt, bass, t);
    vec4 cB = evaluateCrystal(pz - radDir * dispAmt, segs, spin, warpAmt, bass, t);

    // Finite-difference normal for crisp specular facet glints
    float eps = 0.0045;
    float hX = evaluateCrystal(pz + vec2(eps, 0.0), segs, spin, warpAmt, bass, t).x;
    float hY = evaluateCrystal(pz + vec2(0.0, eps), segs, spin, warpAmt, bass, t).x;
    vec3 normal = normalize(vec3((cG.x - hX) / eps, (cG.x - hY) / eps, 1.35));

    // Sample 64-band chroma_Spectrum mapped across radial distance & crystal facet ID
    float specU = clamp(fract(r * 0.85 + cG.w * 0.35), 0.02, 0.96);
    float specVal = texture(chroma_Spectrum, vec2(specU, 0.5)).r;
    float specHarmonic = texture(chroma_Spectrum, vec2(clamp(fract(abs(angle) / PI), 0.04, 0.96), 0.5)).r;

    // Base stained-glass jewel coloration with chromatic dispersion on facet bevels
    float palT = cG.w * 0.65 + r * 0.42 - t * 0.06 + mid * 0.15;
    vec3 colR = jewelPalette(palT + 0.045, tintShift);
    vec3 colG = jewelPalette(palT,         tintShift);
    vec3 colB = jewelPalette(palT - 0.045, tintShift);

    vec3 glass = vec3(
        colR.r * (0.28 + 0.72 * cR.y),
        colG.g * (0.28 + 0.72 * cG.y),
        colB.b * (0.28 + 0.72 * cB.y)
    );

    // Stained-glass internal caustic depth & harmonic shimmer
    float caustic = pow(clamp(1.0 - cG.x * 1.4, 0.0, 1.0), 2.2);
    float shimmer = 0.55 + 0.75 * specVal + 0.45 * specHarmonic;
    glass *= (0.48 + 0.68 * caustic) * shimmer;

    // Specular facet glints from two orbiting studio lights
    vec3 viewDir = normalize(vec3(-pz * 0.55, 1.0));
    vec3 light1 = normalize(vec3(cos(t * 0.75), sin(t * 0.62), 0.85));
    vec3 light2 = normalize(vec3(-sin(t * 0.52), cos(t * 0.88), 0.75));
    vec3 half1 = normalize(light1 + viewDir);
    vec3 half2 = normalize(light2 + viewDir);

    float spec1 = pow(max(dot(normal, half1), 0.0), 28.0);
    float spec2 = pow(max(dot(normal, half2), 0.0), 18.0);
    float fresnel = pow(clamp(1.0 - max(dot(normal, viewDir), 0.0), 0.0, 1.0), 3.0);

    vec3 glintCol1 = mix(vec3(0.95, 0.98, 1.0), jewelPalette(palT + 0.25, tintShift), 0.35);
    vec3 glintCol2 = mix(vec3(1.0, 0.86, 0.68), jewelPalette(palT + 0.60, tintShift), 0.45);

    // Prismatic edge dispersion along the beveled crystal seams
    vec3 prismEdge = vec3(cR.z, cG.z, cB.z);
    vec3 edgeGlow = prismEdge * mix(vec3(0.75, 0.88, 1.0), colG * 1.35, 0.55) * (0.42 + 0.75 * specVal + 0.45 * beat);

    // Central crystalline mandala core
    float coreRing = exp(-abs(r - (0.14 + 0.05 * bass)) * 28.0);
    float coreDot  = exp(-r * r * 52.0);
    vec3 coreLight = jewelPalette(t * 0.14 + 0.18, tintShift) * (coreRing * (0.65 + 0.75 * beat) + coreDot * (0.45 + 0.55 * rms));

    // Obsidian cathedral backing so dark stained-glass leads stay crisp
    vec3 obsidian = vec3(0.018, 0.022, 0.042) + 0.025 * jewelPalette(r * 0.3 + t * 0.04, tintShift) * rms;
    vec3 col = obsidian + glass * (1.0 - 0.55 * cG.z);
    col += edgeGlow;
    col += glintCol1 * spec1 * (0.58 + 0.55 * high + 0.35 * beat);
    col += glintCol2 * spec2 * (0.36 + 0.45 * mid);
    col += jewelPalette(palT + 0.42, tintShift) * fresnel * (0.28 + 0.32 * specVal);
    col += coreLight;

    // Optional solarized crystal invert mode
    if (invertMode > 0.5) {
        col = mix(col, vec3(0.95, 0.97, 1.0) - clamp(col, 0.0, 0.92), 0.82);
    }

    // Deep obsidian vignette framing the kaleidoscope jewel
    float vig = smoothstep(1.18, 0.26, r);
    col *= mix(0.18, 1.0, vig);

    // Filmic ACES tonemap -> rich p95 without channel clipping
    col = acesFilm(col * 1.18);
    fragColor = vec4(col, 1.0);
}
