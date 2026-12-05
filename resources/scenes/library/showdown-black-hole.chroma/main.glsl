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
    vec4 chroma_Ctrl0;       // .x=spin, .y=lensing, .z=temperature, .w=intensity
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

layout(set = 1, binding = 3) uniform texture2D _chroma_spectrum_tex;
layout(set = 1, binding = 4) uniform sampler _chroma_spectrum_samp;
#define chroma_Spectrum sampler2D(_chroma_spectrum_tex, _chroma_spectrum_samp)

const float PI = 3.14159265;
const float TAU = 6.28318530;

vec2 rot2(vec2 v, float a) {
    float c = cos(a);
    float s = sin(a);
    return vec2(v.x * c - v.y * s, v.x * s + v.y * c);
}

float hash21(vec2 p) {
    p = fract(p * vec2(127.1, 311.7));
    p += dot(p, p + 34.345);
    return fract(p.x * p.y);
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
    mat2 m = mat2(0.8, 0.6, -0.6, 0.8);
    for (int i = 0; i < 4; i++) {
        v += a * vnoise(p);
        p = m * p * 2.03 + vec2(1.7, 9.2);
        a *= 0.5;
    }
    return v;
}

float sampleSpec(float x) {
    return texture(chroma_Spectrum, vec2(clamp(x, 0.0, 1.0), 0.5)).r;
}

vec3 acesToneMap(vec3 x) {
    vec3 a = x * (2.51 * x + 0.03);
    vec3 b = x * (2.43 * x + 0.59) + 0.14;
    return clamp(a / max(b, vec3(0.0001)), 0.0, 1.0);
}

// Evaluate turbulent relativistic accretion plasma at disk polar coords (radius, angle)
vec3 evalPlasma(
    float rad,
    float ang,
    float ts,
    float spinDir,
    float temp,
    float doppler,
    float bass,
    float mid,
    float high,
    float beatPulse
) {
    // Keplerian differential orbital shear: inner plasma whips around much faster
    float kepler = spinDir * ts * (2.6 / max(pow(rad, 0.85), 0.35));
    float aRot = ang - kepler;

    // Logarithmic spiral coordinates for filament turbulence
    float logR = log(max(rad, 0.12));
    vec2 sp1 = vec2(logR * 4.2 - aRot * 1.15, aRot * 2.0 + ts * 0.65);
    vec2 sp2 = vec2(logR * 7.5 + aRot * 0.85, aRot * 3.0 - ts * 1.1);
    float n1 = fbm(sp1);
    float n2 = fbm(sp2 + vec2(n1 * 1.4, -n1 * 0.9));

    // Live 64-band chroma_Spectrum concentric plasma rings
    float specU = clamp((rad - 0.36) * 0.62, 0.02, 0.96);
    float specVal = sampleSpec(specU);
    float specRing = 0.45 + 0.85 * specVal;

    // Bright orbiting plasma hot-spots & magnetic shock arcs (crisp dark lanes between filaments)
    float spiralWave = 0.5 + 0.5 * sin(logR * 16.0 - aRot * 3.0 + n1 * 4.6);
    float hotClump = pow(max(0.5 + 0.5 * cos(aRot * 2.0 - ts * 2.8 * spinDir + rad * 5.0), 0.0001), 4.5);
    float turb = pow(clamp(n1 * 0.55 + n2 * 0.45, 0.0, 1.0), 1.35);
    float filament = mix(0.10, 1.18, turb) * (0.45 + 0.68 * spiralWave);
    filament += hotClump * (0.34 + 0.55 * bass + 0.28 * beatPulse) * exp(-abs(rad - 0.58) * 6.5);

    // Rich Doppler-shifted blackbody + relativistic synchrotron palette (high chromatic purity)
    vec3 deepCrimson = vec3(0.76, 0.042, 0.010);
    vec3 moltenOrange = vec3(1.16, 0.24, 0.014);
    vec3 solarGold = vec3(1.24, 0.62, 0.055);
    vec3 electricCyan = vec3(0.025, 0.78, 1.26);
    vec3 quasarViolet = vec3(0.68, 0.055, 1.22);

    // Warm approaching-to-receding relativistic Doppler gradient
    vec3 warmDisk = mix(deepCrimson, moltenOrange, smoothstep(0.28, 0.82, doppler));
    warmDisk = mix(warmDisk, solarGold, smoothstep(0.78, 1.38, doppler) * (0.48 + 0.52 * n2));
    // Hot inner cyan-violet synchrotron shift driven by temperature & Doppler boost
    vec3 coolShift = mix(electricCyan, quasarViolet, clamp(0.32 + 0.68 * (0.5 + 0.5 * sin(aRot + ts * 0.8)) * (0.55 + 0.45 * (1.0 - temp)), 0.0, 1.0));
    float blueShift = clamp((doppler - 0.78) * 1.15 + temp * 0.46 + high * 0.22, 0.0, 1.0);
    vec3 col = mix(warmDisk, coolShift, blueShift * (0.46 + 0.44 * temp));

    // Incandescent inner ISCO edge (stays colorful amber/cyan instead of blowing to white)
    float innerHeat = exp(-max(rad - 0.36, 0.0) * 9.5);
    col = mix(col, mix(vec3(1.15, 0.46, 0.05), vec3(0.10, 0.90, 1.25), temp), innerHeat * 0.34);

    return col * filament * specRing * pow(doppler, 0.85) * (0.52 + 0.36 * bass + 0.22 * mid);
}

void main() {
    float aspect = chroma_Time.w > 0.01 ? chroma_Time.w : (chroma_Resolution.x / max(chroma_Resolution.y, 1.0));
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.0;

    float t = chroma_Time.x;
    float bpm = chroma_BPM.x > 1.0 ? chroma_BPM.x : 120.0;
    float beatPulse = pow(max(0.5 + 0.5 * sin(t * (bpm / 60.0) * TAU), 0.0001), 4.0);

    float spinCtrl = chroma_Ctrl0.x;
    float spinDir = (spinCtrl >= 0.0) ? 1.0 : -1.0;
    float spinRate = 0.75 + abs(spinCtrl) * 1.35;
    float lens = mix(0.35, 0.95, clamp(chroma_Ctrl0.y, 0.0, 1.0));
    float temp = clamp(chroma_Ctrl0.z, 0.0, 1.0);
    float intensity = mix(0.55, 1.15, clamp(chroma_Ctrl0.w, 0.0, 1.0));

    float rms = clamp(chroma_AudioRMS.x, 0.0, 1.0);
    float peak = clamp(chroma_AudioPeak.x, 0.0, 1.0);
    float bass = 0.5 * (chroma_AudioFFT[0] + chroma_AudioFFT[1]);
    float mid = 0.5 * (chroma_AudioFFT[3] + chroma_AudioFFT[4]);
    float high = 0.5 * (chroma_AudioFFT[6] + chroma_AudioFFT[7]);

    float ts = t * spinRate;

    // Dynamic orbital camera precession, roll, and bass-hit zoom pulse
    float camRoll = 0.24 * sin(ts * 0.42) + 0.08 * cos(ts * 0.73);
    float camZoom = 1.0 - 0.09 * bass - 0.05 * beatPulse + 0.06 * sin(ts * 0.55);
    vec2 camShift = vec2(0.11 * sin(ts * 0.36), 0.07 * cos(ts * 0.48));
    vec2 q = rot2((p - camShift) * camZoom, camRoll);

    // Varying disk inclination for dramatic 3D perspective motion
    float tilt = 2.65 + 0.75 * sin(ts * 0.52);

    float r = length(q);
    float horizon = 0.33 + 0.035 * bass + 0.015 * beatPulse;

    // Relativistic gravitational light deflection (Einstein ring warp)
    float einsteinR = horizon * (1.18 + 0.22 * lens);
    float deflect = (einsteinR * einsteinR) / max(r * r, 0.025);
    vec2 wp = q * (1.0 - clamp(deflect * 0.36, 0.0, 0.78));

    // Orbiting warped deep-space nebula & gravitationally lensed starfield
    vec2 skyUv = rot2(wp, ts * 0.16 * spinDir) + vec2(ts * 0.055 * spinDir, sin(ts * 0.22) * 0.08);
    float nebA = fbm(skyUv * 2.1 + vec2(ts * 0.08, -ts * 0.05));
    float nebB = fbm(skyUv * 3.8 - vec2(ts * 0.11, ts * 0.07));
    vec3 col = vec3(0.004, 0.005, 0.016);
    col += mix(vec3(0.04, 0.09, 0.24), vec3(0.24, 0.05, 0.32), nebB) * pow(nebA, 2.2) * (0.65 + 0.55 * mid);

    // Dual-layer orbiting starfield with Einstein-ring tangential stretching
    for (int layer = 0; layer < 2; layer++) {
        float fl = float(layer);
        float scale = mix(24.0, 42.0, fl);
        vec2 sUv = rot2(wp, ts * (0.14 + 0.09 * fl) * spinDir + fl * 1.2) * scale + vec2(ts * 0.45 * (1.0 + fl), fl * 7.3);
        vec2 sCell = floor(sUv);
        vec2 sLoc = fract(sUv) - 0.5;
        float sh = hash21(sCell + fl * 31.7);
        if (sh > 0.915) {
            vec2 sOff = (vec2(hash21(sCell + 13.7), hash21(sCell + 29.3)) - 0.5) * 0.62;
            float dStar = length(sLoc - sOff);
            float twinkle = 0.65 + 0.35 * sin(t * 5.0 + sh * 62.8);
            float starGlow = exp(-dStar * dStar * (210.0 - 50.0 * fl)) * twinkle;
            vec3 starCol = mix(vec3(0.65, 0.85, 1.35), vec3(1.35, 0.88, 0.55), fract(sh * 19.3));
            // Einstein ring magnification boost near the horizon
            float mag = 1.0 + 1.8 * exp(-abs(r - einsteinR * 1.08) * 9.0);
            col += starCol * starGlow * mag * (0.85 + 0.5 * high);
        }
    }

    // Doppler beaming factor (approaching side on left is brighter & bluer)
    float doppler = clamp(0.88 - 0.52 * spinDir * (q.x / max(r, 0.14)), 0.28, 1.55);

    // 1. Primary equatorial accretion disk (tighter radial decay so filaments stay crisp)
    vec2 dp = vec2(wp.x, wp.y * tilt);
    float dr = length(dp);
    float dAng = atan(dp.y, dp.x);
    float diskProfile = smoothstep(horizon * 0.95, horizon * 1.22, dr) * exp(-max(dr - 0.48, 0.0) * 3.1);
    // Vertical thickness modulation
    float diskThick = exp(-abs(wp.y) * (3.6 + 1.5 * abs(wp.x)));
    vec3 diskCol = evalPlasma(dr, dAng, ts, spinDir, temp, doppler, bass, mid, high, beatPulse);
    col += diskCol * diskProfile * (0.48 + 0.42 * diskThick);

    // 2. Gravitationally lensed upper & lower rear-disk Einstein arches
    float archR = length(vec2(q.x * 0.92, q.y));
    float archAng = atan(q.y, q.x);
    float upperArch = exp(-pow((archR - (horizon + 0.12 + 0.04 * lens)) * (9.5 - 1.6 * lens), 2.0));
    // Stronger above and below the shadow, smoothly blending into the equatorial plane
    float polarWeight = pow(abs(sin(archAng)), 1.45);
    float archRadiusSample = horizon * 1.15 + abs(archR - horizon) * 1.65;
    vec3 archCol = evalPlasma(archRadiusSample, archAng * 1.5 + PI * 0.5, ts * 1.15, spinDir, temp, doppler * 0.95, bass, mid, high, beatPulse);
    col += archCol * upperArch * (0.28 + 0.68 * polarWeight) * (0.62 + 0.30 * lens);

    // 3. Secondary outer lensing ripple arc driven by chroma_Spectrum
    float outerRingSpec = sampleSpec(clamp(abs(archAng) / PI, 0.05, 0.95));
    float outerArc = exp(-abs(r - (horizon + 0.34 + 0.08 * outerRingSpec)) * 14.0);
    vec3 arcTint = mix(vec3(0.95, 0.26, 0.03), vec3(0.05, 0.72, 1.18), 0.35 + 0.55 * temp);
    col += arcTint * outerArc * (0.20 + 0.58 * outerRingSpec) * (0.5 + 0.5 * polarWeight) * (0.55 + 0.55 * rms);

    // 4. Relativistic polar corona jets (subtle faint violet-cyan plumes on beats)
    float jetAxis = abs(q.x) / max(abs(q.y) + 0.18, 0.18);
    float jetMask = exp(-jetAxis * jetAxis * 18.0) * smoothstep(horizon * 0.95, horizon * 1.8, abs(q.y)) * exp(-abs(q.y) * 1.85);
    float jetFlow = fbm(vec2(q.x * 6.0, abs(q.y) * 4.5 - ts * 3.2));
    vec3 jetCol = mix(vec3(0.08, 0.58, 1.25), vec3(0.78, 0.10, 1.22), temp);
    col += jetCol * jetMask * jetFlow * (0.18 + 0.45 * peak + 0.32 * beatPulse);

    // 5. Event horizon shadow cutout (pitch-black singularity core)
    float shadowMask = smoothstep(horizon - 0.012, horizon + 0.018, r);
    col *= shadowMask;

    // 6. Razor-sharp bass-reactive relativistic photon ring hugging the horizon
    float pRingAngleWave = 0.75 + 0.25 * sin(archAng * 6.0 - ts * 5.0 * spinDir) + 0.40 * sampleSpec(fract(archAng / TAU + 0.5));
    float photonRing = exp(-abs(r - (horizon + 0.015)) * 78.0);
    float photonHalo = exp(-abs(r - (horizon + 0.038)) * 26.0);
    vec3 ringCol = mix(vec3(1.15, 0.46, 0.05), vec3(0.08, 0.86, 1.28), clamp(temp * 0.65 + (doppler - 0.8) * 0.55, 0.0, 1.0));
    col += ringCol * photonRing * pRingAngleWave * (0.62 + 0.55 * bass + 0.42 * beatPulse);
    col += mix(vec3(0.85, 0.20, 0.02), vec3(0.06, 0.58, 1.05), temp) * photonHalo * (0.24 + 0.28 * rms);

    // Front equatorial disk crossing IN FRONT of the lower hemisphere of the shadow
    float frontCrossing = smoothstep(0.08, -0.14, q.y) * smoothstep(horizon * 1.2, horizon * 0.35, abs(q.x)) * exp(-abs(q.y + 0.06 * sin(ts * 0.52)) * 13.5);
    vec3 frontPlasma = evalPlasma(0.42 + abs(q.x) * 0.8, dAng, ts * 1.1, spinDir, temp, doppler, bass, mid, high, beatPulse);
    col += frontPlasma * frontCrossing * 0.50;

    // Subtle vignette for dramatic framing
    float vig = clamp(1.12 - dot(p * 0.42, p * 0.42), 0.35, 1.0);
    col *= vig * intensity * (0.88 + 0.18 * rms);

    // ACES filmic tonemapping + sRGB gamma
    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(0.4545));

    fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
