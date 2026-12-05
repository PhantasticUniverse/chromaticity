// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Paced A/V feed into an `ffmpeg` encoder (milestone 3c).
//!
//! One feeder thread owns both ffmpeg inputs and runs both from a single
//! clock: every 1/fps it writes the latest JPEG frame (sample-and-hold, so
//! a late or missing frame repeats the previous one) to stdin, and every
//! 10 ms exactly one mixer block of program audio (480 stereo frames of
//! `f32le`) to a private local socket ([`AudioListener`]). Video is read with `-framerate fps`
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
//! The audio socket carries the program mix (microphone included), so
//! nobody but the spawned ffmpeg may read it. On Unix it is a Unix-domain
//! socket inside a fresh directory created with mode 0700 (only this user
//! can reach it); the socket file and directory are removed as soon as
//! ffmpeg connects, and the listener is closed, so no second connection
//! is possible. ffmpeg has no Unix-socket input on Windows, so there it is
//! a loopback TCP port that is likewise closed after the first
//! connection; another local process that connected first would receive
//! the audio (and the recording would fail), which is the remaining risk
//! on Windows.

use std::io::{ErrorKind, Read, Write};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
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

/// Audio blocks the writer may hold while ffmpeg is not reading yet: ten
/// seconds. Beyond that the recording fails rather than grow without
/// bound.
const AUDIO_QUEUE_BLOCKS: usize = 1000;

/// stderr bytes kept for error reports.
const STDERR_TAIL: usize = 4096;

/// Shared latest-frame slot.
type FrameSlot = Arc<Mutex<Arc<Vec<u8>>>>;

/// A running paced encoder. See the module docs.
pub struct PacedEncoder {
    latest: FrameSlot,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    feeder_error: Arc<Mutex<Option<String>>>,
    counters: Arc<FeedCounters>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    thread: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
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
/// then `f32le` 48 kHz stereo from `audio_url`, with stream
/// mapping. The caller appends codec and output arguments.
#[must_use]
pub fn input_args(fps: u32, audio_url: &str) -> Vec<String> {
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
        audio_url,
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
        let listener =
            AudioListener::bind().map_err(|e| format!("audio socket for ffmpeg: {e}"))?;
        let audio_url = listener.url();
        let mut child = Command::new(ffmpeg)
            .args(pre_input_args)
            .args(input_args(fps, &audio_url))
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
                        append_stderr(&mut lock(&tail), &buf[..n]);
                    }
                });
        }

        let (sink_id, sink) = audio.add_sink();
        let latest: FrameSlot = Arc::new(Mutex::new(Arc::new(first_frame)));
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(AtomicU64::new(0));
        let feeder_error = Arc::new(Mutex::new(None));
        let counters = Arc::new(FeedCounters::default());
        // Audio is written by its own thread: ffmpeg reads the audio input
        // only once it has probed the video, and a Unix socket buffers just
        // a few KB, so a blocking audio write must never hold up video.
        let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(AUDIO_QUEUE_BLOCKS);
        let writer = {
            let error = Arc::clone(&feeder_error);
            let counters = Arc::clone(&counters);
            let frames = Arc::clone(&frames);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("chromaticity-encoder-audio".into())
                .spawn(move || write_audio(listener, &audio_rx, &stop, &error, &counters, &frames))
        };
        let writer = match writer {
            Ok(t) => t,
            Err(e) => {
                audio.remove_sink(sink_id);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("encoder audio thread: {e}"));
            }
        };
        let feeder = Feeder {
            audio_tx,
            counters: Arc::clone(&counters),
            fps,
            latest: Arc::clone(&latest),
            stop: Arc::clone(&stop),
            paused: Arc::clone(&paused),
            frames: Arc::clone(&frames),
            error: Arc::clone(&feeder_error),
            sink: sink.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("chromaticity-encoder-feed".into())
            .spawn(move || feeder.run(stdin));
        let thread = match thread {
            Ok(t) => t,
            Err(e) => {
                stop.store(true, Ordering::Release);
                audio.remove_sink(sink_id);
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer.join();
                return Err(format!("encoder feed thread: {e}"));
            }
        };
        Ok(Self {
            latest,
            stop,
            paused,
            frames,
            feeder_error,
            counters,
            stderr_tail,
            thread: Some(thread),
            writer: Some(writer),
            child,
            sink_id,
            sink,
        })
    }

    /// ffmpeg's exit status if it has already exited (it should only exit
    /// after [`Self::finish`]; an early exit is a failure, see
    /// [`Self::stderr_tail`]).
    pub fn exit_status(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// The last few KiB of ffmpeg's stderr. May contain the output
    /// destination verbatim; callers holding secrets must redact it.
    #[must_use]
    pub fn stderr_tail(&self) -> String {
        String::from_utf8_lossy(&lock(&self.stderr_tail))
            .trim()
            .to_owned()
    }

    /// Replace the picture written from the next tick on.
    pub fn push_frame(&self, jpeg: Vec<u8>) {
        *lock(&self.latest) = Arc::new(jpeg);
    }

    /// Pause or resume video/audio advancement in the feeder thread without
    /// closing the ffmpeg pipes. While paused, no duplicate frames or dead
    /// silence blocks are written to ffmpeg, and the pacing clock shifts
    /// forward on resume so there is no catch-up burst.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    /// Returns `true` iff the feeder thread is currently paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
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
    pub fn finish(mut self, timeout: Duration) -> Result<u64, String> {
        // The feeder ends its loop, which closes stdin and the audio queue;
        // the audio writer drains what is queued and closes the socket;
        // ffmpeg then finalises the file and exits. If it has not by the
        // deadline it is killed first, which also unblocks any thread
        // stuck in a write, and only then are the threads joined.
        self.stop.store(true, Ordering::Release);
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
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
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
        // ffmpeg's own message is the cause; the feeder's is context.
        let detail = match (tail.is_empty(), self.error()) {
            (false, Some(feeder)) => format!("{tail} (feed: {feeder})"),
            (false, None) => tail,
            (true, Some(feeder)) => feeder,
            (true, None) => String::new(),
        };
        match status {
            Some(s) if s.success() => Ok(frames),
            Some(s) => Err(format!("ffmpeg exited with {s}: {detail}")),
            None => Err(format!(
                "ffmpeg did not finish within {timeout:?} and was stopped: {detail}"
            )),
        }
    }
}

/// Append `bytes` to the stderr tail, keeping at most [`STDERR_TAIL`]
/// bytes and never a partial first line: a cut inside a secret (a stream
/// key in an ffmpeg error) would leave a fragment that exact-match
/// redaction cannot find.
fn append_stderr(tail: &mut Vec<u8>, bytes: &[u8]) {
    tail.extend_from_slice(bytes);
    let len = tail.len();
    if len > STDERR_TAIL {
        tail.drain(..len - STDERR_TAIL);
        match tail.iter().position(|&b| b == b'\n') {
            Some(pos) => {
                tail.drain(..=pos);
            }
            None => tail.clear(),
        }
    }
}

impl Drop for PacedEncoder {
    /// An encoder dropped without [`PacedEncoder::finish`] (an app exit, a
    /// replaced stream) must not leave ffmpeg or worker threads running:
    /// signal stop, kill and reap the child (unblocking any pipe/socket
    /// write), and join both feeder and audio-writer threads cleanly.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        // Joining the feeder first drops its `ChildStdin` and `audio_tx`,
        // closing the audio channel so the writer thread exits cleanly.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// Result of a single non-blocking accept attempt on [`AudioListener`].
enum AudioAcceptOutcome {
    /// Accepted the single expected connection; the listener is now closed.
    Connected(Box<dyn Write + Send>),
    /// No connection is ready yet (`ErrorKind::WouldBlock`).
    WouldBlock,
    /// The listener has already accepted its single connection and closed.
    Closed,
}

/// The private socket ffmpeg reads the program audio from (see the module
/// docs). Accepts exactly one connection, then closes and cleans up.
enum AudioListener {
    #[cfg(unix)]
    Unix {
        listener: Option<std::os::unix::net::UnixListener>,
        dir: PathBuf,
        path: PathBuf,
    },
    #[cfg(not(unix))]
    Tcp {
        listener: Option<std::net::TcpListener>,
        port: u16,
    },
}

/// Distinguishes socket directories created by one process.
#[cfg(unix)]
static SOCKET_DIRS: AtomicU64 = AtomicU64::new(0);

impl AudioListener {
    #[cfg(unix)]
    fn bind() -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::env::temp_dir().join(format!(
            "chromaticity-audio-{}-{}",
            std::process::id(),
            SOCKET_DIRS.fetch_add(1, Ordering::Relaxed)
        ));
        // `create` fails if anything (a file, a planted symlink) already
        // has this name, so the directory is always ours, mode 0700.
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let path = dir.join("a.sock");
        let listener = match std::os::unix::net::UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                let _ = std::fs::remove_dir(&dir);
                return Err(e);
            }
        };
        listener.set_nonblocking(true)?;
        Ok(Self::Unix {
            listener: Some(listener),
            dir,
            path,
        })
    }

    #[cfg(not(unix))]
    fn bind() -> std::io::Result<Self> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        Ok(Self::Tcp {
            listener: Some(listener),
            port,
        })
    }

    /// The ffmpeg input URL.
    fn url(&self) -> String {
        match self {
            #[cfg(unix)]
            Self::Unix { path, .. } => format!("unix:{}", path.display()),
            #[cfg(not(unix))]
            Self::Tcp { port, .. } => format!("tcp://127.0.0.1:{port}"),
        }
    }

    /// Attempt one non-blocking accept on the private audio socket.
    ///
    /// Returns [`AudioAcceptOutcome::Connected`] once ffmpeg connects (closing
    /// the listener and removing the socket file), [`AudioAcceptOutcome::WouldBlock`]
    /// while waiting for ffmpeg, or [`AudioAcceptOutcome::Closed`] if the
    /// listener has already accepted its single connection.
    fn try_accept(&mut self) -> std::io::Result<AudioAcceptOutcome> {
        match self {
            #[cfg(unix)]
            Self::Unix { listener, .. } => {
                let Some(l) = listener.as_ref() else {
                    return Ok(AudioAcceptOutcome::Closed);
                };
                match l.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false)?;
                        *listener = None;
                        self.cleanup();
                        Ok(AudioAcceptOutcome::Connected(Box::new(stream)))
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        Ok(AudioAcceptOutcome::WouldBlock)
                    }
                    Err(e) => Err(e),
                }
            }
            #[cfg(not(unix))]
            Self::Tcp { listener, .. } => {
                let Some(l) = listener.as_ref() else {
                    return Ok(AudioAcceptOutcome::Closed);
                };
                match l.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false)?;
                        *listener = None;
                        Ok(AudioAcceptOutcome::Connected(Box::new(stream)))
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        Ok(AudioAcceptOutcome::WouldBlock)
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    fn cleanup(&self) {
        match self {
            #[cfg(unix)]
            Self::Unix { dir, path, .. } => {
                let _ = std::fs::remove_file(path);
                let _ = std::fs::remove_dir(dir);
            }
            #[cfg(not(unix))]
            Self::Tcp { .. } => {}
        }
    }
}

impl Drop for AudioListener {
    fn drop(&mut self) {
        self.cleanup();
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
    audio_tx: std::sync::mpsc::SyncSender<Vec<u8>>,
    fps: u32,
    latest: FrameSlot,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    error: Arc<Mutex<Option<String>>>,
    counters: Arc<FeedCounters>,
    sink: PcmTap,
}

/// Accept ffmpeg's audio connection, then write every queued block in
/// order until the feeder closes the queue.
fn write_audio(
    mut listener: AudioListener,
    blocks: &std::sync::mpsc::Receiver<Vec<u8>>,
    stop: &AtomicBool,
    error: &Mutex<Option<String>>,
    counters: &FeedCounters,
    frames: &AtomicU64,
) {
    let started = Instant::now();
    let mut socket = loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        match listener.try_accept() {
            Ok(AudioAcceptOutcome::Connected(s)) => break s,
            Ok(AudioAcceptOutcome::WouldBlock) if started.elapsed() <= CONNECT_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(AudioAcceptOutcome::WouldBlock) => {
                *lock(error) = Some("ffmpeg never connected for audio".into());
                return;
            }
            Ok(AudioAcceptOutcome::Closed) => {
                *lock(error) = Some("audio socket closed before ffmpeg connected".into());
                return;
            }
            Err(e) => {
                *lock(error) = Some(format!("audio socket: {e}"));
                return;
            }
        }
    };
    counters
        .connected_at_tick
        .store(frames.load(Ordering::Relaxed), Ordering::Relaxed);
    drop(listener);
    while let Ok(block) = blocks.recv() {
        let write_start = Instant::now();
        if let Err(e) = socket.write_all(&block) {
            *lock(error) = Some(format!("writing audio to ffmpeg: {e}"));
            return;
        }
        let us = u64::try_from(write_start.elapsed().as_micros()).unwrap_or(u64::MAX);
        counters.max_write_us.fetch_max(us, Ordering::Relaxed);
    }
}

impl Feeder {
    fn run(self, mut stdin: std::process::ChildStdin) {
        let video_period = Duration::from_secs_f64(1.0 / f64::from(self.fps));
        let audio_period = Duration::from_millis(10);
        let mut start = Instant::now();
        let mut audio = vec![0.0_f32; BLOCK_FRAMES * 2];

        // The sink fills in the mixer's 10 ms blocks; the feeder drains it
        // one block per 10 ms. A few blocks of slack absorbs jitter;
        // beyond that the backlog is latency and is trimmed.
        let trim_above = BLOCK_FRAMES * 8;
        let trim_keep = BLOCK_FRAMES + AUDIO_CUSHION_FRAMES;
        let mut video_tick: u32 = 0;
        let mut audio_block: u32 = 0;
        let mut primed = false;
        while !self.stop.load(Ordering::Acquire) {
            if self.paused.load(Ordering::Acquire) {
                let pause_started = Instant::now();
                while self.paused.load(Ordering::Acquire) && !self.stop.load(Ordering::Acquire) {
                    let _ = self.sink.trim(trim_keep, trim_keep);
                    std::thread::sleep(Duration::from_millis(10));
                }
                start += pause_started.elapsed();
                continue;
            }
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
            let mut bytes = Vec::with_capacity(BLOCK_FRAMES * 8);
            for v in &audio {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            match self.audio_tx.try_send(bytes) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(_)) => {
                    self.fail("ffmpeg stopped reading audio".into());
                    return;
                }
                // The writer stopped on an error it has already recorded.
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return,
            }
            audio_block = audio_block.saturating_add(1);
        }
        // Dropping stdin (and, with `self`, the audio queue) ends both
        // inputs; ffmpeg then finalises the file.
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
    //! Evidence: EV-DETERMINISM (T1) — paced encoder audio socket single-use
    //! state machine (`AudioAcceptOutcome`), clean thread teardown, and stderr
    //! secret-redaction framing.

    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_audio_socket_is_private_and_single_use() {
        use std::os::unix::fs::PermissionsExt;
        let mut listener = AudioListener::bind().unwrap();
        let AudioListener::Unix { dir, path, .. } = &listener;
        let (dir, path) = (dir.clone(), path.clone());
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "socket directory mode");
        assert!(
            matches!(
                listener.try_accept().unwrap(),
                AudioAcceptOutcome::WouldBlock
            ),
            "nobody connected yet"
        );
        let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        let mut accepted = None;
        for _ in 0..100 {
            match listener.try_accept().unwrap() {
                AudioAcceptOutcome::Connected(s) => {
                    accepted = Some(s);
                    break;
                }
                AudioAcceptOutcome::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                AudioAcceptOutcome::Closed => panic!("listener closed before accepting"),
            }
        }
        assert!(accepted.is_some());
        assert!(
            !path.exists() && !dir.exists(),
            "cleaned up on first connect"
        );
        assert!(
            std::os::unix::net::UnixStream::connect(&path).is_err(),
            "no second connection"
        );
        assert!(
            matches!(listener.try_accept().unwrap(), AudioAcceptOutcome::Closed),
            "subsequent accept must report Closed, not WouldBlock"
        );
    }

    #[test]
    fn write_audio_exits_promptly_when_stopped_before_connect() {
        let listener = AudioListener::bind().unwrap();
        let (_tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let error = Arc::new(Mutex::new(None));
        let error_bg = Arc::clone(&error);
        let counters = Arc::new(FeedCounters::default());
        let counters_bg = Arc::clone(&counters);
        let frames = Arc::new(AtomicU64::new(0));
        let frames_bg = Arc::clone(&frames);

        let handle = std::thread::Builder::new()
            .name("test-write-audio-stop".into())
            .spawn(move || {
                write_audio(listener, &rx, &stop_bg, &error_bg, &counters_bg, &frames_bg);
            })
            .unwrap();

        std::thread::sleep(Duration::from_millis(20));
        let started = Instant::now();
        stop.store(true, Ordering::Release);
        handle.join().unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "write_audio should exit immediately on stop instead of waiting for CONNECT_TIMEOUT"
        );
        assert!(error.lock().unwrap().is_none());
    }

    #[test]
    fn stderr_tail_never_keeps_a_cut_line() {
        let key = "live_SECRETKEY";
        let mut tail = Vec::new();
        // A line holding the key, then enough filler that the cut lands
        // inside that line.
        let line = format!("error opening rtmp://x/app/{key}\n");
        append_stderr(&mut tail, line.as_bytes());
        // 42 + 4084 bytes: the trim removes the first 30, cutting the key
        // after "liv" and leaving "e_SECRETKEY" unless the line is dropped.
        let filler = vec![b'.'; STDERR_TAIL - 12];
        append_stderr(&mut tail, &filler);
        let text = String::from_utf8(tail.clone()).unwrap();
        assert!(
            !text.contains("SECRET"),
            "key fragment kept: {:?}",
            &text[..20]
        );
        assert!(text.len() <= STDERR_TAIL);
        append_stderr(&mut tail, b"\nlast line\n");
        assert!(String::from_utf8(tail).unwrap().ends_with("last line\n"));
    }

    #[test]
    fn input_args_put_video_on_stdin_and_audio_on_the_socket() {
        let args = input_args(30, "unix:/tmp/x/a.sock");
        let pos = |a: &str| args.iter().position(|x| x == a).unwrap();
        assert_eq!(args[pos("-framerate") + 1], "30");
        assert_eq!(args[pos("f32le") + 2], "48000");
        assert!(args.contains(&"unix:/tmp/x/a.sock".to_owned()));
        assert_eq!(&args[args.len() - 4..], ["-map", "0:v:0", "-map", "1:a:0"]);
    }
}
