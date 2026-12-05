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

float sampleSpec(float x) {
    return texture(chroma_Spectrum, vec2(clamp(x, 0.0, 1.0), 0.5)).r;
}

// Sharp multi-faceted floating crystal prism (octahedron + rotated crown facets)
float sdCrystal(vec3 p, vec3 center, float ts, float bass) {
    vec3 q = p - center;
    q.xz = rot2(q.xz, ts * 0.72);
    q.xy = rot2(q.xy, 0.42 * sin(ts * 0.65) + ts * 0.22);
    q.yz = rot2(q.yz, 0.28 * cos(ts * 0.52));

    float s = 1.15 + 0.11 * bass;
    vec3 qa = abs(q);
    float dOct = (qa.x + qa.y + qa.z - s) * 0.57735027;

    // Secondary beveled jewel facets
    vec3 q2 = q;
    q2.xz = rot2(q2.xz, 0.785398);
    q2.yz = rot2(q2.yz, 0.523599);
    vec3 qa2 = abs(q2);
    float dFac = (qa2.x + qa2.y + qa2.z - s * 1.11) * 0.57735027;

    // Crisp waist girdle cut
    float dBox = max(max(qa.x, qa.z) - s * 0.78, qa.y - s * 0.92);

    return max(max(dOct, dFac), dBox);
}

vec3 calcCrystalNormal(vec3 p, vec3 center, float ts, float bass) {
    float e = 0.0016;
    vec2 h = vec2(1.0, -1.0);
    return normalize(
        h.xyy * sdCrystal(p + h.xyy * e, center, ts, bass) +
        h.yyx * sdCrystal(p + h.yyx * e, center, ts, bass) +
        h.yxy * sdCrystal(p + h.yxy * e, center, ts, bass) +
        h.xxx * sdCrystal(p + h.xxx * e, center, ts, bass)
    );
}

// Vibrant spectral wavelength RGB color for w in [0..1] (Red -> Orange -> Gold -> Cyan -> Blue -> Violet)
vec3 spectralColor(float w, float hueShift) {
    float x = clamp(w, 0.0, 1.0);
    vec3 col = 0.5 + 0.5 * cos(TAU * (x * 0.84 + hueShift + vec3(0.0, 0.33, 0.67)));
    return pow(max(col, vec3(0.0)), vec3(1.15));
}

// Analytical closest distance between camera ray (ro, rd, t in [0..maxT]) and a light ray (lo, ld, s in [0..maxS])
// Returns vec2(minDist, lightParamS) — zero marching-step aliasing!
vec2 closestRayToSegment(vec3 ro, vec3 rd, float maxT, vec3 lo, vec3 ld, float maxS) {
    vec3 w0 = ro - lo;
    float b = dot(rd, ld);
    float d = dot(rd, w0);
    float e = dot(ld, w0);
    float denom = max(1.0 - b * b, 0.0005);
    float tCam = clamp((b * e - d) / denom, 0.0, maxT);
    float sLight = clamp((e - b * d) / denom, 0.0, maxS);
    // Re-project tCam for clamped sLight
    tCam = clamp(dot(lo + ld * sLight - ro, rd), 0.0, maxT);
    vec3 diff = (ro + rd * tCam) - (lo + ld * sLight);
    return vec2(length(diff), sLight);
}

vec3 shadeCrystal(vec3 pos, vec3 rd, vec3 n, float ts, float disp, float hueShift, float bass, float mid, float high, float beatPulse) {
    vec3 viewDir = -rd;
    float ndv = clamp(dot(n, viewDir), 0.0, 1.0);
    float fresnel = pow(clamp(1.0 - ndv, 0.0001, 1.0), 2.9);

    // Chromatic RGB internal refraction vectors (different IOR per wavelength)
    vec3 refrR = refract(rd, n, 1.0 / (1.42 + 0.08 * disp));
    vec3 refrG = refract(rd, n, 1.0 / (1.52 + 0.12 * disp));
    vec3 refrB = refract(rd, n, 1.0 / (1.65 + 0.18 * disp));

    float specMid = sampleSpec(0.35 + 0.25 * sin(ts * 0.7));
    float bandR = pow(max(0.5 + 0.5 * sin(dot(refrR, vec3(8.5, 6.0, 7.0)) + ts * 1.8), 0.0001), 2.8);
    float bandG = pow(max(0.5 + 0.5 * sin(dot(refrG, vec3(8.5, 6.0, 7.0)) + ts * 1.8 + 0.55), 0.0001), 2.8);
    float bandB = pow(max(0.5 + 0.5 * sin(dot(refrB, vec3(8.5, 6.0, 7.0)) + ts * 1.8 + 1.1), 0.0001), 2.8);
    vec3 internalDisp = vec3(bandR, bandG, bandB) * (0.95 + 0.85 * mid + 0.65 * specMid);

    // Crisp jewel-facet specular highlights
    vec3 l1 = normalize(vec3(-0.78, 0.68, 0.45));
    vec3 l2 = normalize(vec3(0.72, 0.48, -0.52));
    float spec1 = pow(max(dot(n, normalize(l1 + viewDir)), 0.0001), 110.0);
    float spec2 = pow(max(dot(n, normalize(l2 + viewDir)), 0.0001), 64.0);

    vec3 edgeSpec = spectralColor(fresnel * 0.85 + pos.x * 0.22 + ts * 0.08, hueShift);
    vec3 col = vec3(0.02, 0.03, 0.06) + internalDisp * 0.95;
    col += edgeSpec * fresnel * (1.55 + 0.95 * bass + 0.55 * beatPulse);
    col += vec3(1.35, 1.38, 1.5) * spec1 * (1.45 + 0.75 * high);
    col += edgeSpec * spec2 * (1.05 + 0.6 * mid);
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

    float speed = 0.5 + chroma_Ctrl0.x * 1.4;
    float intensity = 0.82 + chroma_Ctrl0.y * 0.85;
    float disp = 0.45 + chroma_Ctrl0.z * 1.15;
    float invertFlag = chroma_Ctrl0.w;
    float hueShift = chroma_Ctrl1.x - 0.5;

    float rms = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float peak = clamp(chroma_AudioPeak.x, 0.0, 1.0);
    float bass = 0.5 * (chroma_AudioFFT[0] + chroma_AudioFFT[1]);
    float mid = 0.5 * (chroma_AudioFFT[3] + chroma_AudioFFT[4]);
    float high = 0.5 * (chroma_AudioFFT[6] + chroma_AudioFFT[7]);

    float ts = t * speed;
    float floorY = -1.26;

    // Dynamic orbiting camera framing the crystal, reflection, and sweeping spectral fan
    float camA = 0.52 * sin(ts * 0.48) + (chroma_Ctrl1.y - 0.5) * 2.2;
    float camY = 0.88 + 0.24 * sin(ts * 0.36) + (chroma_Ctrl1.z - 0.5) * 1.1;
    float camDist = 4.95 - 0.35 * bass - 0.18 * beatPulse;
    vec3 ro = vec3(sin(camA) * camDist, camY, cos(camA) * camDist);
    vec3 ta = vec3(0.32 + 0.15 * sin(ts * 0.4), -0.26, 0.0);

    vec3 fwd = normalize(ta - ro);
    vec3 right = normalize(cross(fwd, vec3(0.0, 1.0, 0.0)));
    vec3 camUp = cross(right, fwd);
    vec3 rd = normalize(p.x * right + p.y * camUp + 0.90 * fwd);

    // Floating prism center & dynamically sweeping incoming white-cyan laser
    vec3 prismPos = vec3(0.0, 0.18 + 0.16 * sin(ts * 1.35), 0.0);
    float sweepY = 0.45 + 0.65 * sin(ts * 0.95) + 0.25 * bass;
    float sweepZ = -0.35 + 0.65 * cos(ts * 0.62);
    vec3 laserSrc = vec3(-5.6, sweepY + 0.55, sweepZ);
    vec3 laserDir = normalize(prismPos - laserSrc);
    float laserLen = length(prismPos - laserSrc);

    // Raymarch crystal
    float tCrystal = 0.0;
    bool hitCrystal = false;
    float crystalGlow = 0.0;

    for (int i = 0; i < 52; i++) {
        vec3 pos = ro + rd * tCrystal;
        float d = sdCrystal(pos, prismPos, ts, bass);
        crystalGlow += exp(-max(d, 0.0) * 7.5) * 0.024;
        if (d < 0.0018) {
            hitCrystal = true;
            break;
        }
        tCrystal += max(d, 0.01);
        if (tCrystal > 14.0) break;
    }

    // Analytical obsidian mirror plane intersection
    float tFloor = (rd.y < -0.001) ? (floorY - ro.y) / rd.y : 1000.0;
    bool hitFloor = (tFloor > 0.0 && tFloor < 34.0 && (!hitCrystal || tFloor < tCrystal));
    float maxVolT = hitCrystal ? tCrystal : (hitFloor ? tFloor : 12.0);

    // Analytical volumetric incoming laser beam (silky smooth, zero step aliasing!)
    vec3 volBeams = vec3(0.0);
    vec2 inHit = closestRayToSegment(ro, rd, maxVolT, laserSrc, laserDir, laserLen);
    float inCore = exp(-inHit.x * inHit.x * 680.0);
    float inHalo = exp(-inHit.x * 13.0) * 0.36;
    float inPulse = 0.8 + 0.35 * sin(inHit.y * 6.0 - ts * 14.0);
    volBeams += vec3(0.95, 1.15, 1.45) * (inCore * 2.2 + inHalo) * inPulse * (0.75 + 0.65 * peak + 0.35 * rms);

    // 10-band analytical volumetric spectral dispersion fan driven live by 64-band chroma_Spectrum
    float fanSweep = 0.34 * sin(ts * 0.88);
    float fanPitch = 0.16 * cos(ts * 0.68);
    for (int b = 0; b < 10; b++) {
        float fb = float(b) / 9.0;
        float specBand = sampleSpec(0.06 + fb * 0.86);
        float spreadY = -0.18 + fanPitch - (0.28 + 0.34 * disp) * (fb - 0.18);
        float spreadZ = (fb - 0.5) * (0.95 + 0.68 * disp) + fanSweep + 0.18 * sin(ts * 1.4 + fb * 4.5);
        vec3 exitDir = normalize(vec3(1.0, spreadY, spreadZ));

        vec2 exHit = closestRayToSegment(ro, rd, maxVolT, prismPos, exitDir, 9.5);
        float beamLenFade = exp(-exHit.y * 0.16);
        float beamCore = exp(-exHit.x * exHit.x * (240.0 - 95.0 * specBand));
        float beamHalo = exp(-exHit.x * 7.5) * 0.28;
        float energyWave = 0.72 + 0.45 * sin(exHit.y * 4.2 - ts * 10.0 + fb * 5.0);
        vec3 sCol = spectralColor(fb, hueShift);
        volBeams += sCol * (beamCore * 1.15 + beamHalo) * beamLenFade * energyWave * (0.48 + 1.15 * specBand + 0.35 * beatPulse);
    }

    // Deep studio backdrop with subtle sweeping prismatic horizon aura
    vec3 col = vec3(0.005, 0.006, 0.015);
    float bgHoriz = exp(-abs(rd.y + 0.05) * 6.5);
    col += spectralColor(0.5 + 0.35 * rd.x + ts * 0.07, hueShift) * bgHoriz * (0.04 + 0.06 * rms);

    if (hitCrystal && !hitFloor) {
        vec3 pos = ro + rd * tCrystal;
        vec3 n = calcCrystalNormal(pos, prismPos, ts, bass);
        col = shadeCrystal(pos, rd, n, ts, disp, hueShift, bass, mid, high, beatPulse);
    } else if (hitFloor) {
        vec3 fPos = ro + rd * tFloor;
        vec3 fNorm = vec3(0.0, 1.0, 0.0);
        float fFresnel = pow(clamp(1.0 - max(dot(fNorm, -rd), 0.0), 0.0001, 1.0), 3.4);
        float radDist = length(fPos.xz);
        float radFade = exp(-radDist * 0.13);

        vec3 floorCol = vec3(0.006, 0.008, 0.016);

        // Beat-synced concentric optical interference ripples on the mirror plane
        float rippleRing = pow(max(0.5 + 0.5 * sin(radDist * 5.5 - ts * 5.2), 0.0001), 6.0);
        float ringSpec = sampleSpec(clamp(radDist * 0.14, 0.04, 0.92));
        floorCol += spectralColor(radDist * 0.12 - ts * 0.1, hueShift) * rippleRing * radFade * (0.08 + 0.35 * ringSpec + 0.22 * beatPulse);

        // 10-band spectral RGB chromatic dispersion caustics projected onto the obsidian mirror
        for (int b = 0; b < 10; b++) {
            float fb = float(b) / 9.0;
            float specBand = sampleSpec(0.06 + fb * 0.86);
            float spreadY = -0.18 + fanPitch - (0.28 + 0.34 * disp) * (fb - 0.18);
            float spreadZ = (fb - 0.5) * (0.95 + 0.68 * disp) + fanSweep + 0.18 * sin(ts * 1.4 + fb * 4.5);
            vec3 exitDir = normalize(vec3(1.0, spreadY, spreadZ));
            if (exitDir.y < -0.02) {
                float hitT = (floorY - prismPos.y) / exitDir.y;
                vec3 hitP = prismPos + exitDir * hitT;
                vec2 delta = fPos.xz - hitP.xz;
                vec2 az = normalize(exitDir.xz + vec2(0.0001));
                float along = dot(delta, az);
                float across = dot(delta, vec2(-az.y, az.x));
                // Shimmering caustic interference ripples along each spectral ray
                float shimmer = 0.72 + 0.38 * sin(along * 6.5 - ts * 7.5 + fb * 6.0);
                float caustic = exp(-across * across * 20.0) * exp(-along * along * 0.85) * shimmer;
                floorCol += spectralColor(fb, hueShift) * caustic * (1.15 + 1.55 * specBand + 0.65 * beatPulse);
            }
        }

        // Planar reflection of the floating crystal on the dark mirror plane
        vec3 rRd = reflect(rd, fNorm);
        vec3 rRo = fPos + fNorm * 0.01;
        float rt = 0.0;
        bool rHit = false;
        for (int j = 0; j < 32; j++) {
            float rdDist = sdCrystal(rRo + rRd * rt, prismPos, ts, bass);
            if (rdDist < 0.004) {
                rHit = true;
                break;
            }
            rt += max(rdDist, 0.018);
            if (rt > 12.0) break;
        }

        vec3 reflCol = vec3(0.008, 0.01, 0.02);
        if (rHit) {
            vec3 rp = rRo + rRd * rt;
            vec3 rn = calcCrystalNormal(rp, prismPos, ts, bass);
            reflCol = shadeCrystal(rp, rRd, rn, ts, disp, hueShift, bass, mid, high, beatPulse);
        }

        col = floorCol + reflCol * clamp(0.28 + 0.66 * fFresnel, 0.0, 0.92) * radFade;
    }

    // Floating refracted optical dust motes sparkling in the dispersion fan
    vec2 mp = p * 10.5 + vec2(-ts * 0.75, sin(ts * 0.5) * 0.4);
    vec2 mCell = floor(mp);
    vec2 mLoc = fract(mp) - 0.5;
    float mh = hash21(mCell);
    if (mh > 0.76) {
        vec2 mOff = (vec2(sin(ts * 1.4 + mh * 14.0), cos(ts * 1.1 + mh * 11.0))) * 0.28;
        float md = length(mLoc - mOff);
        float mote = exp(-md * md * 220.0) * (0.55 + 0.95 * high + 0.45 * peak);
        col += spectralColor(fract(mh * 5.3 + ts * 0.1), hueShift) * mote;
    }

    // Add analytical volumetric laser & spectral fan + crystal halo bloom
    col += volBeams;
    col += spectralColor(0.22 + ts * 0.08, hueShift) * crystalGlow * (0.42 + 0.72 * bass + 0.48 * peak);

    col *= intensity * (0.94 + 0.25 * rms);
    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(0.4545));
    col = mix(col, vec3(1.0) - col, step(0.5, invertFlag));

    fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
