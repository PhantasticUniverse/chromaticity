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
    vec4 chroma_Ctrl0; // .x=speed, .y=spikeGain, .z=iridescence, .w=intensity
    vec4 chroma_Ctrl1;
    vec4 chroma_Ctrl2;
    vec4 chroma_Ctrl3;
};

mat2 rot2(float a) {
    float c = cos(a);
    float s = sin(a);
    return mat2(c, -s, s, c);
}

vec3 slick(float t) {
    return 0.5 + 0.5 * cos(6.28318 * (t + vec3(0.05, 0.38, 0.72)));
}

float mapFerro(vec3 p, float t, float gain, float bass, float mid) {
    vec3 q = p;
    q.xz *= rot2(t * 0.55);
    q.yz *= rot2(sin(t * 0.4) * 0.35);
    float r = length(q);
    vec3 n = q / max(r, 1e-4);
    float spikes = sin(n.x * 9.0 + t * 2.1) * cos(n.y * 9.0 - t * 1.7) * sin(n.z * 9.0 + t * 1.3);
    float crown = pow(abs(sin(atan(n.z, n.x) * 6.0 + t)), 2.0) * exp(-abs(n.y - 0.15) * 3.0);
    float disp = (spikes * (0.18 + bass * 0.22) + crown * (0.16 + mid * 0.25)) * gain;
    return r - (0.82 + disp);
}

vec3 calcNormal(vec3 p, float t, float gain, float bass, float mid) {
    vec2 e = vec2(0.0025, 0.0);
    return normalize(vec3(
        mapFerro(p + e.xyy, t, gain, bass, mid) - mapFerro(p - e.xyy, t, gain, bass, mid),
        mapFerro(p + e.yxy, t, gain, bass, mid) - mapFerro(p - e.yxy, t, gain, bass, mid),
        mapFerro(p + e.yyx, t, gain, bass, mid) - mapFerro(p - e.yyx, t, gain, bass, mid)
    ));
}

void main() {
    float aspect = chroma_Resolution.x / max(chroma_Resolution.y, 1.0);
    vec2 p = (uv - 0.5) * vec2(aspect, 1.0) * 2.0;

    float t = chroma_Time.x * (0.4 + chroma_Ctrl0.x * 1.1);
    float gain = mix(0.35, 1.25, chroma_Ctrl0.y);
    float iridAmt = chroma_Ctrl0.z;
    float intensity = mix(0.5, 1.35, chroma_Ctrl0.w);

    float bass = (chroma_AudioFFT[0] + chroma_AudioFFT[1]) * 0.5;
    float mid = (chroma_AudioFFT[2] + chroma_AudioFFT[3] + chroma_AudioFFT[4]) * 0.33;

    vec3 ro = vec3(0.0, 0.1, 2.75);
    vec3 rd = normalize(vec3(p, -1.6));

    float dist = 0.0;
    float aura = 0.0;
    bool hit = false;
    for (int i = 0; i < 64; i++) {
        vec3 pos = ro + rd * dist;
        float d = mapFerro(pos, t, gain, bass, mid);
        aura += exp(-abs(d) * 9.0) * 0.022;
        if (d < 0.002) {
            hit = true;
            break;
        }
        dist += d * 0.55;
        if (dist > 8.0) break;
    }

    vec3 col = vec3(0.015, 0.018, 0.035) + slick(length(p) * 0.4 - t * 0.08) * 0.08;
    if (hit) {
        vec3 pos = ro + rd * dist;
        vec3 n = calcNormal(pos, t, gain, bass, mid);
        vec3 r = reflect(rd, n);
        float fresnel = pow(1.0 - max(dot(n, -rd), 0.0), 3.2);
        float env = 0.5 + 0.5 * sin(r.y * 6.0 + t) * cos(r.x * 5.0 - t * 0.7);
        vec3 chrome = mix(vec3(0.06, 0.07, 0.11), vec3(0.88, 0.94, 1.0), smoothstep(0.35, 0.95, env));
        vec3 oil = slick(fresnel * 1.4 + dot(n, vec3(0.4, 0.7, 0.5)) * 0.5 + t * 0.1);
        float spec = pow(max(dot(r, normalize(vec3(0.6, 0.8, 0.4))), 0.0), 36.0);
        col = mix(chrome, oil, iridAmt * (0.35 + 0.65 * fresnel));
        col += oil * fresnel * (1.1 + bass * 1.2) + vec3(1.0) * spec;
    }

    col += slick(t * 0.1 + length(p) * 0.35) * aura * (0.8 + bass * 1.4);
    col *= intensity;
    col = col / (1.0 + col);
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    fragColor = vec4(col, 1.0);
}
