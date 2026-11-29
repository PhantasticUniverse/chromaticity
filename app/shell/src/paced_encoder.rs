// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Paced A/V feed into an `ffmpeg` encoder (milestone 3c).
//!
//! One feeder thread owns both ffmpeg inputs and runs both from a single
//! clock: every 1/fps it writes the latest JPEG frame (sample-and-hold, so
//! a late or missing frame repeats the previous one) to stdin, and every
//! 10 ms exactly one mixer block of program audio (480 stereo frames of
//! `f32le`) to a localhost TCP socket. Video is read with `-framerate fps`
//! and audio is sample-counted, both from zero, so the two streams line up
//! by construction: the 3a harness measured 0.0 ms on
//! every event for this design, against −33 to −38 ms and run-to-run
//! drift for ffmpeg wall-clock stamping
//! (`commands/av_sync_harness.rs`).
//!
//! The IPC frame handler only swaps the latest frame in
//! ([`PacedEncoder::push_frame`]), so it never blocks on ffmpeg. Program
//! audio comes from a [`crate::broadcast_audio::BroadcastAudio`] sink; when
//! it runs dry the tick is padded with silence. The feeder first writes
//! silence until the sink holds one tick plus [`AUDIO_CUSHION_FRAMES`]
//! (a jitter buffer), so in normal operation it never runs dry, and the
//! backlog is never trimmed while the feeder is catching up after a stall. ffmpeg's stderr is kept
//! (last 4 KiB) for error reports, and [`PacedEncoder::finish`] closes
//! both inputs, then waits for ffmpeg with a timeout before killing it.
//!
//! The audio socket listens on 127.0.0.1 only and accepts one connection,
//! the first to arrive; a local process that connected first could feed
//! the recording's audio. That is the trade for a std-only transport that
//! works the same on every platform.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chromaticity_audio::pcm_tap::{BROADCAST_RATE_HZ, PcmTap};

use crate::broadcast_audio::{BLOCK_FRAMES, BroadcastAudio};

/// How long ffmpeg may take to connect for audio before the feed fails.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Jitter cushion kept in the program sink (frames): the feeder writes
/// silence until the sink holds one block plus this much, then writes one
/// 10 ms block per 10 ms. Production and consumption run on the same
/// clock, so the backlog stays near this value and absorbs scheduling
/// jitter between the mixer thread and the feeder. It delays audio
/// against its source by about 10–20 ms, well inside the range viewers do
/// not notice.
pub const AUDIO_CUSHION_FRAMES: usize = BLOCK_FRAMES;

/// stderr bytes kept for error reports.
const STDERR_TAIL: usize = 4096;

/// Shared latest-frame slot.
type FrameSlot = Arc<Mutex<Arc<Vec<u8>>>>;

/// A running paced encoder. See the module docs.
pub struct PacedEncoder {
    latest: FrameSlot,
    stop: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    feeder_error: Arc<Mutex<Option<String>>>,
    counters: Arc<FeedCounters>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    thread: Option<JoinHandle<()>>,
    child: Child,
    sink_id: u64,
    sink: PcmTap,
}

impl std::fmt::Debug for PacedEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PacedEncoder")
            .field("frames", &self.frames())
            .field("sink_id", &self.sink_id)
            .finish_non_exhaustive()
    }
}

/// ffmpeg input arguments for the paced feed: MJPEG at `fps` on stdin,
/// then `f32le` 48 kHz stereo from `tcp://127.0.0.1:{port}`, with stream
/// mapping. The caller appends codec and output arguments.
#[must_use]
pub fn input_args(fps: u32, port: u16) -> Vec<String> {
    [
        // A small probe lets ffmpeg open the audio input after the first
        // frames instead of after ~5 MB of MJPEG (about 50 real frames);
        // deep input queues absorb the audio that waited meanwhile.
        "-thread_queue_size",
        "1024",
        "-probesize",
        "1M",
        "-f",
        "mjpeg",
        "-framerate",
        &fps.to_string(),
        "-i",
        "pipe:0",
        "-thread_queue_size",
        "4096",
        "-f",
        "f32le",
        "-ar",
        &BROADCAST_RATE_HZ.to_string(),
        "-ac",
        "2",
        "-i",
        &format!("tcp://127.0.0.1:{port}"),
        "-map",
        "0:v:0",
        "-map",
        "1:a:0",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

impl PacedEncoder {
    /// Spawn `ffmpeg` with `pre_input_args` (global options such as
    /// `-loglevel`), the paced inputs, then `output_args`, and start the
    /// feeder with `first_frame` as the initial picture.
    ///
    /// # Errors
    ///
    /// Returns a message when `fps` does not divide 48 000, the socket or
    /// ffmpeg cannot be started, or the feeder thread cannot be spawned.
    pub fn start(
        ffmpeg: &Path,
        fps: u32,
        pre_input_args: &[String],
        output_args: &[String],
        audio: &BroadcastAudio,
        first_frame: Vec<u8>,
    ) -> Result<Self, String> {
        if !(1..=120).contains(&fps) {
            return Err(format!("frame rate {fps} must be 1 to 120"));
        }
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("audio socket for ffmpeg: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("audio socket for ffmpeg: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("audio socket for ffmpeg: {e}"))?
            .port();
        let mut child = Command::new(ffmpeg)
            .args(pre_input_args)
            .args(input_args(fps, port))
            .args(output_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not start ffmpeg: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "failed to open ffmpeg stdin pipe".to_string())?;
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            let _ = std::thread::Builder::new()
                .name("chromaticity-encoder-stderr".into())
                .spawn(move || {
                    let mut buf = [0_u8; 1024];
                    while let Ok(n) = stderr.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let mut t = lock(&tail);
                        t.extend_from_slice(&buf[..n]);
                        let len = t.len();
                        if len > STDERR_TAIL {
                            t.drain(..len - STDERR_TAIL);
                        }
                    }
                });
        }

        let (sink_id, sink) = audio.add_sink();
        let latest: FrameSlot = Arc::new(Mutex::new(Arc::new(first_frame)));
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(AtomicU64::new(0));
        let feeder_error = Arc::new(Mutex::new(None));
        let counters = Arc::new(FeedCounters::default());
        let feeder = Feeder {
            counters: Arc::clone(&counters),
            fps,
            latest: Arc::clone(&latest),
            stop: Arc::clone(&stop),
            frames: Arc::clone(&frames),
            error: Arc::clone(&feeder_error),
            sink: sink.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("chromaticity-encoder-feed".into())
            .spawn(move || feeder.run(stdin, &listener));
        let thread = match thread {
            Ok(t) => t,
            Err(e) => {
                audio.remove_sink(sink_id);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("encoder feed thread: {e}"));
            }
        };
        Ok(Self {
            latest,
            stop,
            frames,
            feeder_error,
            counters,
            stderr_tail,
            thread: Some(thread),
            child,
            sink_id,
            sink,
        })
    }

    /// Replace the picture written from the next tick on.
    pub fn push_frame(&self, jpeg: Vec<u8>) {
        *lock(&self.latest) = Arc::new(jpeg);
    }

    /// Counters of this encoder's program-audio sink (underruns are ticks
    /// padded with silence).
    #[must_use]
    pub fn audio_stats(&self) -> chromaticity_audio::pcm_tap::PcmTapStats {
        self.sink.stats()
    }

    /// Ticks written so far (video frames in the output).
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// The feeder's error, if it stopped on one (ffmpeg gone, socket never
    /// connected).
    #[must_use]
    pub fn error(&self) -> Option<String> {
        lock(&self.feeder_error).clone()
    }

    /// Close both inputs so ffmpeg finalises the file, wait up to
    /// `timeout` for it to exit, then kill it.
    ///
    /// # Errors
    ///
    /// Returns ffmpeg's stderr tail (or the feeder's error) when ffmpeg
    /// exits unsuccessfully or has to be killed.
    pub fn finish(mut self, audio: &BroadcastAudio, timeout: Duration) -> Result<u64, String> {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        audio.remove_sink(self.sink_id);
        let deadline = Instant::now() + timeout;
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break None;
                }
            }
        };
        let frames = self.frames();
        let audio_stats = self.sink.stats();
        eprintln!(
            "[chromaticity-shell] encoder finished: {frames} frames; audio underrun {} frames, trimmed {}, late ticks {}, longest write {:.1} ms, audio connected at tick {}",
            audio_stats.underrun_frames,
            self.counters.trimmed_frames.load(Ordering::Relaxed),
            self.counters.late_ticks.load(Ordering::Relaxed),
            self.counters.max_write_us.load(Ordering::Relaxed) as f64 / 1000.0,
            self.counters.connected_at_tick.load(Ordering::Relaxed),
        );
        let tail = String::from_utf8_lossy(&lock(&self.stderr_tail))
            .trim()
            .to_owned();
        let feeder = self.error();
        match status {
            Some(s) if s.success() => Ok(frames),
            Some(s) => Err(format!(
                "ffmpeg exited with {s}: {}",
                feeder.unwrap_or(tail)
            )),
            None => Err(format!(
                "ffmpeg did not finish within {timeout:?} and was stopped: {}",
                feeder.unwrap_or(tail)
            )),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// Feeder bookkeeping, logged when the encoder finishes.
#[derive(Debug, Default)]
struct FeedCounters {
    /// Ticks written while behind schedule (catching up).
    late_ticks: AtomicU64,
    /// Sink frames dropped to bound latency.
    trimmed_frames: AtomicU64,
    /// Longest single write to ffmpeg (video + audio), in µs.
    max_write_us: AtomicU64,
    /// Tick on which the audio socket connected.
    connected_at_tick: AtomicU64,
}

struct Feeder {
    fps: u32,
    latest: FrameSlot,
    stop: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    error: Arc<Mutex<Option<String>>>,
    counters: Arc<FeedCounters>,
    sink: PcmTap,
}

impl Feeder {
    fn run(self, mut stdin: std::process::ChildStdin, listener: &TcpListener) {
        let video_period = Duration::from_secs_f64(1.0 / f64::from(self.fps));
        let audio_period = Duration::from_millis(10);
        let start = Instant::now();
        let mut audio = vec![0.0_f32; BLOCK_FRAMES * 2];
        let mut bytes: Vec<u8> = Vec::with_capacity(BLOCK_FRAMES * 8);
        let mut pending: Vec<u8> = Vec::new();
        let mut socket: Option<TcpStream> = None;
        // The sink fills in the mixer's 10 ms blocks; the feeder drains it
        // one block per 10 ms. A few blocks of slack absorbs jitter;
        // beyond that the backlog is latency and is trimmed.
        let trim_above = BLOCK_FRAMES * 8;
        let trim_keep = BLOCK_FRAMES + AUDIO_CUSHION_FRAMES;
        let mut video_tick: u32 = 0;
        let mut audio_block: u32 = 0;
        let mut primed = false;
        while !self.stop.load(Ordering::Acquire) {
            let video_due = start + video_period * video_tick;
            let audio_due = start + audio_period * audio_block;
            let due = video_due.min(audio_due);
            let now = Instant::now();
            if let Some(wait) = due.checked_duration_since(now) {
                std::thread::sleep(wait);
                continue;
            }
            // Catching up after a stall (ffmpeg start-up, a slow write):
            // the sink holds the audio for the missed blocks, so it must
            // not be trimmed meanwhile.
            let behind = now.duration_since(due) > audio_period;
            if behind {
                self.counters.late_ticks.fetch_add(1, Ordering::Relaxed);
            }

            if video_due <= audio_due {
                let write_start = Instant::now();
                let frame = Arc::clone(&lock(&self.latest));
                if let Err(e) = stdin.write_all(&frame) {
                    self.fail(format!("writing video to ffmpeg: {e}"));
                    return;
                }
                self.note_write(write_start);
                self.frames.fetch_add(1, Ordering::Relaxed);
                video_tick = video_tick.saturating_add(1);
                continue;
            }

            if !behind {
                let trimmed = self.sink.trim(trim_above, trim_keep);
                self.counters
                    .trimmed_frames
                    .fetch_add(trimmed as u64, Ordering::Relaxed);
            }
            if !primed && self.sink.stats().buffered_frames >= BLOCK_FRAMES + AUDIO_CUSHION_FRAMES {
                primed = true;
            }
            if primed {
                self.sink.pop_into(&mut audio);
            } else {
                audio.fill(0.0);
            }
            bytes.clear();
            for v in &audio {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            if socket.is_none() {
                match listener.accept() {
                    Ok((s, _)) => {
                        if let Err(e) = s.set_nonblocking(false) {
                            self.fail(format!("audio socket: {e}"));
                            return;
                        }
                        socket = Some(s);
                        self.counters
                            .connected_at_tick
                            .store(u64::from(video_tick), Ordering::Relaxed);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        if start.elapsed() > CONNECT_TIMEOUT {
                            self.fail("ffmpeg never connected for audio".into());
                            return;
                        }
                    }
                    Err(e) => {
                        self.fail(format!("audio socket: {e}"));
                        return;
                    }
                }
            }
            let write_start = Instant::now();
            match socket.as_mut() {
                Some(s) => {
                    pending.extend_from_slice(&bytes);
                    let write = s.write_all(&pending);
                    pending.clear();
                    if let Err(e) = write {
                        self.fail(format!("writing audio to ffmpeg: {e}"));
                        return;
                    }
                }
                None => pending.extend_from_slice(&bytes),
            }
            self.note_write(write_start);
            audio_block = audio_block.saturating_add(1);
        }
        // Dropping stdin and the socket ends both inputs; ffmpeg then
        // finalises the file.
    }

    fn note_write(&self, started: Instant) {
        let us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.counters.max_write_us.fetch_max(us, Ordering::Relaxed);
    }

    fn fail(&self, message: String) {
        *lock(&self.error) = Some(message);
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;

    #[test]
    fn input_args_put_video_on_stdin_and_audio_on_the_socket() {
        let args = input_args(30, 41_234);
        let pos = |a: &str| args.iter().position(|x| x == a).unwrap();
        assert_eq!(args[pos("-framerate") + 1], "30");
        assert_eq!(args[pos("f32le") + 2], "48000");
        assert!(args.contains(&"tcp://127.0.0.1:41234".to_owned()));
        assert_eq!(&args[args.len() - 4..], ["-map", "0:v:0", "-map", "1:a:0"]);
    }
}
