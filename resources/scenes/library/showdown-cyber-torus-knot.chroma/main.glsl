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

float sampleSpec(float x) {
    return texture(chroma_Spectrum, vec2(clamp(x, 0.0, 1.0), 0.5)).r;
}

// Seamless (3,5) torus knot SDF returning vec3(distance, parametricU, localTubeAngle)
vec3 mapTorusKnot35(vec3 p, float ts, float ribTwist, float bass, float mid) {
    vec3 q = p;
    q.xz = rot2(q.xz, ts * 0.52);
    q.xy = rot2(q.xy, ts * 0.34);

    float majorR = 1.42;
    float minorR = 0.56 + 0.09 * bass;
    float tubeR = 0.215 + 0.032 * mid;

    float a = atan(q.z, q.x + 0.00001);
    vec2 cp = vec2(length(q.xz) - majorR, q.y);

    float dMin = 100.0;
    float bestU = 0.0;
    float bestAng = 0.0;
    for (int k = 0; k < 3; k++) {
        float fk = float(k);
        float fullAng = a + TAU * fk;
        float branchAngle = fullAng * (5.0 / 3.0) + ts * 0.85;
        vec2 lp = rot2(cp, branchAngle);
        vec2 offset = lp - vec2(minorR, 0.0);
        float localAng = atan(offset.y, offset.x + 0.00001);
        // Sharp chamfered metallic bevel ribs along the helical tube
        float ribWave = sin(localAng * 6.0 + a * 9.0 - ts * 3.8);
        float bevel = 0.03 * ribTwist * (ribWave * 0.72 + 0.28 * sin(localAng * 12.0 + a * 18.0 - ts * 7.6)) * (0.75 + 0.85 * mid);
        float dBranch = length(offset) - (tubeR + bevel);
        if (dBranch < dMin) {
            dMin = dBranch;
            bestU = fract(fullAng / (TAU * 3.0));
            bestAng = localAng;
        }
    }
    return vec3(dMin * 0.72, bestU, bestAng);
}

vec3 calcKnotNormal(vec3 p, float ts, float ribTwist, float bass, float mid) {
    float e = 0.0020;
    vec2 h = vec2(1.0, -1.0);
    return normalize(
        h.xyy * mapTorusKnot35(p + h.xyy * e, ts, ribTwist, bass, mid).x +
        h.yyx * mapTorusKnot35(p + h.yyx * e, ts, ribTwist, bass, mid).x +
        h.yxy * mapTorusKnot35(p + h.yxy * e, ts, ribTwist, bass, mid).x +
        h.xxx * mapTorusKnot35(p + h.xxx * e, ts, ribTwist, bass, mid).x
    );
}

vec3 thinFilmIridescence(float phase, float hueShift) {
    vec3 c = 0.5 + 0.5 * cos(TAU * (phase + hueShift + vec3(0.0, 0.33, 0.67)));
    return pow(max(c, vec3(0.0)), vec3(1.12));
}

// Sleek dark obsidian cyber-cathedral environment with crisp architectural light strips
vec3 studioEnv(vec3 rd, float ts, float hueShift, float high, float beatPulse) {
    float up = clamp(rd.y * 0.5 + 0.5, 0.0, 1.0);
    vec3 bg = mix(vec3(0.004, 0.004, 0.012), vec3(0.014, 0.018, 0.042), up);

    // Crisp angled architectural neon light bars (sharp reflections on chrome bevels!)
    float az = atan(rd.z, rd.x);
    float pillar = pow(max(0.5 + 0.5 * cos(az * 6.0 + ts * 0.35), 0.0001), 24.0) * smoothstep(-0.05, 0.75, rd.y);
    float stripA = exp(-pow((rd.y - 0.58) * 18.0, 2.0)) * smoothstep(0.15, 0.75, cos(rd.x * 3.8 + ts * 0.55));
    float stripB = exp(-pow((rd.y - 0.16) * 26.0, 2.0)) * smoothstep(0.25, 0.85, sin(rd.z * 4.4 - ts * 0.65));

    bg += thinFilmIridescence(0.14 + ts * 0.06, hueShift) * stripA * (2.6 + 1.2 * high + 0.7 * beatPulse);
    bg += thinFilmIridescence(0.62 - ts * 0.05, hueShift) * stripB * (2.1 + 0.8 * high);
    bg += thinFilmIridescence(0.38 + az * 0.12, hueShift) * pillar * (1.25 + 0.65 * beatPulse);
    return bg;
}

vec3 shadeKnot(
    vec3 pos,
    vec3 rd,
    float knotU,
    float localAng,
    float ts,
    float ribTwist,
    float hueShift,
    float bass,
    float mid,
    float high,
    float beatPulse
) {
    vec3 n = calcKnotNormal(pos, ts, ribTwist, bass, mid);
    vec3 viewDir = -rd;
    float ndv = clamp(dot(n, viewDir), 0.0, 1.0);
    float fresnel = pow(clamp(1.0 - ndv, 0.0001, 1.0), 3.2);

    vec3 reflDir = reflect(rd, n);
    vec3 envRefl = studioEnv(reflDir, ts, hueShift, high, beatPulse);

    // Liquid-chrome thin-film interference
    vec3 irid = thinFilmIridescence(fresnel * 1.45 + ndv * 0.5 + pos.y * 0.22 + ts * 0.07, hueShift);

    // Live 64-band chroma_Spectrum neon plasma pulses racing along the knot's parametric UV!
    float pulseCoord = fract(knotU * 3.0 - ts * 0.42);
    float specVal = sampleSpec(0.05 + pulseCoord * 0.90);
    float grooveMask = pow(max(0.5 + 0.5 * sin(localAng * 6.0), 0.0001), 6.0);
    float packet = pow(max(0.5 + 0.5 * sin(knotU * TAU * 6.0 - ts * 6.5), 0.0001), 5.0);
    vec3 plasmaCol = thinFilmIridescence(knotU * 1.5 + 0.35 - ts * 0.12, hueShift);
    vec3 plasmaVein = plasmaCol * grooveMask * (0.28 + 1.85 * specVal + 1.25 * packet * (0.5 + bass));

    // Razor-sharp studio metallic specular bevel highlights
    vec3 l1 = normalize(vec3(0.68, 0.86, 0.52));
    vec3 l2 = normalize(vec3(-0.78, 0.38, -0.52));
    vec3 l3 = normalize(vec3(0.0, -0.75, 0.65));
    float spec1 = pow(max(dot(n, normalize(l1 + viewDir)), 0.0001), 128.0);
    float spec2 = pow(max(dot(n, normalize(l2 + viewDir)), 0.0001), 72.0);
    float spec3 = pow(max(dot(n, normalize(l3 + viewDir)), 0.0001), 48.0);

    // Beat-synced subsurface neon rim bloom
    float rim = pow(clamp(1.0 - ndv, 0.0001, 1.0), 2.1) * (0.55 + 1.15 * bass + 0.85 * beatPulse);
    vec3 rimCol = thinFilmIridescence(0.48 + pos.x * 0.24 - ts * 0.1, hueShift);

    vec3 col = mix(vec3(0.018, 0.022, 0.042), envRefl * (0.72 + 1.05 * irid), 0.32 + 0.68 * fresnel);
    col += plasmaVein * (0.85 + 0.55 * mid);
    col += rimCol * rim * 0.92;
    col += vec3(1.45, 1.38, 1.55) * spec1 * (1.55 + 0.85 * high);
    col += irid * spec2 * (1.25 + 0.85 * mid);
    col += plasmaCol * spec3 * (0.65 + 0.65 * bass);
    return col;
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

    float speed = 0.48 + chroma_Ctrl0.x * 1.35;
    float intensity = 0.84 + chroma_Ctrl0.y * 0.85;
    float ribTwist = 0.4 + chroma_Ctrl0.z * 1.45;
    float invertFlag = chroma_Ctrl0.w;
    float hueShift = chroma_Ctrl1.x - 0.5;

    float rms = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float peak = clamp(chroma_AudioPeak.x, 0.0, 1.0);
    float bass = 0.5 * (chroma_AudioFFT[0] + chroma_AudioFFT[1]);
    float mid = 0.5 * (chroma_AudioFFT[3] + chroma_AudioFFT[4]);
    float high = 0.5 * (chroma_AudioFFT[6] + chroma_AudioFFT[7]);

    float ts = t * speed;
    float floorY = -2.22;

    // Beat-synced dynamic camera orbit & subtle bass-hit zoom punch
    float orbitAng = ts * 0.42 + (chroma_Ctrl1.y - 0.5) * 3.14;
    float camY = 0.52 + 0.34 * sin(ts * 0.32) + (chroma_Ctrl1.z - 0.5) * 1.5;
    float camRad = 5.15 - 0.38 * bass - 0.20 * beatPulse;
    vec3 ro = vec3(sin(orbitAng) * camRad, camY, cos(orbitAng) * camRad);
    vec3 ta = vec3(0.0, -0.22, 0.0);

    vec3 fwd = normalize(ta - ro);
    vec3 right = normalize(cross(fwd, vec3(0.0, 1.0, 0.0)));
    vec3 camUp = cross(right, fwd);
    vec3 rd = normalize(p.x * right + p.y * camUp + 0.88 * fwd);

    // Primary raymarch for torus knot
    float tKnot = 0.0;
    bool hitKnot = false;
    vec2 hitUV = vec2(0.0);
    float neonGlow = 0.0;

    for (int i = 0; i < 56; i++) {
        vec3 pos = ro + rd * tKnot;
        vec3 res = mapTorusKnot35(pos, ts, ribTwist, bass, mid);
        float d = res.x;
        neonGlow += exp(-max(d, 0.0) * 6.2) * 0.025;
        if (d < 0.0022) {
            hitKnot = true;
            hitUV = res.yz;
            break;
        }
        tKnot += max(d, 0.012);
        if (tKnot > 14.5) break;
    }

    // Analytical obsidian mirror floor intersection
    float tFloor = (rd.y < -0.001) ? (floorY - ro.y) / rd.y : 1000.0;
    bool hitFloor = (tFloor > 0.0 && tFloor < 36.0 && (!hitKnot || tFloor < tKnot));

    // Deep moody architectural backdrop (high contrast against luminous knot!)
    vec3 col = studioEnv(rd, ts, hueShift, high, beatPulse) * 0.16;

    if (hitKnot && !hitFloor) {
        vec3 pos = ro + rd * tKnot;
        col = shadeKnot(pos, rd, hitUV.x, hitUV.y, ts, ribTwist, hueShift, bass, mid, high, beatPulse);
    } else if (hitFloor) {
        vec3 fPos = ro + rd * tFloor;
        vec3 fNorm = vec3(0.0, 1.0, 0.0);
        float fFresnel = pow(clamp(1.0 - max(dot(fNorm, -rd), 0.0), 0.0001, 1.0), 3.6);
        float fDist = length(fPos.xz);
        float radFade = exp(-fDist * 0.13);

        // Crisp cybernetic grid + live chroma_Spectrum concentric energy pulse waves
        vec2 grid = abs(fract(fPos.xz * 0.65 - 0.5) - 0.5) / 0.028;
        float line = exp(-min(grid.x, grid.y) * 1.7);
        float ringSpec = sampleSpec(clamp(fDist * 0.12, 0.04, 0.94));
        float shockRing = pow(max(0.5 + 0.5 * sin(fDist * 3.8 - ts * 5.2), 0.0001), 6.0);

        vec3 floorCol = vec3(0.006, 0.007, 0.016);
        vec3 gridTint = thinFilmIridescence(fDist * 0.09 - ts * 0.08, hueShift);
        floorCol += gridTint * line * radFade * (0.28 + 0.62 * mid + 0.55 * ringSpec);
        floorCol += gridTint * shockRing * radFade * (0.14 + 0.45 * bass + 0.35 * beatPulse);

        // 1-bounce reflection raymarch of the floating torus knot
        vec3 rRd = reflect(rd, fNorm);
        vec3 rRo = fPos + fNorm * 0.01;
        float rt = 0.0;
        bool rHit = false;
        vec2 rHitUV = vec2(0.0);
        float rGlow = 0.0;
        for (int j = 0; j < 34; j++) {
            vec3 rp = rRo + rRd * rt;
            vec3 rRes = mapTorusKnot35(rp, ts, ribTwist, bass, mid);
            float rdDist = rRes.x;
            rGlow += exp(-max(rdDist, 0.0) * 5.0) * 0.022;
            if (rdDist < 0.005) {
                rHit = true;
                rHitUV = rRes.yz;
                break;
            }
            rt += max(rdDist, 0.02);
            if (rt > 14.0) break;
        }

        vec3 reflCol = studioEnv(rRd, ts, hueShift, high, beatPulse) * 0.25;
        if (rHit) {
            reflCol = shadeKnot(rRo + rRd * rt, rRd, rHitUV.x, rHitUV.y, ts, ribTwist, hueShift, bass, mid, high, beatPulse);
        } else {
            reflCol += thinFilmIridescence(0.35 + ts * 0.07, hueShift) * rGlow * 0.72;
        }

        float underShadow = 1.0 - 0.62 * exp(-fDist * 0.55);
        col = mix(floorCol * underShadow, reflCol, clamp(0.28 + 0.66 * fFresnel, 0.0, 0.92) * radFade);
    }

    // Punchy beat-synced subsurface neon halo around knot
    vec3 haloCol = thinFilmIridescence(0.55 + length(p) * 0.38 - ts * 0.09, hueShift);
    col += haloCol * neonGlow * (0.42 + 0.85 * bass + 0.62 * peak + 0.45 * beatPulse);

    col *= intensity * (0.94 + 0.26 * rms);
    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(0.4545));
    col = mix(col, vec3(1.0) - col, step(0.5, invertFlag));

    fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
