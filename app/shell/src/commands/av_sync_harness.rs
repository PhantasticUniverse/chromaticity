// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! A/V sync harness for milestone 3 (slice 3a). Test-only.
//!
//! Feeds a synthetic source through ffmpeg the way the recorder would:
//! MJPEG frames on stdin and raw `f32le` 48 kHz stereo on a localhost TCP
//! socket (std-only, works on every platform). Every second a white frame
//! and a 1 kHz tone burst start at the same source instant; the output
//! file is then analysed with `blackdetect` / `silencedetect` and the
//! audio-minus-video onset offset is reported per event.
//!
//! Two timestamp designs are measured:
//! - **paced**: one feeder writes exactly one frame and 1600 samples per
//!   1/30 s tick; video is `-framerate 30`, audio sample-counted. Written
//!   as fast as ffmpeg accepts (the design is clock-independent).
//! - **wallclock**: today's recorder video input
//!   (`-use_wallclock_as_timestamps 1`, `-fps_mode vfr`) with
//!   sample-counted audio, fed in real time.
//!
//! Run with `cargo test -p chromaticity-app --lib av_sync_harness --
//! --ignored --nocapture` (needs ffmpeg on the usual paths). Outputs go
//! to `.local/av-sync/`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::stream::resolve_ffmpeg_binary;

const FPS: u32 = 30;
const RATE: u32 = 48_000;
const SAMPLES_PER_FRAME: usize = (RATE / FPS) as usize;
const EVENTS: u32 = 6;
/// Flash / burst length in frames (100 ms).
const FLASH_FRAMES: u32 = 3;

fn out_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/av-sync");
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn still_jpeg(ffmpeg: &Path, colour: &str) -> Vec<u8> {
    let out = Command::new(ffmpeg)
        .args([
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color={colour}:s=320x180"),
            "-frames:v",
            "1",
            "-f",
            "mjpeg",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(out.status.success() && out.stdout.starts_with(&[0xFF, 0xD8]));
    out.stdout
}

fn video_encoder() -> &'static str {
    if cfg!(target_os = "macos") {
        "h264_videotoolbox"
    } else {
        "libx264"
    }
}

/// Audio for frame tick `k`: a 1 kHz burst during each flash, else silence.
fn audio_tick(k: u32) -> Vec<u8> {
    let flash = k % FPS < FLASH_FRAMES && k / FPS >= 1 && k / FPS <= EVENTS;
    let mut bytes = Vec::with_capacity(SAMPLES_PER_FRAME * 8);
    for i in 0..SAMPLES_PER_FRAME {
        let n = u64::from(k) * SAMPLES_PER_FRAME as u64 + i as u64;
        let v = if flash {
            0.5 * (2.0 * std::f64::consts::PI * 1000.0 * n as f64 / f64::from(RATE)).sin()
        } else {
            0.0
        } as f32;
        bytes.extend_from_slice(&v.to_le_bytes());
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

fn is_flash(k: u32) -> bool {
    k % FPS < FLASH_FRAMES && k / FPS >= 1 && k / FPS <= EVENTS
}

/// Run one design and return the output path.
fn run(design: &str) -> PathBuf {
    let ffmpeg = resolve_ffmpeg_binary().expect("ffmpeg");
    let black = still_jpeg(&ffmpeg, "black");
    let white = still_jpeg(&ffmpeg, "white");
    let out = out_dir().join(format!("{design}.mp4"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut args: Vec<String> = vec!["-y".into(), "-loglevel".into(), "error".into()];
    match design {
        "paced" => args.extend(
            ["-f", "mjpeg", "-framerate", "30", "-i", "pipe:0"]
                .iter()
                .map(|s| (*s).to_owned()),
        ),
        "wallclock" => args.extend(
            [
                "-use_wallclock_as_timestamps",
                "1",
                "-f",
                "mjpeg",
                "-i",
                "pipe:0",
            ]
            .iter()
            .map(|s| (*s).to_owned()),
        ),
        _ => unreachable!(),
    }
    args.extend(
        [
            "-f",
            "f32le",
            "-ar",
            "48000",
            "-ac",
            "2",
            "-i",
            &format!("tcp://127.0.0.1:{port}"),
            "-map",
            "0:v",
            "-map",
            "1:a",
        ]
        .iter()
        .map(|s| (*s).to_owned()),
    );
    if design == "wallclock" {
        args.extend(["-fps_mode".into(), "vfr".into()]);
    }
    args.extend(
        [
            "-c:v",
            video_encoder(),
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "160k",
            "-movflags",
            "+frag_keyframe+empty_moov+default_base_moof",
        ]
        .iter()
        .map(|s| (*s).to_owned()),
    );
    args.push(out.display().to_string());

    let mut child = Command::new(&ffmpeg)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    // ffmpeg opens (and probes) the video input before it connects for
    // audio, so accept on another thread while video is already flowing.
    let accept = std::thread::spawn(move || listener.accept().map(|(s, _)| s));

    let total = FPS * (EVENTS + 2);
    let start = Instant::now();
    let mut pending_audio: Vec<u8> = Vec::new();
    let mut audio = None;
    let mut accept = Some(accept);
    for k in 0..total {
        if design == "wallclock" {
            let due = start + Duration::from_secs_f64(f64::from(k) / f64::from(FPS));
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        stdin
            .write_all(if is_flash(k) { &white } else { &black })
            .unwrap();
        pending_audio.extend(audio_tick(k));
        if audio.is_none()
            && accept
                .as_ref()
                .is_some_and(std::thread::JoinHandle::is_finished)
        {
            audio = Some(accept.take().unwrap().join().unwrap().unwrap());
        }
        if let Some(sock) = audio.as_mut() {
            Write::write_all(sock, &pending_audio).unwrap();
            pending_audio.clear();
        }
    }
    let mut sock = match audio {
        Some(s) => s,
        None => accept.take().unwrap().join().unwrap().unwrap(),
    };
    Write::write_all(&mut sock, &pending_audio).unwrap();
    drop(sock);
    drop(stdin);
    let status = child.wait().unwrap();
    let err = err_thread.join().unwrap();
    assert!(status.success(), "ffmpeg failed: {err}");
    out
}

fn detect(ffmpeg: &Path, file: &Path, filter_flag: &str, filter: &str, key: &str) -> Vec<f64> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostats", "-i"]).arg(file);
    if filter_flag == "-vf" {
        cmd.args(["-an", "-vf", filter]);
    } else {
        cmd.args(["-vn", "-af", filter]);
    }
    let out = cmd.args(["-f", "null", "-"]).output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    log.split(key)
        .skip(1)
        .filter_map(|rest| {
            rest.trim_start()
                .split(|c: char| c.is_whitespace() || c == '|')
                .next()
                .and_then(|v| v.parse::<f64>().ok())
        })
        .collect()
}

fn probe_duration(file: &Path) -> f64 {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(file)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

fn probe_start_times(file: &Path) -> String {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,start_time,duration",
            "-of",
            "compact",
        ])
        .arg(file)
        .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Per-event audio-minus-video onset offsets in ms (the trailing black /
/// silence run that ends at end of file is not an event).
fn report(design: &str) -> Vec<f64> {
    let ffmpeg = resolve_ffmpeg_binary().expect("ffmpeg");
    let file = run(design);
    // White starts where black ends; tone starts where silence ends.
    let video = detect(
        &ffmpeg,
        &file,
        "-vf",
        "blackdetect=d=0.03:pix_th=0.10",
        "black_end:",
    );
    let audio = detect(
        &ffmpeg,
        &file,
        "-af",
        "silencedetect=n=-40dB:d=0.03",
        "silence_end:",
    );
    eprintln!("== {design}: {}", file.display());
    eprintln!(
        "   streams: {}",
        probe_start_times(&file).trim().replace('\n', " ; ")
    );
    eprintln!("   video onsets {video:?}");
    eprintln!("   audio onsets {audio:?}");
    let offsets: Vec<f64> = video
        .iter()
        .zip(audio.iter())
        .take(EVENTS as usize)
        .map(|(v, a)| (a - v) * 1000.0)
        .collect();
    eprintln!("   audio - video (ms) {offsets:.1?}");
    assert_eq!(offsets.len(), EVENTS as usize, "every event detected");
    offsets
}

#[test]
#[ignore = "manual A/V sync measurement; needs ffmpeg"]
fn av_sync_harness_paced() {
    // Measured 2026-11-29 (ffmpeg 9.0.2, VideoToolbox, AAC, fMP4): 0.0 ms
    // on all six events. Detection resolution is one frame for video.
    for ms in report("paced") {
        assert!(ms.abs() < 1.0, "paced design out of sync by {ms:.1} ms");
    }
}

#[test]
#[ignore = "manual A/V sync measurement; needs ffmpeg; runs in real time"]
fn av_sync_harness_wallclock() {
    // Measured 2026-11-29 with a steady synthetic feed: run 1 a constant
    // -33.3 ms; run 2 drifting -34.3 → -38.3 ms then -6.0 ms. Not stable
    // run to run; kept for comparison only.
    let _ = report("wallclock");
}

/// End to end through the shell's own pipeline: tone pushed into the
/// broadcast tap and mixed on a 10 ms clock, JPEG frames pushed on their
/// own ~30 Hz cadence (offset phase), the real `PacedEncoder` writing the
/// recording. Flash and burst are pushed at the same wall-clock instants,
/// so the measured offset is what the recorder itself adds (capture-side
/// latency is not included).
fn pipeline_offsets() -> Vec<f64> {
    use crate::broadcast_audio::{BLOCK_FRAMES, BroadcastAudio};
    use crate::paced_encoder::PacedEncoder;
    use chromaticity_audio::mixer::BroadcastMixer;
    use std::sync::Mutex;

    let ffmpeg = resolve_ffmpeg_binary().expect("ffmpeg");
    let black = still_jpeg(&ffmpeg, "black");
    let white = still_jpeg(&ffmpeg, "white");
    let out = out_dir().join("pipeline.mp4");
    let audio = BroadcastAudio::new();
    let mixer = Mutex::new(BroadcastMixer::new(48_000));
    let encoder = PacedEncoder::start(
        &ffmpeg,
        FPS,
        &["-y".into(), "-loglevel".into(), "error".into()],
        &[
            "-c:v".into(),
            video_encoder().into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "192k".into(),
            "-movflags".into(),
            "+frag_keyframe+empty_moov+default_base_moof".into(),
            out.display().to_string(),
        ],
        &audio,
        black.clone(),
    )
    .unwrap();

    let flashing = |t: f64| (1..=EVENTS).any(|e| t >= f64::from(e) && t < f64::from(e) + 0.1);
    let start = Instant::now();
    let mut input = vec![0.0_f32; BLOCK_FRAMES * 2];
    let mut output = vec![0.0_f32; BLOCK_FRAMES * 2];
    let mut block: u64 = 0;
    let mut next_frame = Duration::from_millis(7);
    let end = Duration::from_secs(u64::from(EVENTS) + 2);
    while start.elapsed() < end {
        let now = start.elapsed();
        if now >= next_frame {
            let t = now.as_secs_f64();
            encoder.push_frame(if flashing(t) {
                white.clone()
            } else {
                black.clone()
            });
            next_frame += Duration::from_secs_f64(1.0 / 30.0);
        }
        let block_due = Duration::from_millis(10 * block);
        if now >= block_due {
            let t0 = block_due.as_secs_f64();
            let samples: Vec<f32> = (0..BLOCK_FRAMES)
                .flat_map(|i| {
                    let t = t0 + i as f64 / f64::from(RATE);
                    let v = if flashing(t) {
                        (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin()) as f32
                    } else {
                        0.0
                    };
                    [v, v]
                })
                .collect();
            audio.tap.push(RATE, 2, &samples);
            audio.step(&mixer, &mut input, &mut output);
            block += 1;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    eprintln!("   sink: {:?}", encoder.audio_stats());
    encoder.finish(Duration::from_secs(10)).unwrap();

    let video = detect(
        &ffmpeg,
        &out,
        "-vf",
        "blackdetect=d=0.03:pix_th=0.10",
        "black_end:",
    );
    let audio_on = detect(
        &ffmpeg,
        &out,
        "-af",
        "silencedetect=n=-40dB:d=0.03",
        "silence_end:",
    );
    eprintln!("== pipeline: {}", out.display());
    eprintln!(
        "   streams: {}",
        probe_start_times(&out).trim().replace('\n', " ; ")
    );
    eprintln!("   video onsets {video:?}");
    eprintln!("   audio onsets {audio_on:?}");
    let offsets: Vec<f64> = video
        .iter()
        .zip(audio_on.iter())
        .take(EVENTS as usize)
        .map(|(v, a)| (a - v) * 1000.0)
        .collect();
    eprintln!("   audio - video (ms) {offsets:.1?}");
    assert_eq!(offsets.len(), EVENTS as usize, "every event detected");
    offsets
}

#[test]
#[ignore = "manual A/V sync measurement through PacedEncoder; needs ffmpeg; real time"]
fn av_sync_harness_pipeline() {
    // Measured 2026-11-29 with the 10 ms audio feed and one-block jitter
    // cushion: -23.3 ms on all six events (audio early). Audio trails its
    // source by the cushion (~10 ms); video by where the frame pushes fall
    // against the 30 fps ticks (0–33 ms, 33.3 ms in this run). The real
    // app adds render / JPEG / IPC latency to video, which this harness
    // does not include. Bound asserted: one frame.
    for ms in pipeline_offsets() {
        assert!(ms.abs() <= 1000.0 / f64::from(FPS) + 0.5, "{ms:.1} ms");
    }
}

/// Near-zero runs of at least 1 ms in `file`'s audio (mono mix), as
/// `(start_s, samples)`; continuous tone should have none.
fn silent_runs(ffmpeg: &Path, file: &Path) -> Vec<(f64, usize)> {
    let out = Command::new(ffmpeg)
        .args(["-loglevel", "error", "-i"])
        .arg(file)
        .args(["-vn", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    let x: Vec<f32> = out
        .stdout
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let mut runs = Vec::new();
    let mut start = None;
    for (i, v) in x.iter().enumerate() {
        if v.abs() < 2e-4 {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            if i - s >= 48 {
                runs.push((s as f64 / 48_000.0, i - s));
            }
        }
    }
    runs
}

/// A continuous 440 Hz tone through the broadcast clock and the real
/// `PacedEncoder`: after the start (cushion, AAC priming) the recorded
/// audio must have no gaps.
#[test]
#[ignore = "manual gap check through PacedEncoder; needs ffmpeg; real time"]
fn av_sync_harness_continuous_tone_has_no_gaps() {
    use crate::broadcast_audio::{BLOCK_FRAMES, BroadcastAudio};
    use crate::paced_encoder::PacedEncoder;
    use chromaticity_audio::mixer::BroadcastMixer;
    use std::sync::Mutex;

    let ffmpeg = resolve_ffmpeg_binary().expect("ffmpeg");
    let black = still_jpeg(&ffmpeg, "black");
    let out = out_dir().join("continuous.mp4");
    let audio = BroadcastAudio::new();
    let mixer = Mutex::new(BroadcastMixer::new(48_000));
    let encoder = PacedEncoder::start(
        &ffmpeg,
        FPS,
        &["-y".into(), "-loglevel".into(), "error".into()],
        &[
            "-c:v".into(),
            video_encoder().into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "192k".into(),
            "-movflags".into(),
            "+frag_keyframe+empty_moov+default_base_moof".into(),
            out.display().to_string(),
        ],
        &audio,
        black,
    )
    .unwrap();
    let start = Instant::now();
    let mut input = vec![0.0_f32; BLOCK_FRAMES * 2];
    let mut output = vec![0.0_f32; BLOCK_FRAMES * 2];
    let mut block: u64 = 0;
    while start.elapsed() < Duration::from_secs(5) {
        if start.elapsed() >= Duration::from_millis(10 * block) {
            let n0 = block * BLOCK_FRAMES as u64;
            let samples: Vec<f32> = (0..BLOCK_FRAMES as u64)
                .flat_map(|i| {
                    let t = (n0 + i) as f64 / 48_000.0;
                    let v = (0.3 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as f32;
                    [v, v]
                })
                .collect();
            audio.tap.push(RATE, 2, &samples);
            audio.step(&mixer, &mut input, &mut output);
            block += 1;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    eprintln!("   sink: {:?}", encoder.audio_stats());
    encoder.finish(Duration::from_secs(10)).unwrap();
    let runs = silent_runs(&ffmpeg, &out);
    eprintln!("   near-zero runs: {runs:?}");
    // The start (priming, AAC priming) and the last few ms (end-of-stream
    // padding) are not gaps.
    let end = probe_duration(&out);
    let gaps: Vec<_> = runs
        .iter()
        .filter(|(t, n)| *t > 0.1 && t + *n as f64 / 48_000.0 < end - 0.005)
        .collect();
    assert!(gaps.is_empty(), "gaps after the start: {gaps:?}");
}

/// Save Replay with audio: JPEG frames in the replay ring and mixed audio
/// blocks in the replay history, both stamped on one synthetic clock with
/// a flash and a burst starting together each second, saved through the
/// real `save_replay_buffer_impl` and ffmpeg.
#[test]
#[ignore = "manual A/V sync measurement of Save Replay; needs ffmpeg"]
fn av_sync_harness_replay_save() {
    use crate::broadcast_audio::BLOCK_FRAMES;
    use crate::commands::recorder::{push_replay_frame, save_replay_buffer_impl};
    use crate::state::AppState;

    let ffmpeg = resolve_ffmpeg_binary().expect("ffmpeg");
    let black = still_jpeg(&ffmpeg, "black");
    let white = still_jpeg(&ffmpeg, "white");
    let app = AppState::new();
    let t0 = Instant::now();
    let flashing = |t: f64| (1..=EVENTS).any(|e| t >= f64::from(e) && t < f64::from(e) + 0.1);
    let span = f64::from(EVENTS) + 2.0;
    // Frames arrive 7 ms into each 33.3 ms period.
    {
        let mut ring = app.replay_jpeg_ring.lock().unwrap();
        let mut n = 0u32;
        loop {
            let t = 0.007 + f64::from(n) / 30.0;
            if t > span {
                break;
            }
            let jpeg = if flashing(t) {
                white.clone()
            } else {
                black.clone()
            };
            push_replay_frame(&mut ring, t0 + Duration::from_secs_f64(t), jpeg);
            n += 1;
        }
    }
    let mixer = std::sync::Mutex::new(chromaticity_audio::mixer::BroadcastMixer::new(48_000));
    let mut input = vec![0.0_f32; BLOCK_FRAMES * 2];
    let mut output = vec![0.0_f32; BLOCK_FRAMES * 2];
    let blocks = (span * 100.0) as u64;
    for k in 0..blocks {
        let samples: Vec<f32> = (0..BLOCK_FRAMES as u64)
            .flat_map(|i| {
                let t = (k * BLOCK_FRAMES as u64 + i) as f64 / 48_000.0;
                let v = if flashing(t) {
                    (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin()) as f32
                } else {
                    0.0
                };
                [v, v]
            })
            .collect();
        app.broadcast_audio.tap.push(RATE, 2, &samples);
        app.broadcast_audio.step_at(
            t0 + Duration::from_millis(10 * (k + 1)),
            &mixer,
            &mut input,
            &mut output,
        );
    }
    let out = out_dir().join("replay.mp4");
    let _ = std::fs::remove_file(&out);
    save_replay_buffer_impl(&app, &out_dir(), Some(out.display().to_string())).unwrap();
    assert!(
        !out.with_extension("audio.f32").exists(),
        "temporary audio removed"
    );

    let video = detect(
        &ffmpeg,
        &out,
        "-vf",
        "blackdetect=d=0.03:pix_th=0.10",
        "black_end:",
    );
    let audio_on = detect(
        &ffmpeg,
        &out,
        "-af",
        "silencedetect=n=-40dB:d=0.03",
        "silence_end:",
    );
    eprintln!("== replay: {}", out.display());
    eprintln!(
        "   streams: {}",
        probe_start_times(&out).trim().replace('\n', " ; ")
    );
    eprintln!("   video onsets {video:?}");
    eprintln!("   audio onsets {audio_on:?}");
    let offsets: Vec<f64> = video
        .iter()
        .zip(audio_on.iter())
        .take(EVENTS as usize)
        .map(|(v, a)| (a - v) * 1000.0)
        .collect();
    eprintln!("   audio - video (ms) {offsets:.1?}");
    assert_eq!(offsets.len(), EVENTS as usize, "every event detected");
    for ms in offsets {
        assert!(ms.abs() <= 1000.0 / f64::from(FPS) + 0.5, "{ms:.1} ms");
    }
}

/// The program-mix stream's exact ffmpeg arguments, written to a local FLV
/// file instead of an ingest: continuous tone and black frames through the
/// broadcast clock and `PacedEncoder`. Checks the codecs, the 44.1 kHz
/// AAC, matching durations and no gaps. Never touches a live ingest.
#[test]
#[ignore = "manual check of the program-mix stream output; needs ffmpeg; real time"]
fn av_sync_harness_stream_program_mix_to_file() {
    use crate::broadcast_audio::{BLOCK_FRAMES, BroadcastAudio};
    use crate::commands::stream::program_mix_output_args;
    use crate::paced_encoder::PacedEncoder;
    use chromaticity_audio::mixer::BroadcastMixer;
    use std::sync::Mutex;

    let ffmpeg = resolve_ffmpeg_binary().expect("ffmpeg");
    let black = still_jpeg(&ffmpeg, "black");
    let out = out_dir().join("stream.flv");
    let _ = std::fs::remove_file(&out);
    let audio = BroadcastAudio::new();
    let mixer = Mutex::new(BroadcastMixer::new(48_000));
    let encoder = PacedEncoder::start(
        &ffmpeg,
        30,
        &["-hide_banner".into(), "-loglevel".into(), "error".into()],
        &program_mix_output_args(&out.display().to_string(), 3000, 640, 360, 30),
        &audio,
        black,
    )
    .unwrap();
    let start = Instant::now();
    let mut input = vec![0.0_f32; BLOCK_FRAMES * 2];
    let mut output = vec![0.0_f32; BLOCK_FRAMES * 2];
    let mut block: u64 = 0;
    while start.elapsed() < Duration::from_secs(5) {
        if start.elapsed() >= Duration::from_millis(10 * block) {
            let n0 = block * BLOCK_FRAMES as u64;
            let samples: Vec<f32> = (0..BLOCK_FRAMES as u64)
                .flat_map(|i| {
                    let t = (n0 + i) as f64 / 48_000.0;
                    let v = (0.3 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as f32;
                    [v, v]
                })
                .collect();
            audio.tap.push(RATE, 2, &samples);
            audio.step(&mixer, &mut input, &mut output);
            block += 1;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    encoder.finish(Duration::from_secs(10)).unwrap();
    let streams = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name,sample_rate,width,height,duration",
            "-of",
            "compact",
        ])
        .arg(&out)
        .output()
        .unwrap();
    let streams = String::from_utf8_lossy(&streams.stdout).into_owned();
    eprintln!(
        "== stream: {}\n   {}",
        out.display(),
        streams.trim().replace('\n', " ; ")
    );
    assert!(streams.contains("codec_name=h264") && streams.contains("width=640"));
    assert!(streams.contains("codec_name=aac") && streams.contains("sample_rate=44100"));
    let runs = silent_runs(&ffmpeg, &out);
    eprintln!("   near-zero runs: {runs:?}");
    let end = probe_duration(&out);
    let gaps: Vec<_> = runs
        .iter()
        .filter(|(t, n)| *t > 0.1 && t + *n as f64 / 48_000.0 < end - 0.005)
        .collect();
    assert!(gaps.is_empty(), "gaps after the start: {gaps:?}");
}

/// The program-mix stream's control flow end to end against a closed
/// loopback RTMP port (nothing is published anywhere): start goes live,
/// the first frame starts the encoder, ffmpeg fails to connect and exits,
/// health polling surfaces the error with the stream key redacted, and
/// stop is prompt.
#[test]
#[ignore = "manual program-mix stream flow check; needs ffmpeg"]
fn stream_program_mix_flow_redacts_and_stops() {
    use crate::commands::stream::{
        get_stream_status_impl, push_stream_frame_impl, start_twitch_stream_impl,
        stop_twitch_stream_impl,
    };
    use crate::state::AppState;

    const KEY: &str = "live_test_key_DO_NOT_LEAK_9f3a";
    let ffmpeg = resolve_ffmpeg_binary().expect("ffmpeg");
    // A full-size test card so ffmpeg's 1 MB probe completes in a few frames.
    let card = Command::new(&ffmpeg)
        .args([
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1280x720",
            "-frames:v",
            "1",
            "-q:v",
            "2",
            "-f",
            "mjpeg",
            "pipe:1",
        ])
        .output()
        .unwrap()
        .stdout;
    assert!(card.len() > 50_000, "test card is {} bytes", card.len());

    let app = AppState::new();
    let status = start_twitch_stream_impl(
        &app,
        "rtmp://127.0.0.1:9/live".into(),
        KEY.into(),
        Some(3000),
        Some(640),
        Some(360),
        Some(30),
        Some("program-mix".into()),
    )
    .unwrap();
    assert!(status.is_live, "live before the first frame");
    assert_eq!(push_stream_frame_impl(&app, &card).unwrap(), 1);

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last_error = None;
    while Instant::now() < deadline {
        let _ = push_stream_frame_impl(&app, &card);
        let status = get_stream_status_impl(&app).unwrap();
        if status.last_error.is_some() {
            last_error = status.last_error;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let err = last_error.expect("ffmpeg should fail to reach the closed port");
    eprintln!("   surfaced error: {err}");
    assert!(!err.contains(KEY), "stream key leaked: {err}");
    assert!(!err.contains("DO_NOT_LEAK"), "key fragment leaked: {err}");
    let push_err = push_stream_frame_impl(&app, &card).unwrap_err();
    assert!(
        !push_err.contains("DO_NOT_LEAK"),
        "key leaked via push: {push_err}"
    );

    let stop_start = Instant::now();
    let stopped = stop_twitch_stream_impl(&app).unwrap();
    assert!(!stopped.is_live);
    assert!(
        stop_start.elapsed() < Duration::from_secs(3),
        "stop took {:?}",
        stop_start.elapsed()
    );
}
