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
    float chroma_AudioFFT[8];
    vec4 chroma_Ctrl0; // .x=speed, .y=audioDrive, .z=dispersion, .w=intensity
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

mat2 rot2(float a) {
    float c = cos(a);
    float s = sin(a);
    return mat2(c, -s, s, c);
}

vec3 dichroic(float t) {
    return 0.5 + 0.5 * cos(6.28318 * (t + vec3(0.0, 0.33, 0.67)));
}

float sdBox(vec3 p, vec3 b) {
    vec3 q = abs(p) - b;
    return length(max(q, 0.0)) + min(max(q.x, max(q.y, q.z)), 0.0);
}

float mapScene(vec3 p, float t, float bass) {
    vec3 q = p;
    q.xz *= rot2(t * 0.45);
    q.xy *= rot2(sin(t * 0.35) * 0.25);
    float monolith = sdBox(q, vec3(0.36 + bass * 0.06, 0.92, 0.18)) - 0.04;
    float rings = abs(length(p.xy) - (1.45 + 0.15 * sin(p.z * 1.4 - t * 2.2))) - 0.035;
    return min(monolith, rings);
}

vec3 calcNormal(vec3 p, float t, float bass) {
    vec2 e = vec2(0.002, 0.0);
    return normalize(vec3(
        mapScene(p + e.xyy, t, bass) - mapScene(p - e.xyy, t, bass),
        mapScene(p + e.yxy, t, bass) - mapScene(p - e.yxy, t, bass),
        mapScene(p + e.yyx, t, bass) - mapScene(p - e.yyx, t, bass)
    ));
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.0;

    float speed = mix(-1.0, 1.0, chroma_Ctrl0.x);
    float drive = chroma_Ctrl0.y;
    float disp = chroma_Ctrl0.z;
    float intensity = mix(0.45, 1.35, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5 * drive;
    float high = (chroma_AudioFFT[5] + chroma_AudioFFT[6] + chroma_AudioFFT[7]) * 0.33 * drive;
    float t = chroma_Time.x * (0.45 + abs(speed)) * (speed < 0.0 ? -1.0 : 1.0);

    vec3 ro = vec3(0.0, 0.0, 3.1);
    vec3 rd = normalize(vec3(p, -1.65));

    float dist = 0.0;
    float glow = 0.0;
    bool hit = false;
    for (int i = 0; i < 64; i++) {
        vec3 pos = ro + rd * dist;
        float d = mapScene(pos, t, bass);
        glow += exp(-abs(d) * 7.5) * 0.028;
        if (d < 0.002) {
            hit = true;
            break;
        }
        dist += d * 0.8;
        if (dist > 14.0) break;
    }

    // Tunnel backdrop
    float rad = length(p);
    float ang = atan(p.y, p.x);
    float stripes = 0.5 + 0.5 * sin(8.0 / max(rad, 0.15) - t * 3.0 + sin(ang * 4.0) * 0.4);
    vec3 col = vec3(0.02, 0.03, 0.07) + dichroic(rad * 0.45 + t * 0.08 + disp) * stripes * 0.18;

    if (hit) {
        vec3 pos = ro + rd * dist;
        vec3 n = calcNormal(pos, t, bass);
        float fresnel = pow(1.0 - max(dot(n, -rd), 0.0), 3.0);
        vec3 irid = dichroic(dot(n, rd) * 0.9 + pos.y * 0.4 + t * 0.15 + disp);
        float spec = pow(max(dot(reflect(rd, n), normalize(vec3(0.5, 0.7, 0.5))), 0.0), 28.0);
        col = mix(col * 0.35, irid * (0.55 + bass * 0.8), 0.78);
        col += irid * fresnel * (1.2 + high * 1.4) + vec3(0.95, 0.98, 1.0) * spec * 0.9;
    }

    col += dichroic(t * 0.12 + rad * 0.3 + disp) * glow * (0.9 + bass * 1.5);
    col *= intensity;
    col = col / (1.0 + col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
