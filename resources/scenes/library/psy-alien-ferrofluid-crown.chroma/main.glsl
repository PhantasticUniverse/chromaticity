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
    vec4 chroma_Ctrl0;       // .x=speed, .y=spikeGain, .z=iridescence, .w=intensity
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

// High-saturation oil-slick thin-film palette in linear HDR space
vec3 oilSlick(float t) {
    vec3 c = 0.5 + 0.5 * cos(TAU * (t + vec3(0.02, 0.33, 0.67)));
    return pow(max(c, vec3(0.0001)), vec3(1.75)) * 1.45;
}

vec3 acesToneMap(vec3 x) {
    vec3 num = x * (2.51 * x + 0.03);
    vec3 den = x * (2.43 * x + 0.59) + 0.14;
    return clamp(num / max(den, vec3(0.0001)), 0.0, 1.0);
}

// Sculptural living Rosensweig ferrofluid crown SDF
float mapFerro(vec3 p, float t, float gain, float bass, float mid, float high, float beat) {
    vec3 q = p;
    q.xz *= rot2(t * 0.92);
    q.yz *= rot2(sin(t * 0.68) * 0.52);
    q.xy *= rot2(cos(t * 0.45) * 0.28);

    float r = length(q);
    vec3 n = q / max(r, 1e-4);

    // Sharpened magnetic Rosensweig spike lattice (3D standing harmonic)
    float s1 = sin(n.x * 8.5 + t * 2.8) * cos(n.y * 8.5 - t * 2.3) * sin(n.z * 8.5 + t * 1.9);
    float primarySpikes = pow(max(0.5 + 0.5 * s1, 0.0), 2.4) * 2.0 - 0.55;

    // Equatorial magnetic crown eruptions
    float az = atan(n.z, n.x);
    float crownWave = pow(abs(sin(az * 5.0 + t * 1.85 + n.y * 2.4)), 2.6);
    float crownBelt = exp(-abs(n.y - 0.12 * sin(t * 1.1)) * 2.8);
    float crown = crownWave * crownBelt;

    // Secondary high-frequency magnetic micro-ripples
    float ripple = sin(n.x * 16.0 - t * 4.2) * cos(n.z * 16.0 + t * 3.6) * (0.025 + high * 0.055);

    float erupt = 0.24 + bass * 0.34 + beat * 0.24;
    float disp = (primarySpikes * erupt + crown * (0.22 + mid * 0.32 + beat * 0.18) + ripple) * gain;
    return r - (0.78 + bass * 0.05 + disp);
}

vec3 calcNormal(vec3 p, float t, float gain, float bass, float mid, float high, float beat) {
    vec2 e = vec2(0.0022, 0.0);
    return normalize(vec3(
        mapFerro(p + e.xyy, t, gain, bass, mid, high, beat) - mapFerro(p - e.xyy, t, gain, bass, mid, high, beat),
        mapFerro(p + e.yxy, t, gain, bass, mid, high, beat) - mapFerro(p - e.yxy, t, gain, bass, mid, high, beat),
        mapFerro(p + e.yyx, t, gain, bass, mid, high, beat) - mapFerro(p - e.yyx, t, gain, bass, mid, high, beat)
    ));
}

// High-contrast dark studio liquid-chrome softbox environment
vec3 ferroChromeEnv(vec3 R, float t, float iridPhase) {
    vec3 d = normalize(R);
    float elev = d.y;
    float az = atan(d.z, d.x);

    vec3 env = vec3(0.005, 0.006, 0.015);
    float ribbon1 = exp(-pow(elev - 0.42 - 0.16 * sin(az * 2.0 + t * 0.85), 2.0) * 44.0);
    float ribbon2 = exp(-pow(elev + 0.24 - 0.15 * cos(az * 2.0 - t * 0.72), 2.0) * 34.0);
    float meridian = pow(max(0.5 + 0.5 * cos(az * 3.0 + t * 1.15 + elev * 2.5), 0.0), 16.0);

    env += vec3(0.96, 0.98, 1.0) * ribbon1 * 2.25;
    env += oilSlick(iridPhase + 0.15 + az * 0.1) * ribbon2 * 1.85;
    env += oilSlick(iridPhase + 0.58 - t * 0.1) * meridian * 1.55;
    return env;
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.0;

    float speedCtrl = chroma_Ctrl0.x;
    float speedDir = speedCtrl < 0.0 ? -1.0 : 1.0;
    float t = chroma_Time.x * (0.55 + abs(speedCtrl) * 1.35) * speedDir;
    float gain = mix(0.4, 1.25, chroma_Ctrl0.y);
    float iridAmt = chroma_Ctrl0.z;
    float intensity = mix(0.55, 1.35, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5;
    float mid = (chroma_AudioFFT[2] + chroma_AudioFFT[3] + chroma_AudioFFT[4]) * 0.333;
    float high = (chroma_AudioFFT[5] + chroma_AudioFFT[6] + chroma_AudioFFT[7]) * 0.333;
    float beat = max(chroma_AudioPeak.x, chroma_BPM.z * 0.85);

    // Subtle dynamic camera orbit & bass zoom breathe
    float camAng = sin(t * 0.34) * 0.24;
    float camDist = 2.68 - bass * 0.18 - beat * 0.08;
    vec3 ro = vec3(sin(camAng) * camDist, 0.12 + 0.08 * sin(t * 0.42), cos(camAng) * camDist);
    vec3 ww = normalize(-ro);
    vec3 uu = normalize(cross(ww, vec3(0.0, 1.0, 0.0)));
    vec3 vv = cross(uu, ww);
    vec3 rd = normalize(uu * p.x + vv * p.y + ww * 1.62);

    // Deep obsidian magnetic chamber
    float rad = length(p);
    float ang = atan(p.y, p.x);
    vec3 col = mix(vec3(0.005, 0.006, 0.018), vec3(0.001, 0.0015, 0.004), smoothstep(0.0, 1.65, rad));

    // Subtle FFT spectrum magnetic corona & flux rings around the ferrofluid crown
    float specBin = sampleFFT(abs(ang) / 3.14159265);
    float coronaRadius = 0.68 + specBin * 0.34 + bass * 0.14;
    float coronaRing = exp(-abs(rad - coronaRadius) * 10.5) * (0.28 + specBin * 0.85 + beat * 0.45);
    float fluxArcs = pow(max(0.5 + 0.5 * sin(ang * 12.0 - t * 2.4 + rad * 5.0), 0.0), 6.0)
                   * exp(-abs(rad - 0.88) * 3.8);
    col += oilSlick(ang / TAU + t * 0.12 + specBin * 0.25) * (coronaRing * 0.42 + fluxArcs * (0.16 + high * 0.38));

    // Raymarch the living ferrofluid crown
    float dist = 0.0;
    float aura = 0.0;
    bool hit = false;
    for (int i = 0; i < 56; i++) {
        vec3 pos = ro + rd * dist;
        float d = mapFerro(pos, t, gain, bass, mid, high, beat);
        aura += exp(-abs(d) * 12.5) * 0.018;
        if (d < 0.0022) {
            hit = true;
            break;
        }
        dist += d * 0.52;
        if (dist > 6.5) break;
    }

    if (hit) {
        vec3 pos = ro + rd * dist;
        vec3 n = calcNormal(pos, t, gain, bass, mid, high, beat);
        vec3 V = -rd;
        vec3 R = reflect(rd, n);
        float NdotV = clamp(dot(n, V), 0.001, 1.0);
        float fresnel = pow(1.0 - NdotV, 2.9);

        // Spike tip height proxy for obsidian trough AO vs glowing magnetic peaks
        float tipMask = smoothstep(0.72, 1.24, length(pos));

        // Orbiting studio key & rim lights for razor-sharp liquid-metal specular punch
        vec3 L1 = normalize(vec3(cos(t * 0.75) * 1.3, 0.85, sin(t * 0.75) * 1.1 + 0.6));
        vec3 L2 = normalize(vec3(-sin(t * 0.58) * 1.2, -0.45, 0.95));
        float spec1 = pow(max(dot(reflect(-L1, n), V), 0.0), 72.0) * (2.1 + bass * 1.35);
        float spec2 = pow(max(dot(reflect(-L2, n), V), 0.0), 150.0) * (1.8 + high * 1.45);

        float iridPhase = fresnel * 1.35 + tipMask * 0.45 + dot(n, vec3(0.35, 0.65, 0.45)) * 0.35 + t * 0.14;
        vec3 oil = oilSlick(iridPhase);
        vec3 chrome = ferroChromeEnv(R, t, iridPhase * 0.4);

        // Deep obsidian liquid-metal body with gleaming chrome & iridescent oil-slick sheen
        vec3 obsidianBase = vec3(0.008, 0.01, 0.022) + chrome * (0.28 + 0.72 * tipMask);
        col = mix(obsidianBase, chrome * (0.45 + 0.95 * oil), iridAmt * (0.35 + 0.65 * fresnel));

        // Vivid iridescent Fresnel rim & energized spike tips
        col += oil * fresnel * (1.55 + bass * 1.35 + beat * 0.85);
        col += oil * tipMask * (0.24 + mid * 0.55 + beat * 0.45);

        // Crisp chrome specular highlights
        col += vec3(0.98, 0.99, 1.0) * spec1;
        col += mix(oil, vec3(1.0, 0.97, 0.94), 0.55) * spec2;
    }

    // Tight magnetic rim plasma halo
    col += oilSlick(t * 0.14 + rad * 0.35 + ang * 0.16) * aura * (0.68 + bass * 1.25 + beat * 0.65);

    // Framing vignette
    float vig = 1.0 - smoothstep(0.85, 2.2, rad);
    col *= (0.48 + 0.52 * vig) * intensity;

    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
