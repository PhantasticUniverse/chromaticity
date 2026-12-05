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
    vec4 chroma_Ctrl0;       // .x..w = controls 0..3 [0..1]
    vec4 chroma_Ctrl1;       // .x..w = controls 4..7 [0..1]
};

layout(set = 1, binding = 3) uniform texture2D _chroma_spectrum_tex;
layout(set = 1, binding = 4) uniform sampler _chroma_spectrum_samp;
#define chroma_Spectrum sampler2D(_chroma_spectrum_tex, _chroma_spectrum_samp)

const float TAU = 6.28318530;

vec2 rot2(vec2 v, float a) {
    float c = cos(a);
    float s = sin(a);
    return vec2(v.x * c - v.y * s, v.x * s + v.y * c);
}

float hash21(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

float smin(float a, float b, float k) {
    float h = clamp(0.5 + 0.5 * (b - a) / max(k, 0.0001), 0.0, 1.0);
    return mix(b, a, h) - k * h * (1.0 - h);
}

float sampleSpec(float x) {
    return texture(chroma_Spectrum, vec2(clamp(x, 0.0, 1.0), 0.5)).r;
}

// Single pulsing alien jellyfish SDF (fluted hollow dome bell + 4 undulating tendrils)
float sdJellyfish(vec3 p, vec3 center, float scale, float phase, float currentAmp, float bass) {
    vec3 q = (p - center) / max(scale, 0.05);
    float swim = sin(phase);
    q.xz *= 1.0 + 0.16 * swim + 0.12 * bass;
    q.y -= 0.18 * cos(phase);

    float ang = atan(q.z, q.x + 0.00001);
    float flute = 0.042 * sin(ang * 12.0 + phase * 0.6);
    float dOuter = length(vec3(q.x, (q.y - 0.1) * 1.25, q.z)) - (0.68 + flute);
    float dInner = length(vec3(q.x, (q.y + 0.12) * 1.15, q.z)) - 0.56;
    float dBell = max(dOuter, -dInner);
    dBell = max(dBell, -q.y - 0.25);

    // Undulating trailing bioluminescent tentacles
    vec3 qt = q;
    qt.x += sin(qt.y * 4.0 + phase * 1.5) * 0.18 * currentAmp * clamp(-qt.y, 0.0, 2.0);
    qt.z += cos(qt.y * 3.4 - phase * 1.2) * 0.18 * currentAmp * clamp(-qt.y, 0.0, 2.0);
    vec2 ta = abs(qt.xz) - vec2(0.18, 0.18);
    float tLen = clamp(-qt.y, 0.0, 1.85);
    float tRad = 0.048 * (1.0 - tLen * 0.44);
    float dTendrils = length(vec3(ta.x, qt.y + tLen, ta.y)) - max(tRad, 0.012);

    return min(dBell, dTendrils) * scale * 0.75;
}

// Returns vec2(distance, matId): 0 = seabed, 1 = biolum coral, 2 = jellyfish
vec2 mapReef(vec3 p, float ts, float currentAmp, float bass) {
    float floorH = -1.72
        + 0.36 * sin(p.x * 0.42 + p.z * 0.25)
        + 0.24 * cos(p.z * 0.55 - p.x * 0.31);
    float dFloor = p.y - floorH;

    // Domain-repeated swaying bioluminescent coral spires
    vec2 cellId = floor((p.xz + 1.7) / 3.4);
    vec2 localXZ = mod(p.xz + 1.7, 3.4) - 1.7;
    float h = hash21(cellId);
    vec2 coralOff = (vec2(h, fract(h * 17.3)) - 0.5) * 1.25;
    vec3 qc = vec3(localXZ.x - coralOff.x, p.y - floorH, localXZ.y - coralOff.y);

    float sway = sin(ts * 1.45 + h * TAU + qc.y * 1.9) * 0.14 * currentAmp * clamp(qc.y, 0.0, 1.6);
    qc.x += sway;
    float stalkH = 0.78 + 0.72 * h;
    float cy = clamp(qc.y, 0.0, stalkH);
    float rad = 0.15 * (1.0 - 0.42 * (cy / max(stalkH, 0.1))) + 0.045 * sin(cy * 14.0 + h * 12.0);
    float dCoral = length(vec3(qc.x, qc.y - cy, qc.z)) - rad;
    float dBulb = length(qc - vec3(0.0, stalkH + 0.06, 0.0)) - (0.21 + 0.05 * bass);
    dCoral = smin(dCoral, dBulb, 0.14);

    // Keep central camera lane comfortably clear so coral never pops into the near plane
    float laneClear = abs(p.x - sin(p.z * 0.2) * 0.68) - 1.28;
    if (laneClear < 0.0) {
        dCoral += 0.95;
    }

    // Two drifting jellyfish floating above the abyssal reef
    vec3 j1Pos = vec3(-0.82 + 0.38 * sin(ts * 0.48), 0.32 + 0.28 * sin(ts * 0.8), p.z - mod(p.z - 2.0, 9.0) + 4.5);
    vec3 j2Pos = vec3(1.02 + 0.34 * cos(ts * 0.42), 0.64 + 0.26 * cos(ts * 0.72), p.z - mod(p.z + 2.5, 9.0) + 4.5);
    float dJelly1 = sdJellyfish(p, j1Pos, 0.68, ts * 2.35, currentAmp, bass);
    float dJelly2 = sdJellyfish(p, j2Pos, 0.54, ts * 2.15 + 2.1, currentAmp, bass);
    float dJelly = min(dJelly1, dJelly2);

    float dTerrain = smin(dFloor, dCoral, 0.22);
    float matId = (dCoral < dFloor + 0.08) ? 1.0 : 0.0;
    float d = dTerrain;
    if (dJelly < d) {
        d = dJelly;
        matId = 2.0;
    }
    return vec2(d, matId);
}

vec3 calcNormal(vec3 p, float ts, float currentAmp, float bass) {
    float e = 0.003;
    vec2 h = vec2(1.0, -1.0);
    return normalize(
        h.xyy * mapReef(p + h.xyy * e, ts, currentAmp, bass).x +
        h.yyx * mapReef(p + h.yyx * e, ts, currentAmp, bass).x +
        h.yxy * mapReef(p + h.yxy * e, ts, currentAmp, bass).x +
        h.xxx * mapReef(p + h.xxx * e, ts, currentAmp, bass).x
    );
}

float causticPattern(vec2 p, float ts) {
    vec2 q = p * 1.45;
    float c1 = sin(q.x * 2.4 + ts * 1.25 + sin(q.y * 2.8 - ts * 0.9));
    float c2 = cos(q.y * 2.6 - ts * 1.05 + cos(q.x * 2.2 + ts * 1.35));
    return pow(clamp(0.5 + 0.5 * c1 * c2, 0.0001, 1.0), 5.0);
}

vec3 rotateHue(vec3 col, float shift) {
    if (abs(shift) < 0.001) return col;
    float a = shift * TAU;
    float cs = cos(a);
    float sn = sin(a);
    vec3 k = vec3(0.57735);
    return max(col * cs + cross(k, col) * sn + k * dot(k, col) * (1.0 - cs), vec3(0.0));
}

vec3 acesToneMap(vec3 x) {
    vec3 a = x * (2.51 * x + 0.03);
    vec3 b = x * (2.43 * x + 0.59) + 0.14;
    return clamp(a / max(b, vec3(0.0001)), 0.0, 1.0);
}

void main() {
    float aspect = chroma_Time.w > 0.01 ? chroma_Time.w : (chroma_Resolution.x / max(chroma_Resolution.y, 1.0));
    vec2 p = vec2((uv.x - 0.5) * aspect, 0.5 - uv.y);

    float t = chroma_Time.x;
    float bpm = chroma_BPM.x > 1.0 ? chroma_BPM.x : 120.0;
    float beatPulse = pow(max(0.5 + 0.5 * sin(t * (bpm / 60.0) * TAU), 0.0001), 4.0);

    float speed = 0.42 + chroma_Ctrl0.x * 1.35;
    float intensity = 0.80 + chroma_Ctrl0.y * 0.85;
    float currentAmp = 0.48 + chroma_Ctrl0.z * 1.25;
    float invertFlag = chroma_Ctrl0.w;
    float hueShift = (chroma_Ctrl1.x - 0.5) * 0.42;

    float rms = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float peak = clamp(chroma_AudioPeak.x, 0.0, 1.0);
    float bass = 0.5 * (chroma_AudioFFT[0] + chroma_AudioFFT[1]);
    float mid = 0.5 * (chroma_AudioFFT[3] + chroma_AudioFFT[4]);
    float high = 0.5 * (chroma_AudioFFT[6] + chroma_AudioFFT[7]);

    float ts = t * speed;
    float zCam = ts * 1.45;
    vec3 ro = vec3(sin(zCam * 0.2) * 0.68, 0.06 + 0.16 * sin(ts * 0.55), zCam);
    vec3 ta = vec3(
        sin((zCam + 3.6) * 0.2) * 0.68 + (chroma_Ctrl1.y - 0.5) * 1.5,
        -0.06 + (chroma_Ctrl1.z - 0.5) * 1.2,
        zCam + 3.6
    );

    vec3 fwd = normalize(ta - ro);
    vec3 right = normalize(cross(fwd, vec3(0.0, 1.0, 0.0)));
    vec3 camUp = cross(right, fwd);
    vec3 rd = normalize(p.x * right + p.y * camUp + 0.86 * fwd);

    // Deep midnight-abyssal ocean gradient so electric bioluminescence pops dramatically
    float upGrad = clamp(rd.y * 0.5 + 0.5, 0.0, 1.0);
    vec3 waterCol = mix(vec3(0.002, 0.006, 0.018), vec3(0.008, 0.048, 0.095), pow(max(upGrad, 0.0001), 2.2));

    float rayT = 0.06;
    float maxT = 19.5;
    bool hit = false;
    float hitMat = 0.0;
    vec3 volumeGlow = vec3(0.0);

    for (int i = 0; i < 58; i++) {
        vec3 pos = ro + rd * rayT;
        vec2 res = mapReef(pos, ts, currentAmp, bass);
        float d = res.x;

        // Sharp, theatrical angled underwater caustic god-ray shafts (deep dark gaps!)
        float shaft = causticPattern(pos.xz * 0.34 + vec2(pos.y * 0.32, -pos.y * 0.12), ts * 0.78);
        float shaftSharp = pow(shaft, 1.6);
        float heightFade = smoothstep(-1.9, 2.0, pos.y);
        float atten = exp(-rayT * 0.16);
        volumeGlow += vec3(0.04, 0.68, 0.92) * shaftSharp * heightFade * atten * (0.022 + 0.024 * mid);

        // Electric cyan-magenta bioluminescent jellyfish scatter halo
        if (res.y > 1.5) {
            float jPulse = 0.5 + 0.5 * sin(pos.z * 0.5 - ts * 1.8);
            vec3 jHalo = mix(vec3(0.05, 1.05, 1.35), vec3(1.25, 0.12, 1.05), jPulse);
            volumeGlow += jHalo * exp(-max(d, 0.0) * 5.8) * atten * (0.032 + 0.042 * bass + 0.024 * beatPulse);
        }

        if (d < 0.0025 * (1.0 + rayT * 0.12)) {
            hit = true;
            hitMat = res.y;
            break;
        }
        rayT += max(d * 0.85, 0.016);
        if (rayT > maxT) break;
    }

    vec3 col = waterCol;

    if (hit) {
        vec3 pos = ro + rd * rayT;
        vec3 n = calcNormal(pos, ts, currentAmp, bass);
        vec3 viewDir = -rd;
        float ndv = clamp(dot(n, viewDir), 0.0, 1.0);
        float fresnel = pow(clamp(1.0 - ndv, 0.0001, 1.0), 2.6);

        vec3 sunDir = normalize(vec3(0.25, 0.92, 0.28));
        float diff = max(dot(n, sunDir), 0.0);
        float caust = causticPattern(pos.xz * 0.78, ts) * max(n.y, 0.0);

        vec3 lit = vec3(0.0);
        if (hitMat > 1.5) {
            // Electric translucent jellyfish: cyan/magenta/lime subsurface waves + pulsing bell veins
            float specBand = sampleSpec(clamp(fract(pos.y * 0.55 - ts * 0.25), 0.05, 0.95));
            float bellWave = 0.5 + 0.5 * sin(pos.y * 7.5 - ts * 4.2);
            float ribHighlight = pow(max(0.5 + 0.5 * sin(atan(n.z, n.x + 0.0001) * 12.0), 0.0001), 4.0);
            vec3 cCyan = vec3(0.04, 1.15, 1.45);
            vec3 cMagenta = vec3(1.38, 0.14, 1.08);
            vec3 cLime = vec3(0.32, 1.45, 0.42);
            vec3 sssCol = mix(cCyan, cMagenta, bellWave);
            sssCol = mix(sssCol, cLime, ribHighlight * (0.35 + 0.55 * specBand));
            vec3 coreGlow = vec3(1.45, 0.42, 0.92) * pow(max(ndv, 0.0001), 2.5);
            lit = vec3(0.01, 0.03, 0.07)
                + sssCol * (0.28 + 1.55 * fresnel) * (0.85 + 0.95 * bass + 0.55 * beatPulse)
                + coreGlow * (0.45 + 0.85 * mid + 0.5 * specBand);
        } else if (hitMat > 0.5) {
            // Abyssal obsidian coral stalks with vivid electric cyan/magenta/lime polyp crowns
            float tipGlow = smoothstep(-0.92, 0.02, pos.y);
            float veinBand = pow(max(0.5 + 0.5 * sin(pos.y * 15.0 - ts * 3.5), 0.0001), 5.0);
            float cellPhase = fract(sin(dot(floor(pos.xz * 0.3), vec2(12.9898, 78.233))) * 43758.5453);
            float specC = sampleSpec(0.12 + cellPhase * 0.78);

            vec3 coralBase = vec3(0.012, 0.018, 0.048);
            vec3 bioA = vec3(0.04, 1.25, 1.05);
            vec3 bioB = vec3(1.35, 0.16, 0.95);
            vec3 bioC = vec3(0.38, 1.42, 0.25);
            vec3 bioCol = mix(bioA, bioB, smoothstep(0.25, 0.75, cellPhase));
            if (cellPhase > 0.68) {
                bioCol = mix(bioCol, bioC, 0.75);
            }

            lit = coralBase * (0.2 + 0.8 * diff)
                + bioCol * (0.35 * fresnel + 1.25 * tipGlow + 0.65 * veinBand) * (0.75 + 0.95 * mid + 0.85 * specC + 0.45 * beatPulse)
                + vec3(0.08, 0.78, 1.05) * caust * 0.45;
        } else {
            // Deep abyssal seabed with crisp glowing electric-cyan caustic networks
            vec3 sandCol = vec3(0.006, 0.015, 0.036);
            lit = sandCol * (0.25 + 0.75 * diff) + vec3(0.06, 0.92, 1.18) * caust * (0.85 + 0.75 * high + 0.45 * mid);
        }

        float fog = exp(-rayT * 0.145);
        col = mix(waterCol, lit, fog);
    }

    // Two parallax depth layers of tiny sharp sparkling electric bioluminescent plankton
    for (int layer = 0; layer < 2; layer++) {
        float fl = float(layer);
        float scale = mix(13.0, 22.0, fl);
        vec2 sp = p * scale + vec2(sin(ts * (0.42 + 0.18 * fl)), ts * (0.58 + 0.32 * fl));
        vec2 cell = floor(sp);
        vec2 flPos = fract(sp) - 0.5;
        float ph = hash21(cell + fl * 41.3);
        if (ph > 0.76) {
            vec2 drift = vec2(sin(ts * 1.4 + ph * 14.0), cos(ts * 1.1 + ph * 11.0)) * 0.28;
            float dp = length(flPos - drift);
            float twinkle = 0.55 + 0.45 * sin(t * 6.0 + ph * 50.0);
            float speck = exp(-dp * dp * (260.0 + 120.0 * fl)) * twinkle * (0.72 + 1.15 * high + 0.65 * peak);
            vec3 pCol = mix(vec3(0.08, 1.25, 1.18), vec3(1.35, 0.22, 1.12), fract(ph * 7.3));
            if (fract(ph * 13.7) > 0.66) {
                pCol = vec3(0.45, 1.45, 0.35);
            }
            col += pCol * speck;
        }
    }

    col += volumeGlow * (0.95 + 0.45 * rms);
    col = rotateHue(col, hueShift);
    col *= intensity * (0.92 + 0.26 * rms);
    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(0.4545));
    col = mix(col, vec3(1.0) - col, step(0.5, invertFlag));

    fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
