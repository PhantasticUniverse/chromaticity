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
    vec4 chroma_Ctrl0;       // .x=speed, .y=audioDrive, .z=dispersion, .w=intensity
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

// High-saturation thin-film dichroic glass spectrum in linear HDR space
vec3 dichroic(float t) {
    vec3 c = 0.5 + 0.5 * cos(TAU * (t + vec3(0.0, 0.31, 0.65)));
    return pow(max(c, vec3(0.0001)), vec3(1.75)) * 1.45;
}

vec3 acesToneMap(vec3 x) {
    vec3 num = x * (2.51 * x + 0.03);
    vec3 den = x * (2.43 * x + 0.59) + 0.14;
    return clamp(num / max(den, vec3(0.0001)), 0.0, 1.0);
}

float sdBox(vec3 p, vec3 b) {
    vec3 q = abs(p) - b;
    return length(max(q, 0.0)) + min(max(q.x, max(q.y, q.z)), 0.0);
}

float sdTorus(vec3 p, vec2 t) {
    vec2 q = vec2(length(p.xz) - t.x, p.y);
    return length(q) - t.y;
}

// Returns vec2(distance, materialId: 1.0 = monolith, 2.0 = orbital prism rings)
vec2 mapScene(vec3 p, float t, float bass, float beat) {
    // Floating razor-sharp beveled dichroic monolith
    vec3 q = p - vec3(0.0, 0.12 + 0.08 * sin(t * 1.25) + 0.04 * bass, 0.0);
    q.xz *= rot2(t * 0.62);
    q.xy *= rot2(sin(t * 0.44) * 0.22);
    float bevel = 0.022;
    float monolith = sdBox(q, vec3(0.34 + bass * 0.05, 0.88 + beat * 0.03, 0.14)) - bevel;
    // Subtle precision micro-fluting along the vertical edges
    float flute = sin(q.y * 28.0 - t * 2.0) * 0.0035 * smoothstep(0.18, 0.36, abs(q.x));
    monolith += flute;

    // Two tilted orbital prism rings
    vec3 r1 = p - vec3(0.0, 0.12, 0.0);
    r1.xz *= rot2(-t * 0.48);
    r1.yz *= rot2(0.58 + 0.16 * sin(t * 0.55));
    float ring1 = sdTorus(r1, vec2(1.06 + bass * 0.08, 0.018));

    vec3 r2 = p - vec3(0.0, 0.12, 0.0);
    r2.xy *= rot2(t * 0.36);
    r2.yz *= rot2(-0.74 + 0.14 * cos(t * 0.42));
    float ring2 = sdTorus(r2, vec2(1.28 + beat * 0.06, 0.014));

    float rings = min(ring1, ring2);
    if (monolith < rings) {
        return vec2(monolith, 1.0);
    }
    return vec2(rings, 2.0);
}

vec3 calcNormal(vec3 p, float t, float bass, float beat) {
    vec2 e = vec2(0.0018, 0.0);
    return normalize(vec3(
        mapScene(p + e.xyy, t, bass, beat).x - mapScene(p - e.xyy, t, bass, beat).x,
        mapScene(p + e.yxy, t, bass, beat).x - mapScene(p - e.yxy, t, bass, beat).x,
        mapScene(p + e.yyx, t, bass, beat).x - mapScene(p - e.yyx, t, bass, beat).x
    ));
}

// Dark gallery softbox studio reflection environment
vec3 galleryEnv(vec3 R, float t, float disp) {
    vec3 d = normalize(R);
    float elev = d.y;
    float az = atan(d.z, d.x);
    vec3 env = vec3(0.004, 0.005, 0.014);
    float strip1 = exp(-pow(elev - 0.38 - 0.12 * sin(az * 2.0 + t * 0.5), 2.0) * 48.0);
    float strip2 = exp(-pow(elev + 0.18 - 0.14 * cos(az * 2.0 - t * 0.4), 2.0) * 36.0);
    float rimBar = pow(max(0.5 + 0.5 * cos(az * 3.0 + t * 0.7), 0.0), 18.0);
    env += vec3(0.95, 0.97, 1.0) * strip1 * 1.9;
    env += dichroic(disp + 0.15 + az * 0.12) * strip2 * 1.6;
    env += dichroic(disp + 0.55 - t * 0.08) * rimBar * 1.25;
    return env;
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.0;

    float speedCtrl = chroma_Ctrl0.x;
    float speedDir = speedCtrl < 0.0 ? -1.0 : 1.0;
    float drive = chroma_Ctrl0.y;
    float disp = chroma_Ctrl0.z;
    float intensity = mix(0.52, 1.35, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5 * drive;
    float mid = (chroma_AudioFFT[2] + chroma_AudioFFT[3] + chroma_AudioFFT[4]) * 0.333 * drive;
    float high = (chroma_AudioFFT[5] + chroma_AudioFFT[6] + chroma_AudioFFT[7]) * 0.333 * drive;
    float beat = max(chroma_AudioPeak.x, chroma_BPM.z * 0.85) * drive;
    float t = chroma_Time.x * (0.55 + abs(speedCtrl) * 1.25) * speedDir;

    // Subtle orbiting gallery camera
    float camAng = sin(t * 0.28) * 0.28;
    vec3 ro = vec3(sin(camAng) * 3.15, 0.26 + 0.08 * cos(t * 0.35), cos(camAng) * 3.15);
    vec3 target = vec3(0.0, 0.02, 0.0);
    vec3 ww = normalize(target - ro);
    vec3 uu = normalize(cross(ww, vec3(0.0, 1.0, 0.0)));
    vec3 vv = cross(uu, ww);
    vec3 rd = normalize(uu * p.x + vv * p.y + ww * 1.72);

    // Dramatic dark gallery chiaroscuro backdrop
    float rad = length(p);
    vec3 col = mix(vec3(0.008, 0.009, 0.024), vec3(0.0015, 0.002, 0.005), smoothstep(0.0, 1.55, rad));

    // Focused gallery overhead spotlight cone behind the monolith
    float spotX = exp(-pow(p.x * 1.35, 2.0));
    float spotY = smoothstep(-0.95, 0.95, p.y) * exp(-abs(p.y - 0.15) * 1.15);
    col += dichroic(disp + 0.12 + t * 0.04) * spotX * spotY * (0.08 + bass * 0.16);

    // Reflective obsidian gallery floor at y = -1.18 with beat-pulsing dichroic caustics
    float floorY = -1.18;
    float tFloor = 100.0;
    if (rd.y < -0.002) {
        tFloor = (floorY - ro.y) / rd.y;
        if (tFloor > 0.0 && tFloor < 18.0) {
            vec3 fp = ro + rd * tFloor;
            float fr = length(fp.xz);
            float fa = atan(fp.z, fp.x);
            float floorFade = exp(-fr * 0.42);

            // Dichroic caustic light projection from the rotating monolith
            float cWave1 = sin(fr * 6.5 - t * 2.8 + sin(fa * 3.0 - t * 1.25) * 1.4);
            float cWave2 = cos(fp.x * 4.2 * cos(t * 0.62) + fp.z * 4.2 * sin(t * 0.62));
            float caustic = pow(max(0.5 + 0.5 * (cWave1 * 0.65 + cWave2 * 0.35), 0.0), 4.2);
            float beatRing = exp(-abs(fr - (0.55 + fract(t * 0.45) * 2.6)) * 6.5) * (0.35 + beat * 1.35);

            // Subtle architectural gallery floor tile lines
            vec2 tile = abs(fract(fp.xz * 0.65 - 0.5) - 0.5);
            float seam = 1.0 - smoothstep(0.0, 0.025, min(tile.x, tile.y));

            // Specular pool glow directly under monolith
            float poolCore = exp(-fr * 1.45) * (0.28 + bass * 0.65 + beat * 0.45);
            vec3 causticCol = dichroic(disp + fr * 0.24 - t * 0.1 + fa * 0.08);
            vec3 floorCol = vec3(0.003, 0.004, 0.01)
                          + causticCol * (caustic * (0.42 + bass * 0.85) + poolCore + beatRing * 0.7) * floorFade
                          + vec3(0.03, 0.04, 0.08) * seam * floorFade * 0.35;

            // Approximate dark reflection of the monolith silhouette on the floor
            float reflSpot = exp(-length(fp.xz * vec2(1.4, 0.9)) * 1.6);
            floorCol += dichroic(disp + 0.45 + t * 0.14) * reflSpot * (0.22 + mid * 0.45);
            col = mix(col, floorCol, smoothstep(18.0, 2.5, tFloor));
        }
    }

    // Raymarch the floating dichroic monolith & orbital prism rings
    float dist = 0.0;
    float glowMonolith = 0.0;
    float glowRing = 0.0;
    float hitMat = 0.0;
    bool hit = false;

    for (int i = 0; i < 56; i++) {
        vec3 pos = ro + rd * dist;
        if (dist > tFloor) break;
        vec2 res = mapScene(pos, t, bass, beat);
        float d = res.x;
        if (res.y < 1.5) {
            glowMonolith += exp(-abs(d) * 14.0) * 0.018;
        } else {
            glowRing += exp(-abs(d) * 18.0) * 0.022;
        }
        if (d < 0.002) {
            hit = true;
            hitMat = res.y;
            break;
        }
        dist += d * 0.82;
        if (dist > 11.0) break;
    }

    if (hit) {
        vec3 pos = ro + rd * dist;
        vec3 n = calcNormal(pos, t, bass, beat);
        vec3 V = -rd;
        float NdotV = clamp(dot(n, V), 0.001, 1.0);
        float fresnel = pow(1.0 - NdotV, 3.0);
        vec3 R = reflect(rd, n);

        // Orbiting studio lights for sharp glass specular punch
        vec3 L1 = normalize(vec3(cos(t * 0.55) * 1.2, 0.95, sin(t * 0.55) * 1.1 + 0.6));
        vec3 L2 = normalize(vec3(-0.85, -0.35, 0.95));
        float spec1 = pow(max(dot(reflect(-L1, n), V), 0.0), 72.0) * (1.8 + bass * 1.1);
        float spec2 = pow(max(dot(reflect(-L2, n), V), 0.0), 140.0) * (1.4 + high * 1.2);

        if (hitMat < 1.5) {
            // Dichroic glass monolith: smoky obsidian core -> vivid thin-film Fresnel spectrum
            float filmPhase = (1.0 - NdotV) * 1.35 + pos.y * 0.42 + disp + t * 0.12;
            vec3 irid = dichroic(filmPhase);
            vec3 refrCol = dichroic(filmPhase + 0.34);

            // Internal FFT harmonic refraction bands inside the glass slab
            float specBand = sampleFFT(clamp((pos.y + 0.9) * 0.55, 0.0, 1.0));
            float internalBars = pow(max(0.5 + 0.5 * sin(pos.y * 16.0 - t * 3.2 + dot(n.xz, rd.xz) * 4.0), 0.0), 4.0);

            vec3 env = galleryEnv(R, t, disp);
            vec3 glassCore = vec3(0.012, 0.015, 0.032)
                           + refrCol * (0.14 + internalBars * (0.28 + specBand * 0.85) + bass * 0.25);

            vec3 surf = mix(glassCore, env * (0.55 + 0.85 * irid), 0.28 + 0.68 * fresnel);
            surf += irid * fresnel * (1.45 + high * 1.35 + beat * 0.75);
            surf += vec3(0.97, 0.99, 1.0) * spec1 + mix(irid, vec3(1.0), 0.55) * spec2;
            col = surf;
        } else {
            // Razor-bright dichroic orbital prism rings
            vec3 ringCol = dichroic(disp + 0.28 + pos.x * 0.45 + t * 0.18);
            col = ringCol * (0.65 + 1.25 * fresnel + bass * 0.85 + beat * 0.65)
                + vec3(1.0, 0.98, 0.95) * (spec1 * 0.75 + 0.25);
        }
    }

    // Tight optical corona around monolith and rings (never washing out the dark gallery)
    col += dichroic(disp + 0.18 + t * 0.12 + rad * 0.25) * glowMonolith * (0.55 + bass * 1.05 + beat * 0.55);
    col += dichroic(disp + 0.58 - t * 0.15) * glowRing * (0.75 + high * 1.15);

    // Gallery vignette
    float vig = 1.0 - smoothstep(0.85, 2.25, rad);
    col *= (0.46 + 0.54 * vig) * intensity;

    col = acesToneMap(col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
