// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Live RTMPS/RTMP/SRT broadcast publisher IPC handlers with optional
//! single-encode multi-destination simulcast (`-f tee`).
//!
//! Exposes [`start_twitch_stream`], [`start_twitch_stream_detailed`],
//! [`stop_twitch_stream`], [`get_stream_status`], and [`push_stream_frame`]
//! backed by [`chromaticity_runtime::broadcast_stream`] (`StreamProtocol`,
//! `StreamSecretKey`, `StreamEndpointConfig`, `BroadcastStreamer`,
//! `StreamState`) and an external `ffmpeg` child process managed on
//! [`AppState`] via [`TwitchStreamProcess`].
//!
//! On macOS, hardware-accelerated `h264_videotoolbox` is selected; non-macOS
//! targets fall back to `libx264`. No GPL libraries are linked into the Rust
//! binary. Every error message, log line, and status DTO is scrubbed through
//! [`StreamSecretKey::redact_in_text`] and [`redact_url_secrets`] so stream
//! keys, SRT passphrases, and SRT stream IDs can never leak.

#![forbid(unsafe_code)]

use crate::state::AppState;
use chromaticity_runtime::broadcast_stream::{
    BroadcastStreamer, MIN_ALLOWED_BITRATE_KBPS, REDACTED_SECRET_PLACEHOLDER, ReconnectWatchdog,
    StreamEndpointConfig, StreamProtocol, StreamSecretKey,
};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::State;

/// Default Twitch RTMPS ingest URL displayed when idle.
pub const DEFAULT_TWITCH_INGEST_URL: &str = "rtmps://live.twitch.tv/app";

/// Default steady-state broadcast video bitrate in kbps (6 Mbps).
pub const DEFAULT_STREAM_BITRATE_KBPS: u32 = 6_000;

/// Default broadcast output width in pixels.
pub const DEFAULT_STREAM_WIDTH: u32 = 1280;

/// Default broadcast output height in pixels.
pub const DEFAULT_STREAM_HEIGHT: u32 = 720;

/// Default broadcast frame rate in frames per second.
pub const DEFAULT_STREAM_FPS: u32 = 30;

/// Maximum permitted broadcast width in pixels (8K UHD).
const MAX_STREAM_WIDTH: u32 = 7_680;

/// Maximum permitted broadcast height in pixels (8K UHD).
const MAX_STREAM_HEIGHT: u32 = 4_320;

/// Maximum permitted broadcast frame rate.
const MAX_STREAM_FPS: u32 = 120;

/// Maximum bytes retained from `ffmpeg` stderr for redacted error diagnostics.
const MAX_STDERR_CAPTURE_BYTES: usize = 4_096;

/// Maximum permitted length for an optional `avfoundation` audio device identifier.
const MAX_AUDIO_DEVICE_LEN: usize = 64;

/// Maximum number of additional simulcast destinations permitted alongside the primary target.
pub const MAX_SIMULCAST_TARGETS: usize = 3;

/// Supported ingest transport protocols for live streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestProtocol {
    /// TLS-encrypted RTMP (`rtmps://`, FLV muxer).
    Rtmps,
    /// Plain RTMP (`rtmp://`, FLV muxer).
    Rtmp,
    /// Secure Reliable Transport (`srt://`, MPEG-TS muxer).
    Srt,
}

impl IngestProtocol {
    /// Stable lowercase protocol label exposed in [`StreamStatusDto::protocol`].
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rtmps => "rtmps",
            Self::Rtmp => "rtmp",
            Self::Srt => "srt",
        }
    }

    /// `ffmpeg` output container muxer required for this protocol.
    #[must_use]
    pub const fn ffmpeg_muxer(self) -> &'static str {
        match self {
            Self::Rtmps | Self::Rtmp => "flv",
            Self::Srt => "mpegts",
        }
    }

    /// Canonical URL scheme prefix for this protocol.
    #[must_use]
    pub const fn scheme_prefix(self) -> &'static str {
        match self {
            Self::Rtmps => "rtmps://",
            Self::Rtmp => "rtmp://",
            Self::Srt => "srt://",
        }
    }
}

/// Validated broadcast destination (primary or simulcast target).
///
/// Intentionally omits `Serialize` and redacts credentials in [`core::fmt::Debug`]
/// so stream keys, SRT passphrases, and SRT stream IDs never leak into logs.
#[derive(Clone, PartialEq, Eq)]
pub struct StreamDestination {
    /// Validated ingest protocol (`rtmps`, `rtmp`, or `srt`).
    pub protocol: IngestProtocol,
    /// Full validated destination URL (including credentials for `ffmpeg`).
    pub url: String,
}

impl StreamDestination {
    /// Returns the `ffmpeg` muxer name (`"flv"` or `"mpegts"`) for this destination.
    #[must_use]
    pub const fn ffmpeg_muxer(&self) -> &'static str {
        self.protocol.ffmpeg_muxer()
    }

    /// Returns a credential-redacted representation of this destination URL.
    #[must_use]
    pub fn redacted_url(&self) -> String {
        let mut redacted = redact_url_secrets(&self.url);
        if matches!(self.protocol, IngestProtocol::Rtmp | IngestProtocol::Rtmps) {
            if let Some(token) = extract_rtmp_trailing_key(&self.url) {
                redacted = redacted.replace(token, REDACTED_SECRET_PLACEHOLDER);
            }
        }
        redacted
    }
}

impl core::fmt::Debug for StreamDestination {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StreamDestination")
            .field("protocol", &self.protocol)
            .field("url", &self.redacted_url())
            .finish()
    }
}

/// Characters forbidden in stream URLs and stream keys to prevent shell
/// metacharacter injection and `ffmpeg` `-f tee` delimiter/option injection.
fn is_forbidden_stream_char(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(
            ch,
            '|' | ';' | '`' | '$' | '(' | ')' | '<' | '>' | '\\' | '"' | '\'' | '[' | ']'
        )
}

/// Strictly validates an ingest or simulcast URL.
///
/// Accepts only `rtmps://`, `rtmp://`, and `srt://` with a non-empty host
/// (and valid non-zero port if `:port` is present) and rejects whitespace,
/// ASCII control characters, and shell/`tee` metacharacters.
pub fn validate_stream_url(raw: &str) -> Result<(IngestProtocol, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("broadcast ingest URL must not be empty".to_owned());
    }
    if trimmed.chars().any(is_forbidden_stream_char) {
        return Err(
            "broadcast ingest URL contains forbidden whitespace, control, or shell characters"
                .to_owned(),
        );
    }

    let (protocol, after_scheme) = if let Some(rest) = trimmed.strip_prefix("rtmps://") {
        (IngestProtocol::Rtmps, rest)
    } else if let Some(rest) = trimmed.strip_prefix("rtmp://") {
        (IngestProtocol::Rtmp, rest)
    } else if let Some(rest) = trimmed.strip_prefix("srt://") {
        (IngestProtocol::Srt, rest)
    } else {
        return Err(
            "unsupported stream URL scheme (expected rtmps://, rtmp://, or srt://)".to_owned(),
        );
    };

    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let (host, port_opt) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    if host.is_empty() {
        return Err("broadcast ingest URL must include a non-empty host".to_owned());
    }
    if let Some(port_str) = port_opt {
        let port: u16 = port_str
            .parse()
            .map_err(|_| "broadcast ingest URL contains an invalid port number".to_owned())?;
        if port == 0 {
            return Err("broadcast ingest URL port must be non-zero".to_owned());
        }
    }

    Ok((protocol, trimmed.to_owned()))
}

/// Sensitive query parameter keys redacted in SRT/RTMP URLs and diagnostics.
const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "passphrase",
    "streamid",
    "key",
    "token",
    "secret",
    "password",
    "auth",
];

/// Scrubs sensitive URL credentials (SRT `passphrase=...`, `streamid=...`,
/// `token=...`, `secret=...`, `key=...`, `password=...`, `auth=...`, and
/// `scheme://user:pass@host` userinfo) from arbitrary text or URLs.
#[must_use]
pub fn redact_url_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Redact `scheme://userinfo@host` credentials when present.
        let scheme_len = if text[i..].starts_with("rtmps://") {
            Some(8)
        } else if text[i..].starts_with("rtmp://") {
            Some(7)
        } else if text[i..].starts_with("srt://") {
            Some(6)
        } else {
            None
        };
        if let Some(slen) = scheme_len {
            let after = i + slen;
            let auth_end = text[after..]
                .find(|c: char| {
                    matches!(c, '/' | '?' | '#' | '|' | '"' | '\'') || c.is_whitespace()
                })
                .map_or(bytes.len(), |offset| after + offset);
            if let Some(at_rel) = text[after..auth_end].rfind('@') {
                out.push_str(&text[i..after]);
                out.push_str(REDACTED_SECRET_PLACEHOLDER);
                out.push('@');
                i = after + at_rel + 1;
                continue;
            }
        }

        // Redact sensitive query parameter values after `?` or `&`.
        if matches!(bytes[i], b'?' | b'&') {
            out.push(bytes[i] as char);
            i += 1;
            let rest = &text[i..];
            let mut matched_key_len: Option<usize> = None;
            for key in SENSITIVE_QUERY_KEYS {
                let klen = key.len();
                if rest.len() > klen
                    && rest.is_char_boundary(klen)
                    && rest[..klen].eq_ignore_ascii_case(key)
                    && rest.as_bytes()[klen] == b'='
                {
                    matched_key_len = Some(klen + 1);
                    break;
                }
            }
            if let Some(kv_prefix_len) = matched_key_len {
                out.push_str(&rest[..kv_prefix_len]);
                i += kv_prefix_len;
                let val_start = i;
                while i < bytes.len() {
                    let b = bytes[i];
                    if matches!(b, b'&' | b'|' | b'"' | b'\'' | b')' | b']')
                        || b.is_ascii_whitespace()
                    {
                        break;
                    }
                    // Stop before `": "` diagnostic suffix (e.g. `url: I/O error`).
                    if b == b':' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_whitespace() {
                        break;
                    }
                    i += 1;
                }
                if i > val_start {
                    out.push_str(REDACTED_SECRET_PLACEHOLDER);
                }
                continue;
            }
            continue;
        }

        if let Some(ch) = text[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

/// Extracts raw sensitive query parameter values (e.g. `passphrase`, `streamid`)
/// from a URL so they can also be scrubbed verbatim if echoed without their key.
fn extract_query_secret_values(url: &str) -> Vec<StreamSecretKey> {
    let mut secrets = Vec::new();
    let Some((_, query)) = url.split_once('?') else {
        return secrets;
    };
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if !v.is_empty()
                && SENSITIVE_QUERY_KEYS
                    .iter()
                    .any(|sensitive| k.eq_ignore_ascii_case(sensitive))
            {
                secrets.push(StreamSecretKey::new(v));
            }
        }
    }
    secrets
}

/// Extracts the trailing stream-key path segment from a full RTMP/RTMPS URL
/// (e.g. `rtmps://a.rtmp.youtube.com/live2/<key>` -> `Some("<key>")`).
fn extract_rtmp_trailing_key(url: &str) -> Option<&str> {
    let after_scheme = url
        .strip_prefix("rtmps://")
        .or_else(|| url.strip_prefix("rtmp://"))?;
    let without_query = after_scheme.split('?').next().unwrap_or(after_scheme);
    let (_, path) = without_query.split_once('/')?;
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    let first = segments.next()?;
    let last = segments.last().unwrap_or(first);
    // Only treat as a stream key if there are at least 2 path segments (`app/key`).
    if path.split('/').filter(|s| !s.is_empty()).count() >= 2 {
        Some(last)
    } else {
        None
    }
}

/// Collects all redactable secrets from the primary ingest URL, primary stream
/// key, and any simulcast destination URLs.
fn collect_redaction_secrets(
    primary_ingest_url: &str,
    primary_secret: &StreamSecretKey,
    simulcast_targets: &[StreamDestination],
) -> Vec<StreamSecretKey> {
    let mut secrets = Vec::new();
    if !primary_secret.is_blank() {
        secrets.push(primary_secret.clone());
    }
    secrets.extend(extract_query_secret_values(primary_ingest_url));
    for dest in simulcast_targets {
        secrets.extend(extract_query_secret_values(&dest.url));
        if matches!(dest.protocol, IngestProtocol::Rtmp | IngestProtocol::Rtmps) {
            if let Some(key) = extract_rtmp_trailing_key(&dest.url) {
                secrets.push(StreamSecretKey::new(key));
            }
        }
    }
    secrets
}

/// Scrubs all known secrets and URL credential patterns from `text`.
#[must_use]
fn redact_with_secrets(text: &str, secrets: &[StreamSecretKey]) -> String {
    let mut scrubbed = text.to_owned();
    for secret in secrets {
        scrubbed = secret.redact_in_text(&scrubbed);
    }
    redact_url_secrets(&scrubbed)
}

/// Validates optional additional simulcast targets (up to [`MAX_SIMULCAST_TARGETS`]).
pub fn validate_simulcast_targets(
    targets: Option<&[String]>,
) -> Result<Vec<StreamDestination>, String> {
    let Some(raw_targets) = targets else {
        return Ok(Vec::new());
    };
    if raw_targets.is_empty() {
        return Ok(Vec::new());
    }
    if raw_targets.len() > MAX_SIMULCAST_TARGETS {
        return Err(format!(
            "simulcast supports at most {MAX_SIMULCAST_TARGETS} additional targets (got {})",
            raw_targets.len()
        ));
    }
    let mut validated = Vec::with_capacity(raw_targets.len());
    for (idx, raw) in raw_targets.iter().enumerate() {
        let (protocol, url) = validate_stream_url(raw).map_err(|err| {
            let safe_err = redact_url_secrets(&err);
            format!("invalid simulcast target #{}: {safe_err}", idx + 1)
        })?;
        validated.push(StreamDestination { protocol, url });
    }
    Ok(validated)
}

/// Builds the primary [`StreamDestination`] from a validated ingest URL and key.
///
/// For `rtmp://` and `rtmps://`, appends `/{stream_key}` to the trimmed base URL.
/// For `srt://`, uses the validated SRT URL directly (SRT carries credentials in
/// query parameters such as `passphrase=` and `streamid=`).
pub fn build_primary_destination(
    ingest_url: &str,
    stream_key: &StreamSecretKey,
) -> Result<StreamDestination, String> {
    let (protocol, trimmed_url) = validate_stream_url(ingest_url)?;
    let key_raw = stream_key.expose_secret();
    if key_raw.chars().any(is_forbidden_stream_char) {
        return Err(
            "broadcast stream key contains forbidden whitespace, control, or shell characters"
                .to_owned(),
        );
    }

    match protocol {
        IngestProtocol::Rtmp | IngestProtocol::Rtmps => {
            if stream_key.is_blank() {
                return Err("broadcast stream key must not be empty".to_owned());
            }
            let base = trimmed_url.trim_end_matches('/');
            Ok(StreamDestination {
                protocol,
                url: format!("{base}/{key_raw}"),
            })
        }
        IngestProtocol::Srt => Ok(StreamDestination {
            protocol,
            url: trimmed_url,
        }),
    }
}

/// Builds the `ffmpeg` output muxer arguments for single-destination streaming
/// (`-f flv` for RTMP/RTMPS, `-f mpegts` for SRT) or single-encode
/// multi-destination simulcast (`-flags +global_header -f tee ...`).
#[must_use]
pub fn build_ffmpeg_output_args(
    primary: &StreamDestination,
    simulcast_targets: &[StreamDestination],
) -> Vec<String> {
    if simulcast_targets.is_empty() {
        return vec![
            "-f".to_owned(),
            primary.ffmpeg_muxer().to_owned(),
            primary.url.clone(),
        ];
    }

    let mut entries = Vec::with_capacity(1 + simulcast_targets.len());
    entries.push(format!(
        "[f={}:onfail=ignore]{}",
        primary.ffmpeg_muxer(),
        primary.url
    ));
    for target in simulcast_targets {
        entries.push(format!(
            "[f={}:onfail=ignore]{}",
            target.ffmpeg_muxer(),
            target.url
        ));
    }

    vec![
        "-flags".to_owned(),
        "+global_header".to_owned(),
        "-f".to_owned(),
        "tee".to_owned(),
        entries.join("|"),
    ]
}

/// Serializable live broadcast status snapshot returned across IPC.
///
/// Intentionally omits stream keys and SRT passphrases/stream IDs so credentials
/// can never cross the IPC boundary back to the UI or diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamStatusDto {
    /// Explicit lifecycle state label (`"offline"`, `"connecting"`, `"live"`,
    /// `"reconnecting"`, or `"failed"`).
    pub state: String,
    /// `true` iff the stream is actively live and accepting frames.
    pub is_live: bool,
    /// Active or configured ingest protocol label (`"rtmps"`, `"rtmp"`, or `"srt"`).
    #[serde(default)]
    pub protocol: String,
    /// Configured ingest base URL (without the stream key or SRT secrets).
    pub ingest_url: String,
    /// Target video bitrate in kbps.
    pub bitrate_kbps: u32,
    /// Active or configured output width in pixels.
    pub width: u32,
    /// Active or configured output height in pixels.
    pub height: u32,
    /// Active or configured output frame rate in FPS.
    pub fps: u32,
    /// Total raw RGBA frames written to the encoder in the current session.
    pub frames_pushed: u64,
    /// Video encoder codec name (`"h264_videotoolbox"` on macOS, `"libx264"` elsewhere).
    pub encoder: String,
    /// Most recent secret-redacted error message, if any.
    pub last_error: Option<String>,
    /// Number of active additional simulcast targets (`0` for single-destination streams).
    #[serde(default)]
    pub simulcast_count: usize,
}

/// Returns the platform-appropriate H.264 video encoder name for `ffmpeg`.
#[must_use]
pub const fn selected_video_encoder() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "h264_videotoolbox"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "libx264"
    }
}

/// Resolves the `ffmpeg` executable path.
///
/// Checks `/opt/homebrew/bin/ffmpeg` (Apple Silicon Homebrew),
/// `/usr/local/bin/ffmpeg` (Intel Homebrew / manual install), and then scans
/// every directory on `PATH`.
#[must_use]
pub fn resolve_ffmpeg_binary() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/opt/homebrew/bin/ffmpeg"),
        PathBuf::from("/usr/local/bin/ffmpeg"),
    ];
    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let bin_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(bin_name);
        if full.is_file() {
            return Some(full);
        }
    }

    None
}

/// Serializable macOS/host audio capture device entry for the Twitch stream
/// Audio Source dropdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamAudioDeviceDto {
    /// Device selector passed to `ffmpeg` (e.g. `":0"`, `":1"`).
    pub value: String,
    /// Human-readable device name (e.g. `"DDJ-FLX10 (:1)"`).
    pub label: String,
}

/// Parse `ffmpeg -f avfoundation -list_devices true -i ""` stderr output into
/// ordered audio input devices (`:0`, `:1`, ...).
#[must_use]
pub fn parse_avfoundation_audio_devices(stderr_text: &str) -> Vec<StreamAudioDeviceDto> {
    let mut in_audio_section = false;
    let mut devices = Vec::new();
    for line in stderr_text.lines() {
        if line.contains("AVFoundation audio devices:") {
            in_audio_section = true;
            continue;
        }
        if !in_audio_section {
            continue;
        }
        if line.contains("AVFoundation video devices:") || line.contains("Error opening input") {
            break;
        }
        // Match the first `] [` immediately following `[AVFoundation indev @ ...]`
        // so device names that themselves contain `] [` are parsed accurately.
        if let Some(bracket_pos) = line.find("] [") {
            let after = &line[bracket_pos + 3..];
            if let Some((idx_str, rest)) = after.split_once(']') {
                let idx_trim = idx_str.trim();
                let name = rest.trim();
                if !idx_trim.is_empty()
                    && idx_trim.bytes().all(|b| b.is_ascii_digit())
                    && !name.is_empty()
                {
                    devices.push(StreamAudioDeviceDto {
                        value: format!(":{idx_trim}"),
                        label: format!("{name} (:{idx_trim})"),
                    });
                }
            }
        }
    }
    devices
}

/// Enumerate real audio capture devices available to `ffmpeg` (macOS `avfoundation`).
#[must_use]
pub fn list_stream_audio_devices_impl() -> Vec<StreamAudioDeviceDto> {
    #[cfg(target_os = "macos")]
    {
        let Some(ffmpeg_path) = resolve_ffmpeg_binary() else {
            return Vec::new();
        };
        let Ok(output) = Command::new(ffmpeg_path)
            .args([
                "-hide_banner",
                "-f",
                "avfoundation",
                "-list_devices",
                "true",
                "-i",
                "",
            ])
            .output()
        else {
            return Vec::new();
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        parse_avfoundation_audio_devices(&stderr)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// Return available live audio capture devices for the Twitch broadcast drawer.
#[tauri::command]
pub fn list_stream_audio_devices() -> Vec<StreamAudioDeviceDto> {
    list_stream_audio_devices_impl()
}

/// Validates an optional audio input device string (e.g. `":0"` or `"BlackHole 2ch"`).
///
/// Returns `Ok(None)` when the trimmed string is empty. Rejects leading `'-'`
/// (preventing ffmpeg option injection), strings longer than 64 characters, and
/// characters outside `[A-Za-z0-9:_\- ]`.
pub fn validate_audio_device(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_AUDIO_DEVICE_LEN {
        return Err(format!(
            "audio device identifier exceeds maximum length of {MAX_AUDIO_DEVICE_LEN} characters"
        ));
    }
    if trimmed.starts_with('-') {
        return Err("audio device identifier must not start with '-'".to_owned());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b' '))
    {
        return Err(
            "audio device identifier contains unsupported characters (allowed: alphanumeric, ':', '-', '_', space)"
                .to_owned(),
        );
    }
    // `avfoundation` uses `VIDEO:AUDIO` syntax. Reject any non-empty video
    // prefix (e.g. `0:1` would silently open webcam 0) and ensure a leading `:`
    // so bare device names (e.g. `BlackHole 2ch`) open as audio-only inputs.
    if let Some((video_part, audio_part)) = trimmed.split_once(':') {
        if !video_part.is_empty() || audio_part.trim().is_empty() || audio_part.contains(':') {
            return Err(
                "audio device must use audio-only `:index` or `:name` format (no video prefix)"
                    .to_owned(),
            );
        }
        Ok(Some(format!(":{}", audio_part.trim())))
    } else {
        Ok(Some(format!(":{trimmed}")))
    }
}

/// `audio_device` value that streams the program mix (the BroadcastMixer
/// output: the live input on its bus, with the Mix faders) instead of an
/// `avfoundation` device or silence (milestone 3e). Video and audio are
/// then fed by [`crate::paced_encoder::PacedEncoder`] from one clock.
pub const PROGRAM_MIX_AUDIO: &str = "program-mix";

/// Whether `audio_device` selects [`PROGRAM_MIX_AUDIO`].
#[must_use]
pub fn is_program_mix_audio(audio_device: Option<&str>) -> bool {
    audio_device.map(str::trim) == Some(PROGRAM_MIX_AUDIO)
}

/// H.264 encoder arguments shared by every stream path: VideoToolbox on
/// macOS, libx264 (veryfast, zerolatency) elsewhere, CBR-ish at
/// `bitrate_kbps` with a two-second GOP.
fn video_codec_args(bitrate_kbps: u32, fps: u32) -> Vec<String> {
    let bitrate = format!("{bitrate_kbps}k");
    let bufsize = format!("{}k", bitrate_kbps.saturating_mul(2));
    let gop = fps.saturating_mul(2).to_string();
    let mut args: Vec<String> = Vec::new();
    if cfg!(target_os = "macos") {
        args.extend(["-c:v".into(), "h264_videotoolbox".into()]);
    } else {
        args.extend([
            "-c:v".into(),
            "libx264".into(),
            "-preset".into(),
            "veryfast".into(),
            "-tune".into(),
            "zerolatency".into(),
        ]);
    }
    args.extend([
        "-b:v".into(),
        bitrate.clone(),
        "-maxrate".into(),
        bitrate,
        "-bufsize".into(),
        bufsize,
        "-g".into(),
        gop,
        "-pix_fmt".into(),
        "yuv420p".into(),
    ]);
    if cfg!(target_os = "macos") {
        args.extend(["-realtime".into(), "true".into()]);
    }
    args
}

/// Codec and output arguments for a program-mix stream to `destination`
/// (FLV for RTMP/RTMPS, MPEG-TS for SRT): scale / pad to `width`×`height`, the
/// shared H.264 settings, AAC 160k at 44.1 kHz stereo (resampled by ffmpeg from
/// the 48 kHz mix). The inputs come from [`crate::paced_encoder::input_args`].
#[must_use]
pub fn program_mix_output_args(
    destination: &str,
    bitrate_kbps: u32,
    width: u32,
    height: u32,
    fps: u32,
) -> Vec<String> {
    let protocol = if destination.trim_start().starts_with("srt://") {
        IngestProtocol::Srt
    } else if destination.trim_start().starts_with("rtmp://") {
        IngestProtocol::Rtmp
    } else {
        IngestProtocol::Rtmps
    };
    let primary = StreamDestination {
        protocol,
        url: destination.to_owned(),
    };
    program_mix_output_args_for_destinations(&primary, &[], bitrate_kbps, width, height, fps)
}

/// Codec and output arguments for a program-mix stream supporting single-target
/// (FLV or MPEG-TS) or multi-destination `-f tee` simulcast output.
#[must_use]
pub fn program_mix_output_args_for_destinations(
    primary: &StreamDestination,
    simulcast_targets: &[StreamDestination],
    bitrate_kbps: u32,
    width: u32,
    height: u32,
    fps: u32,
) -> Vec<String> {
    let mut args = vec![
        "-vf".to_owned(),
        format!(
            "scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2"
        ),
    ];
    args.extend(video_codec_args(bitrate_kbps, fps));
    args.extend(
        ["-c:a", "aac", "-b:a", "160k", "-ar", "44100", "-ac", "2"]
            .iter()
            .map(|a| (*a).to_owned()),
    );
    args.extend(build_ffmpeg_output_args(primary, simulcast_targets));
    args
}

/// What a program-mix stream needs to start its encoder on the first frame
/// (the paced feed needs a picture from tick 0). Holds the destination,
/// stream key included, so it is never printed.
pub struct PendingProgramMix {
    ffmpeg: std::path::PathBuf,
    output_args: Vec<String>,
    fps: u32,
}

/// Builds the `ffmpeg` argument list for live RTMPS/RTMP/SRT publishing
/// (single destination).
///
/// Configures MJPEG `image2pipe` video on `pipe:0`, either a validated macOS
/// `avfoundation` audio capture input when `audio_device` is supplied on macOS
/// or a silent 44.1 kHz stereo `anullsrc` AAC audio track, hardware
/// `h264_videotoolbox` on macOS (falling back to `libx264` on non-macOS),
/// target `width`×`height` scaling/padding for even `yuv420p` dimensions, and
/// `-f flv` (RTMP/RTMPS) or `-f mpegts` (SRT) output.
pub fn build_twitch_ffmpeg_args(
    ingest_url: &str,
    stream_key: &StreamSecretKey,
    bitrate_kbps: u32,
    width: u32,
    height: u32,
    fps: u32,
    audio_device: Option<&str>,
) -> Result<Vec<String>, String> {
    build_stream_ffmpeg_args(
        ingest_url,
        stream_key,
        bitrate_kbps,
        width,
        height,
        fps,
        audio_device,
        None,
    )
}

/// Builds the `ffmpeg` argument list for live RTMPS/RTMP/SRT publishing with
/// optional single-encode multi-destination simulcast (`-f tee`).
#[allow(clippy::too_many_arguments)]
pub fn build_stream_ffmpeg_args(
    ingest_url: &str,
    stream_key: &StreamSecretKey,
    bitrate_kbps: u32,
    width: u32,
    height: u32,
    fps: u32,
    audio_device: Option<&str>,
    simulcast_targets: Option<&[String]>,
) -> Result<Vec<String>, String> {
    let primary = build_primary_destination(ingest_url, stream_key)
        .map_err(|err| redact_with_secrets(&err, std::slice::from_ref(stream_key)))?;
    let simulcast = validate_simulcast_targets(simulcast_targets)
        .map_err(|err| redact_with_secrets(&err, std::slice::from_ref(stream_key)))?;
    let all_secrets = collect_redaction_secrets(ingest_url, stream_key, &simulcast);
    let validated_audio = match audio_device {
        Some(raw) => {
            validate_audio_device(raw).map_err(|err| redact_with_secrets(&err, &all_secrets))?
        }
        None => None,
    };

    let scale_filter = format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2"
    );
    let fps_str = fps.to_string();

    let mut args = vec![
        "-hide_banner".to_owned(),
        "-loglevel".to_owned(),
        "error".to_owned(),
        "-thread_queue_size".to_owned(),
        "512".to_owned(),
        "-f".to_owned(),
        "image2pipe".to_owned(),
        "-vcodec".to_owned(),
        "mjpeg".to_owned(),
        "-r".to_owned(),
        fps_str,
        "-i".to_owned(),
        "pipe:0".to_owned(),
    ];

    let mut using_live_audio = false;
    #[cfg(target_os = "macos")]
    {
        if let Some(dev) = validated_audio {
            using_live_audio = true;
            args.extend([
                "-thread_queue_size".to_owned(),
                "1024".to_owned(),
                "-f".to_owned(),
                "avfoundation".to_owned(),
                "-i".to_owned(),
                dev,
            ]);
        } else {
            args.extend([
                "-f".to_owned(),
                "lavfi".to_owned(),
                "-i".to_owned(),
                "anullsrc=channel_layout=stereo:sample_rate=44100".to_owned(),
            ]);
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = validated_audio;
        args.extend([
            "-f".to_owned(),
            "lavfi".to_owned(),
            "-i".to_owned(),
            "anullsrc=channel_layout=stereo:sample_rate=44100".to_owned(),
        ]);
    }

    args.extend([
        "-map".to_owned(),
        "0:v:0".to_owned(),
        "-map".to_owned(),
        "1:a:0".to_owned(),
        "-vf".to_owned(),
        scale_filter,
    ]);

    args.extend(video_codec_args(bitrate_kbps, fps));

    args.extend([
        "-c:a".to_owned(),
        "aac".to_owned(),
        "-b:a".to_owned(),
        "160k".to_owned(),
        "-ar".to_owned(),
        "44100".to_owned(),
        "-ac".to_owned(),
        "2".to_owned(),
    ]);
    if using_live_audio {
        args.extend(["-af".to_owned(), "aresample=async=1:first_pts=0".to_owned()]);
    }
    args.push("-shortest".to_owned());
    args.extend(build_ffmpeg_output_args(&primary, &simulcast));

    Ok(args)
}

/// Exclusive active transport backing a live Twitch broadcast.
///
/// Makes dual transports (simultaneous stdin-pipe `ffmpeg` child and paced
/// program-mix encoder) unrepresentable by construction.
pub enum StreamTransport {
    /// Direct MJPEG-over-stdin `ffmpeg` child process with dedicated writer thread.
    Direct {
        child: Child,
        frame_tx: SyncSender<Vec<u8>>,
        writer_error: Arc<Mutex<Option<String>>>,
        stderr_tail: Arc<Mutex<String>>,
    },
    /// Program-mix stream awaiting its first video frame before launching `PacedEncoder`.
    ProgramMixPending(PendingProgramMix),
    /// Active paced program-mix `ffmpeg` encoder (video + program audio on one clock).
    ProgramMixRunning(crate::paced_encoder::PacedEncoder),
}

impl StreamTransport {
    fn is_direct(&self) -> bool {
        matches!(self, Self::Direct { .. })
    }

    fn is_program_mix(&self) -> bool {
        matches!(
            self,
            Self::ProgramMixPending(_) | Self::ProgramMixRunning(_)
        )
    }

    /// Gracefully closes stdin / paced feeds, waits briefly for RTMP
    /// `FCUnpublish` shutdown, then kills and reaps any remaining child.
    fn shutdown(self) {
        match self {
            Self::Direct {
                mut child,
                frame_tx,
                ..
            } => {
                // Drop the frame channel first so the writer thread closes stdin cleanly.
                drop(frame_tx);
                let mut exited = false;
                for _ in 0..5 {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        exited = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if !exited {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            Self::ProgramMixPending(_) => {}
            Self::ProgramMixRunning(paced) => {
                // Closes both inputs (RTMP FCUnpublish), waits briefly, kills.
                let _ = paced.finish(Duration::from_secs(2));
            }
        }
    }
}

/// Validated broadcast target retained across [`StreamLifecycle::Live`] and
/// [`StreamLifecycle::Reconnecting`] so the reconnect watchdog can respawn
/// `ffmpeg` cleanly with identical protocol and simulcast settings without
/// re-prompting the UI for credentials.
///
/// Intentionally does **not** implement `Serialize`; [`core::fmt::Debug`]
/// redacts the stream key, SRT query secrets, and simulcast target credentials.
#[derive(Clone)]
pub struct ReconnectTarget {
    /// Validated primary ingest protocol (`rtmps`, `rtmp`, or `srt`).
    pub protocol: IngestProtocol,
    /// Validated RTMP/RTMPS/SRT ingest URL (raw for ffmpeg; redacted in Debug/DTO).
    pub ingest_url: String,
    /// Redacted stream key secret (never logged or serialized).
    pub stream_key: StreamSecretKey,
    /// Validated additional simulcast destinations (0..=3).
    pub simulcast_targets: Vec<StreamDestination>,
    /// Target steady-state video bitrate in kbps.
    pub bitrate_kbps: u32,
    /// Output video width in pixels.
    pub width: u32,
    /// Output video height in pixels.
    pub height: u32,
    /// Output video frame rate in FPS.
    pub fps: u32,
    /// `true` when streaming the paced program mix instead of direct stdin MJPEG.
    pub program_mix: bool,
    /// Optional validated audio capture device identifier for direct mode.
    pub audio_device: Option<String>,
}

impl ReconnectTarget {
    /// Collects all redactable credentials associated with this broadcast target.
    #[must_use]
    fn redaction_secrets(&self) -> Vec<StreamSecretKey> {
        collect_redaction_secrets(&self.ingest_url, &self.stream_key, &self.simulcast_targets)
    }

    /// Scrubs all stream keys, SRT passphrases/stream IDs, and simulcast
    /// credentials from `text`.
    #[must_use]
    pub fn redact_text(&self, text: &str) -> String {
        let secrets = self.redaction_secrets();
        redact_with_secrets(text, &secrets)
    }
}

impl core::fmt::Debug for ReconnectTarget {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReconnectTarget")
            .field("protocol", &self.protocol)
            .field("ingest_url", &redact_url_secrets(&self.ingest_url))
            .field("stream_key", &self.stream_key)
            .field("simulcast_targets", &self.simulcast_targets)
            .field("bitrate_kbps", &self.bitrate_kbps)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("fps", &self.fps)
            .field("program_mix", &self.program_mix)
            .field("audio_device", &self.audio_device)
            .finish()
    }
}

/// Explicit lifecycle state machine for the managed Twitch broadcast publisher.
///
/// Guarantees that `state_name()` and `StreamStatusDto::is_live` can never
/// desync, dual transports are unrepresentable, and any active child process or
/// paced encoder is cleanly stopped on transition or drop.
pub enum StreamLifecycle {
    /// No broadcast active; retains the most recent redacted error (if a start failed).
    Offline { last_error: Option<String> },
    /// Broadcast is actively live with a single exclusive transport accepting frames.
    Live {
        streamer: BroadcastStreamer,
        transport: StreamTransport,
        frames_pushed: u64,
        target: ReconnectTarget,
    },
    /// Broadcast transport failed and is awaiting an exponential-backoff retry.
    Reconnecting {
        streamer: BroadcastStreamer,
        watchdog: ReconnectWatchdog,
        target: ReconnectTarget,
        attempt: u32,
        next_retry_at_ms: u64,
        last_error: String,
    },
    /// Broadcast terminated unexpectedly due to a transport/encoder failure.
    Failed {
        streamer: BroadcastStreamer,
        error: String,
    },
}

impl StreamLifecycle {
    /// Deterministic lowercase state label for diagnostics and IPC status.
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        match self {
            Self::Offline { .. } => "offline",
            Self::Live { .. } => "live",
            Self::Reconnecting { .. } => "reconnecting",
            Self::Failed { .. } => "failed",
        }
    }

    /// `true` iff the lifecycle is actively [`Self::Live`].
    #[must_use]
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Live { .. })
    }

    /// Most recent redacted error message, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        match self {
            Self::Offline { last_error } => last_error.as_deref(),
            Self::Live { .. } => None,
            Self::Reconnecting { last_error, .. } => Some(last_error.as_str()),
            Self::Failed { error, .. } => Some(error.as_str()),
        }
    }

    /// Frames pushed in the current live session (`0` when not live).
    #[must_use]
    pub fn frames_pushed(&self) -> u64 {
        match self {
            Self::Live { frames_pushed, .. } => *frames_pushed,
            Self::Offline { .. } | Self::Reconnecting { .. } | Self::Failed { .. } => 0,
        }
    }
}

/// Managed `ffmpeg` child process and broadcast state machine stored on [`AppState`].
///
/// Implements [`Drop`] to guarantee that any running `ffmpeg` child process or
/// paced encoder is stopped and reaped on shutdown so no zombie encoder can
/// survive app exit.
pub struct TwitchStreamProcess {
    lifecycle: StreamLifecycle,
    protocol: IngestProtocol,
    ingest_url: String,
    bitrate_kbps: u32,
    width: u32,
    height: u32,
    fps: u32,
    encoder: String,
    simulcast_count: usize,
}

impl core::fmt::Debug for TwitchStreamProcess {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let (child_active, program_mix) = match &self.lifecycle {
            StreamLifecycle::Live { transport, .. } => {
                (transport.is_direct(), transport.is_program_mix())
            }
            StreamLifecycle::Offline { .. }
            | StreamLifecycle::Reconnecting { .. }
            | StreamLifecycle::Failed { .. } => (false, false),
        };
        f.debug_struct("TwitchStreamProcess")
            .field("state", &self.state_name())
            .field("protocol", &self.protocol)
            .field("ingest_url", &self.ingest_url)
            .field("bitrate_kbps", &self.bitrate_kbps)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("fps", &self.fps)
            .field("frames_pushed", &self.lifecycle.frames_pushed())
            .field("encoder", &self.encoder)
            .field("simulcast_count", &self.simulcast_count)
            .field("child_active", &child_active)
            .field("program_mix", &program_mix)
            .field("last_error", &self.lifecycle.last_error())
            .finish()
    }
}

impl Default for TwitchStreamProcess {
    fn default() -> Self {
        Self::new()
    }
}

impl TwitchStreamProcess {
    /// Creates an idle (offline) managed stream process holder.
    #[must_use]
    pub fn new() -> Self {
        Self {
            lifecycle: StreamLifecycle::Offline { last_error: None },
            protocol: IngestProtocol::Rtmps,
            ingest_url: DEFAULT_TWITCH_INGEST_URL.to_owned(),
            bitrate_kbps: DEFAULT_STREAM_BITRATE_KBPS,
            width: DEFAULT_STREAM_WIDTH,
            height: DEFAULT_STREAM_HEIGHT,
            fps: DEFAULT_STREAM_FPS,
            encoder: selected_video_encoder().to_owned(),
            simulcast_count: 0,
        }
    }

    /// Returns the deterministic lowercase state label for diagnostics.
    #[must_use]
    pub fn state_name(&self) -> &'static str {
        self.lifecycle.state_name()
    }

    /// Returns `true` while a live stream is accepting video frames (either
    /// paced program-mix or direct stdin channel).
    #[must_use]
    pub fn is_accepting_frames(&self) -> bool {
        self.lifecycle.is_live()
    }

    /// Closes any active transport (stopping `ffmpeg` / paced encoder) and
    /// transitions to `offline`.
    ///
    /// Safe and idempotent to call when no child process is active.
    pub fn terminate_child(&mut self) {
        self.stop();
    }

    /// Stops any active stream and returns the state machine to `offline`.
    pub fn stop(&mut self) {
        self.simulcast_count = 0;
        let prev = std::mem::replace(
            &mut self.lifecycle,
            StreamLifecycle::Offline { last_error: None },
        );
        match prev {
            StreamLifecycle::Live {
                mut streamer,
                transport,
                ..
            } => {
                transport.shutdown();
                streamer.stop();
            }
            StreamLifecycle::Reconnecting { mut streamer, .. }
            | StreamLifecycle::Failed { mut streamer, .. } => {
                streamer.stop();
            }
            StreamLifecycle::Offline { .. } => {}
        }
    }

    /// Records a start-time error while remaining in the `offline` state.
    fn record_offline_error(&mut self, error: String) {
        self.stop();
        self.lifecycle = StreamLifecycle::Offline {
            last_error: Some(error),
        };
    }

    /// Polls the running child process (if any), transitioning [`StreamLifecycle::Live`]
    /// to [`StreamLifecycle::Reconnecting`] on unexpected exit, and drives
    /// [`StreamLifecycle::Reconnecting`] respawn attempts once the backoff timer elapses.
    pub fn poll_child_health(&mut self) {
        self.poll_child_health_at(current_unix_ms(), spawn_transport_for_target);
    }

    /// Deterministic timestamp- and spawner-injected health/reconnect poll used by
    /// [`Self::poll_child_health`] and unit tests.
    fn poll_child_health_at<F>(&mut self, now_ms: u64, spawner: F)
    where
        F: FnOnce(&ReconnectTarget) -> Result<StreamTransport, String>,
    {
        let failure_msg: Option<String> = match &mut self.lifecycle {
            StreamLifecycle::Live {
                transport: StreamTransport::ProgramMixRunning(paced),
                ..
            } => paced.exit_status().map(|status| {
                let tail = paced.stderr_tail();
                let feeder_error = paced.error();
                // ffmpeg's own message is the cause; the feeder's (a broken
                // pipe once ffmpeg has gone) is only context.
                let detail = match (tail.is_empty(), feeder_error) {
                    (false, Some(feeder)) => format!("{tail} (feed: {feeder})"),
                    (false, None) => tail,
                    (true, Some(feeder)) => feeder,
                    (true, None) => String::new(),
                };
                if detail.is_empty() {
                    format!("ffmpeg exited unexpectedly with status {status}")
                } else {
                    format!("ffmpeg exited with status {status}: {detail}")
                }
            }),
            StreamLifecycle::Live {
                transport:
                    StreamTransport::Direct {
                        child, stderr_tail, ..
                    },
                ..
            } => {
                let exit_result = match child.try_wait() {
                    Ok(Some(status)) => Some(Ok(status)),
                    Ok(None) => None,
                    Err(err) => Some(Err(err)),
                };
                exit_result.map(|res| {
                    let stderr_excerpt = read_stderr_tail_buf(stderr_tail);
                    match res {
                        Ok(status) => {
                            if stderr_excerpt.is_empty() {
                                format!("ffmpeg exited unexpectedly with status {status}")
                            } else {
                                format!("ffmpeg exited with status {status}: {stderr_excerpt}")
                            }
                        }
                        Err(err) => format!("failed to poll ffmpeg child process: {err}"),
                    }
                })
            }
            StreamLifecycle::Reconnecting {
                next_retry_at_ms, ..
            } => {
                if now_ms < *next_retry_at_ms {
                    return;
                }
                let prev = std::mem::replace(
                    &mut self.lifecycle,
                    StreamLifecycle::Offline { last_error: None },
                );
                let StreamLifecycle::Reconnecting {
                    mut streamer,
                    watchdog,
                    target,
                    ..
                } = prev
                else {
                    self.lifecycle = prev;
                    return;
                };
                let _ = streamer.poll_reconnect(now_ms);
                match spawner(&target) {
                    Ok(transport) => {
                        let _ = streamer.on_connected(now_ms);
                        self.lifecycle = StreamLifecycle::Live {
                            streamer,
                            transport,
                            frames_pushed: 0,
                            target,
                        };
                    }
                    Err(raw_err) => {
                        let (next_lifecycle, _) = transition_after_transport_error(
                            streamer, watchdog, target, now_ms, &raw_err,
                        );
                        self.lifecycle = next_lifecycle;
                    }
                }
                return;
            }
            StreamLifecycle::Live {
                transport: StreamTransport::ProgramMixPending(_),
                ..
            }
            | StreamLifecycle::Offline { .. }
            | StreamLifecycle::Failed { .. } => None,
        };

        if let Some(raw_msg) = failure_msg {
            let _ = self.handle_transport_failure_at(now_ms, &raw_msg);
        }
    }

    /// Transitions a [`StreamLifecycle::Live`] or [`StreamLifecycle::Reconnecting`]
    /// session through [`ReconnectWatchdog`], redacting secrets and cleanly shutting
    /// down any active transport. Enters [`StreamLifecycle::Reconnecting`] while retry
    /// budget remains, or [`StreamLifecycle::Failed`] once retries are exhausted.
    fn fail_live(&mut self, raw_msg: &str) -> String {
        self.handle_transport_failure_at(current_unix_ms(), raw_msg)
    }

    /// Deterministic timestamp-injected transport failure transition used by
    /// [`Self::fail_live`] and unit tests.
    fn handle_transport_failure_at(&mut self, now_ms: u64, raw_msg: &str) -> String {
        let prev = std::mem::replace(
            &mut self.lifecycle,
            StreamLifecycle::Offline { last_error: None },
        );
        match prev {
            StreamLifecycle::Live {
                streamer,
                transport,
                target,
                ..
            } => {
                transport.shutdown();
                let watchdog = ReconnectWatchdog::new(streamer.config().max_reconnect_attempts);
                let (next_lifecycle, msg) =
                    transition_after_transport_error(streamer, watchdog, target, now_ms, raw_msg);
                self.lifecycle = next_lifecycle;
                msg
            }
            StreamLifecycle::Reconnecting {
                mut streamer,
                watchdog,
                target,
                ..
            } => {
                let _ = streamer.poll_reconnect(now_ms);
                let (next_lifecycle, msg) =
                    transition_after_transport_error(streamer, watchdog, target, now_ms, raw_msg);
                self.lifecycle = next_lifecycle;
                msg
            }
            other => {
                self.lifecycle = other;
                raw_msg.to_owned()
            }
        }
    }

    /// Builds a serializable [`StreamStatusDto`] snapshot (never includes credentials).
    #[must_use]
    pub fn status_dto(&self) -> StreamStatusDto {
        StreamStatusDto {
            state: self.lifecycle.state_name().to_owned(),
            is_live: self.lifecycle.is_live(),
            protocol: self.protocol.label().to_owned(),
            ingest_url: redact_url_secrets(&self.ingest_url),
            bitrate_kbps: self.bitrate_kbps,
            width: self.width,
            height: self.height,
            fps: self.fps,
            frames_pushed: self.lifecycle.frames_pushed(),
            encoder: self.encoder.clone(),
            last_error: self.lifecycle.last_error().map(str::to_owned),
            simulcast_count: self.simulcast_count,
        }
    }
}

fn transition_after_transport_error(
    mut streamer: BroadcastStreamer,
    mut watchdog: ReconnectWatchdog,
    target: ReconnectTarget,
    now_ms: u64,
    raw_msg: &str,
) -> (StreamLifecycle, String) {
    let redacted = target.redact_text(raw_msg);
    let _ = streamer.on_transport_error(now_ms, &redacted);
    if let Some(plan) = watchdog.schedule_retry(now_ms) {
        let retry_secs = (plan.delay_ms / 1_000).max(1);
        let actionable = format!(
            "{redacted} (reconnecting attempt {}/{}, retry in {retry_secs}s)",
            plan.attempt,
            watchdog.max_attempts()
        );
        (
            StreamLifecycle::Reconnecting {
                streamer,
                watchdog,
                target,
                attempt: plan.attempt,
                next_retry_at_ms: plan.next_retry_ms,
                last_error: actionable.clone(),
            },
            actionable,
        )
    } else {
        let exhausted = if watchdog.max_attempts() > 0 {
            format!(
                "exhausted {} reconnect attempts: {redacted}",
                watchdog.max_attempts()
            )
        } else {
            redacted
        };
        (
            StreamLifecycle::Failed {
                streamer,
                error: exhausted.clone(),
            },
            exhausted,
        )
    }
}

/// Spawns a fresh [`StreamTransport`] for `target`, used both on initial start
/// and on [`StreamLifecycle::Reconnecting`] respawn attempts.
fn spawn_transport_for_target(target: &ReconnectTarget) -> Result<StreamTransport, String> {
    let ffmpeg_path = resolve_ffmpeg_binary().ok_or_else(|| {
        "ffmpeg binary not found (checked /opt/homebrew/bin/ffmpeg, /usr/local/bin/ffmpeg, and PATH)"
            .to_owned()
    })?;

    let primary = build_primary_destination(&target.ingest_url, &target.stream_key)
        .map_err(|err| target.redact_text(&err))?;

    if target.program_mix {
        let output_args = program_mix_output_args_for_destinations(
            &primary,
            &target.simulcast_targets,
            target.bitrate_kbps,
            target.width,
            target.height,
            target.fps,
        );
        return Ok(StreamTransport::ProgramMixPending(PendingProgramMix {
            ffmpeg: ffmpeg_path,
            output_args,
            fps: target.fps,
        }));
    }

    let simulcast_urls: Vec<String> = target
        .simulcast_targets
        .iter()
        .map(|dest| dest.url.clone())
        .collect();
    let simulcast_slice = if simulcast_urls.is_empty() {
        None
    } else {
        Some(simulcast_urls.as_slice())
    };
    let args = build_stream_ffmpeg_args(
        &target.ingest_url,
        &target.stream_key,
        target.bitrate_kbps,
        target.width,
        target.height,
        target.fps,
        target.audio_device.as_deref(),
        simulcast_slice,
    )?;

    let mut child = Command::new(&ffmpeg_path)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            let msg = format!("failed to spawn ffmpeg ({}): {err}", ffmpeg_path.display());
            target.redact_text(&msg)
        })?;

    let mut stdin = child.stdin.take().ok_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        "failed to attach stdin pipe to ffmpeg child process".to_owned()
    })?;

    let stderr_tail = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let tail_for_thread = Arc::clone(&stderr_tail);
        let secrets_for_thread = target.redaction_secrets();
        let _ = std::thread::Builder::new()
            .name("chromaticity-ffmpeg-stderr".into())
            .spawn(move || {
                let push_and_cap = |text: &str| {
                    let scrubbed = redact_with_secrets(text, &secrets_for_thread);
                    let mut guard = match tail_for_thread.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    guard.push_str(&scrubbed);
                    if guard.len() > MAX_STDERR_CAPTURE_BYTES {
                        let mut drain_to = guard.len() - MAX_STDERR_CAPTURE_BYTES;
                        while !guard.is_char_boundary(drain_to) && drain_to < guard.len() {
                            drain_to += 1;
                        }
                        guard.drain(..drain_to);
                    }
                };
                // Buffer complete lines locally so a concurrent reader can
                // never observe an unredacted half-key straddling a read chunk.
                let mut pending = String::new();
                let mut buf = [0u8; 1024];
                let overlap_keep = secrets_for_thread
                    .iter()
                    .map(|s| s.expose_secret().len())
                    .max()
                    .unwrap_or(0)
                    .saturating_sub(1);
                loop {
                    match stderr.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            if !pending.is_empty() {
                                push_and_cap(&pending);
                            }
                            break;
                        }
                        Ok(n) => {
                            pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                            if let Some(last_sep) = pending.rfind(['\n', '\r']) {
                                let complete = pending.drain(..=last_sep).collect::<String>();
                                push_and_cap(&complete);
                            } else if pending.len() > MAX_STDERR_CAPTURE_BYTES {
                                // Retain trailing `max_secret.len() - 1` bytes so a key
                                // straddling the overflow boundary is still redacted.
                                let mut cut = pending.len().saturating_sub(overlap_keep);
                                while cut > 0 && !pending.is_char_boundary(cut) {
                                    cut -= 1;
                                }
                                let flush = pending.drain(..cut).collect::<String>();
                                push_and_cap(&flush);
                            }
                        }
                    }
                }
            });
    }

    // Dedicated non-blocking writer thread prevents `stdin.write_all` from
    // ever blocking the Tauri IPC thread or deadlocking `app.twitch_stream`.
    let (frame_tx, frame_rx) = sync_channel::<Vec<u8>>(3);
    let writer_error = Arc::new(Mutex::new(None::<String>));
    let writer_error_bg = Arc::clone(&writer_error);
    let secrets_for_writer = target.redaction_secrets();
    if let Err(err) = std::thread::Builder::new()
        .name("chromaticity-ffmpeg-writer".into())
        .spawn(move || {
            for frame in frame_rx {
                if let Err(write_err) = stdin.write_all(&frame) {
                    let msg = redact_with_secrets(&write_err.to_string(), &secrets_for_writer);
                    let mut guard = match writer_error_bg.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    *guard = Some(msg);
                    break;
                }
            }
            drop(stdin);
        })
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("failed to spawn ffmpeg writer thread: {err}"));
    }

    Ok(StreamTransport::Direct {
        child,
        frame_tx,
        writer_error,
        stderr_tail,
    })
}

fn read_stderr_tail_buf(stderr_tail: &Arc<Mutex<String>>) -> String {
    let guard = match stderr_tail.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.trim().to_owned()
}

impl Drop for TwitchStreamProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn current_unix_ms() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(dur) => u64::try_from(dur.as_millis()).unwrap_or(u64::MAX),
        Err(_) => 0,
    }
}

fn validate_stream_dimensions(width: u32, height: u32, fps: u32) -> Result<(), String> {
    if width == 0 || width > MAX_STREAM_WIDTH {
        return Err(format!(
            "stream width ({width}) must be within 1..={MAX_STREAM_WIDTH}"
        ));
    }
    if height == 0 || height > MAX_STREAM_HEIGHT {
        return Err(format!(
            "stream height ({height}) must be within 1..={MAX_STREAM_HEIGHT}"
        ));
    }
    if width % 2 != 0 || height % 2 != 0 {
        return Err(format!(
            "stream dimensions ({width}x{height}) must be even for yuv420p encoding"
        ));
    }
    if fps == 0 || fps > MAX_STREAM_FPS {
        return Err(format!(
            "stream fps ({fps}) must be within 1..={MAX_STREAM_FPS}"
        ));
    }
    Ok(())
}

/// Validates and builds a [`StreamEndpointConfig`] for an RTMPS/RTMP/SRT stream.
///
/// For `srt://` endpoints (where `chromaticity_runtime::broadcast_stream::StreamProtocol`
/// only models RTMP/RTMPS/WHIP), returns a validated control-plane [`StreamEndpointConfig`]
/// carrying the same bitrate bounds and reconnect policy while [`IngestProtocol::Srt`]
/// drives the actual `ffmpeg` `-f mpegts` transport and [`StreamStatusDto::protocol`].
pub fn build_validated_endpoint_config(
    ingest_url: &str,
    stream_key: StreamSecretKey,
    bitrate_kbps: u32,
) -> Result<StreamEndpointConfig, String> {
    let (protocol, trimmed_url) = validate_stream_url(ingest_url)
        .map_err(|err| redact_with_secrets(&err, std::slice::from_ref(&stream_key)))?;
    let min_bitrate_kbps = (bitrate_kbps / 4)
        .max(MIN_ALLOWED_BITRATE_KBPS)
        .min(bitrate_kbps);

    let (runtime_protocol, runtime_url, runtime_key) = match protocol {
        IngestProtocol::Rtmp => (StreamProtocol::Rtmp, trimmed_url, stream_key.clone()),
        IngestProtocol::Rtmps => (StreamProtocol::Rtmps, trimmed_url, stream_key.clone()),
        IngestProtocol::Srt => {
            let after_scheme = trimmed_url.strip_prefix("srt://").unwrap_or_default();
            let authority = after_scheme
                .split(['/', '?', '#'])
                .next()
                .unwrap_or("localhost");
            let host = authority
                .rsplit('@')
                .next()
                .unwrap_or("localhost")
                .split(':')
                .next()
                .unwrap_or("localhost");
            let key = if stream_key.is_blank() {
                StreamSecretKey::new("srt-session")
            } else {
                stream_key.clone()
            };
            (StreamProtocol::Rtmps, format!("rtmps://{host}"), key)
        }
    };

    let config = StreamEndpointConfig {
        protocol: runtime_protocol,
        ingest_url: runtime_url,
        stream_key: runtime_key,
        target_bitrate_kbps: bitrate_kbps,
        min_bitrate_kbps,
        max_reconnect_attempts: 3,
    };
    config
        .validate()
        .map_err(|err| redact_with_secrets(&err.to_string(), std::slice::from_ref(&stream_key)))?;
    Ok(config)
}

/// Inner implementation for [`start_twitch_stream`] without simulcast targets
/// (preserved for backward compatibility with existing Rust callers).
#[allow(clippy::too_many_arguments)]
pub fn start_twitch_stream_impl(
    app: &AppState,
    ingest_url: String,
    stream_key: String,
    bitrate_kbps: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
    audio_device: Option<String>,
) -> Result<StreamStatusDto, String> {
    start_twitch_stream_detailed_impl(
        app,
        ingest_url,
        stream_key,
        bitrate_kbps,
        width,
        height,
        fps,
        audio_device,
        None,
    )
}

/// Full inner implementation for [`start_twitch_stream`] and
/// [`start_twitch_stream_detailed`], supporting RTMPS, RTMP, SRT (`-f mpegts`),
/// and optional single-encode multi-destination simulcast (`-f tee`).
#[allow(clippy::too_many_arguments)]
pub fn start_twitch_stream_detailed_impl(
    app: &AppState,
    ingest_url: String,
    stream_key: String,
    bitrate_kbps: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
    audio_device: Option<String>,
    simulcast_targets: Option<Vec<String>>,
) -> Result<StreamStatusDto, String> {
    let target_bitrate = bitrate_kbps.unwrap_or(DEFAULT_STREAM_BITRATE_KBPS);
    let target_width = width.unwrap_or(DEFAULT_STREAM_WIDTH);
    let target_height = height.unwrap_or(DEFAULT_STREAM_HEIGHT);
    let target_fps = fps.unwrap_or(DEFAULT_STREAM_FPS);

    let secret = StreamSecretKey::new(stream_key.trim());
    let (protocol, trimmed_ingest) = validate_stream_url(&ingest_url)
        .map_err(|err| redact_with_secrets(&err, std::slice::from_ref(&secret)))?;
    let validated_simulcast = validate_simulcast_targets(simulcast_targets.as_deref())
        .map_err(|err| redact_with_secrets(&err, std::slice::from_ref(&secret)))?;
    let all_secrets = collect_redaction_secrets(&trimmed_ingest, &secret, &validated_simulcast);

    validate_stream_dimensions(target_width, target_height, target_fps)
        .map_err(|err| redact_with_secrets(&err, &all_secrets))?;

    let config = build_validated_endpoint_config(&trimmed_ingest, secret.clone(), target_bitrate)
        .map_err(|err| redact_with_secrets(&err, &all_secrets))?;
    if is_program_mix_audio(audio_device.as_deref()) {
        return start_program_mix_stream(
            app,
            protocol,
            trimmed_ingest,
            config,
            &secret,
            validated_simulcast,
            target_bitrate,
            target_width,
            target_height,
            target_fps,
        );
    }
    let target = ReconnectTarget {
        protocol,
        ingest_url: trimmed_ingest.clone(),
        stream_key: secret.clone(),
        simulcast_targets: validated_simulcast.clone(),
        bitrate_kbps: target_bitrate,
        width: target_width,
        height: target_height,
        fps: target_fps,
        program_mix: false,
        audio_device,
    };

    // Validate audio device & args before touching running state or spawning ffmpeg.
    let _ = build_stream_ffmpeg_args(
        &target.ingest_url,
        &target.stream_key,
        target.bitrate_kbps,
        target.width,
        target.height,
        target.fps,
        target.audio_device.as_deref(),
        simulcast_targets.as_deref(),
    )?;

    let mut streamer = BroadcastStreamer::new(config)
        .map_err(|err| redact_with_secrets(&err.to_string(), &all_secrets))?;
    streamer
        .start()
        .map_err(|err| redact_with_secrets(&err.to_string(), &all_secrets))?;

    if resolve_ffmpeg_binary().is_none() {
        return Err(
            "ffmpeg binary not found (checked /opt/homebrew/bin/ffmpeg, /usr/local/bin/ffmpeg, and PATH)"
                .to_owned(),
        );
    }

    let mut proc_guard = match app.twitch_stream.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    // Always clean up any previous child process before spawning a new one.
    proc_guard.stop();

    let transport = match spawn_transport_for_target(&target) {
        Ok(t) => t,
        Err(err) => {
            let redacted = redact_with_secrets(&err, &all_secrets);
            proc_guard.record_offline_error(redacted.clone());
            return Err(redacted);
        }
    };

    if let Err(err) = streamer.on_connected(current_unix_ms()) {
        transport.shutdown();
        return Err(redact_with_secrets(&err.to_string(), &all_secrets));
    }

    proc_guard.protocol = protocol;
    proc_guard.ingest_url = redact_url_secrets(&trimmed_ingest);
    proc_guard.bitrate_kbps = target_bitrate;
    proc_guard.width = target_width;
    proc_guard.height = target_height;
    proc_guard.fps = target_fps;
    proc_guard.encoder = selected_video_encoder().to_owned();
    proc_guard.simulcast_count = validated_simulcast.len();
    proc_guard.lifecycle = StreamLifecycle::Live {
        streamer,
        transport,
        frames_pushed: 0,
        target,
    };

    Ok(proc_guard.status_dto())
}

/// [`start_twitch_stream_detailed_impl`] with the program mix as audio: the
/// stream goes live now, and the paced encoder starts on the first pushed frame
/// (it needs a picture for tick 0).
#[allow(clippy::too_many_arguments)]
fn start_program_mix_stream(
    app: &AppState,
    protocol: IngestProtocol,
    trimmed_ingest: String,
    config: StreamEndpointConfig,
    secret: &StreamSecretKey,
    simulcast_targets: Vec<StreamDestination>,
    bitrate_kbps: u32,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<StreamStatusDto, String> {
    let all_secrets = collect_redaction_secrets(&trimmed_ingest, secret, &simulcast_targets);
    let target = ReconnectTarget {
        protocol,
        ingest_url: trimmed_ingest.clone(),
        stream_key: secret.clone(),
        simulcast_targets: simulcast_targets.clone(),
        bitrate_kbps,
        width,
        height,
        fps,
        program_mix: true,
        audio_device: None,
    };
    let mut streamer = BroadcastStreamer::new(config)
        .map_err(|err| redact_with_secrets(&err.to_string(), &all_secrets))?;
    streamer
        .start()
        .map_err(|err| redact_with_secrets(&err.to_string(), &all_secrets))?;
    let transport = spawn_transport_for_target(&target)?;
    let mut proc_guard = match app.twitch_stream.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    proc_guard.stop();
    streamer
        .on_connected(current_unix_ms())
        .map_err(|err| redact_with_secrets(&err.to_string(), &all_secrets))?;
    proc_guard.protocol = protocol;
    proc_guard.ingest_url = redact_url_secrets(&trimmed_ingest);
    proc_guard.bitrate_kbps = bitrate_kbps;
    proc_guard.width = width;
    proc_guard.height = height;
    proc_guard.fps = fps;
    proc_guard.encoder = selected_video_encoder().to_owned();
    proc_guard.simulcast_count = simulcast_targets.len();
    proc_guard.lifecycle = StreamLifecycle::Live {
        streamer,
        transport,
        frames_pushed: 0,
        target,
    };
    Ok(proc_guard.status_dto())
}

/// Frame push for a program-mix stream: start the paced encoder on the
/// first frame, then only swap frames in. Every error is redacted.
fn push_program_mix_frame(
    app: &AppState,
    proc_guard: &mut TwitchStreamProcess,
    frame_bytes: &[u8],
) -> Result<u64, String> {
    let running_failure = match &mut proc_guard.lifecycle {
        StreamLifecycle::Live {
            transport: StreamTransport::ProgramMixRunning(encoder),
            frames_pushed,
            ..
        } => match encoder.error() {
            Some(err) => {
                let tail = encoder.stderr_tail();
                if tail.is_empty() {
                    Some(format!("program-mix stream stopped: {err}"))
                } else {
                    Some(format!("program-mix stream stopped: {err} ({tail})"))
                }
            }
            None => {
                encoder.push_frame(frame_bytes.to_vec());
                *frames_pushed = frames_pushed.saturating_add(1);
                return Ok(*frames_pushed);
            }
        },
        StreamLifecycle::Live {
            transport: StreamTransport::ProgramMixPending(_),
            ..
        } => None,
        _ => return Err("cannot push stream frame while stream is not live".to_owned()),
    };

    if let Some(raw_msg) = running_failure {
        let redacted = proc_guard.fail_live(&raw_msg);
        return Err(redacted);
    }

    // Transition ProgramMixPending -> ProgramMixRunning (or Failed on start error).
    let prev = std::mem::replace(
        &mut proc_guard.lifecycle,
        StreamLifecycle::Offline { last_error: None },
    );
    let StreamLifecycle::Live {
        streamer,
        transport: StreamTransport::ProgramMixPending(pending),
        frames_pushed,
        target,
    } = prev
    else {
        proc_guard.lifecycle = prev;
        return Err("cannot push stream frame while stream is not live".to_owned());
    };

    match crate::paced_encoder::PacedEncoder::start(
        &pending.ffmpeg,
        pending.fps,
        &["-hide_banner".into(), "-loglevel".into(), "error".into()],
        &pending.output_args,
        &app.broadcast_audio,
        frame_bytes.to_vec(),
    ) {
        Ok(encoder) => {
            let next_count = frames_pushed.saturating_add(1);
            proc_guard.lifecycle = StreamLifecycle::Live {
                streamer,
                transport: StreamTransport::ProgramMixRunning(encoder),
                frames_pushed: next_count,
                target,
            };
            Ok(next_count)
        }
        Err(err) => {
            let raw_msg = format!("program-mix stream stopped: {err}");
            let watchdog = ReconnectWatchdog::new(streamer.config().max_reconnect_attempts);
            let (next_lifecycle, msg) = transition_after_transport_error(
                streamer,
                watchdog,
                target,
                current_unix_ms(),
                &raw_msg,
            );
            proc_guard.lifecycle = next_lifecycle;
            Err(msg)
        }
    }
}

/// Inner implementation for [`stop_twitch_stream`].
pub fn stop_twitch_stream_impl(app: &AppState) -> Result<StreamStatusDto, String> {
    let mut proc_guard = match app.twitch_stream.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    proc_guard.stop();
    Ok(proc_guard.status_dto())
}

/// Inner implementation for [`get_stream_status`].
pub fn get_stream_status_impl(app: &AppState) -> Result<StreamStatusDto, String> {
    let mut proc_guard = match app.twitch_stream.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    proc_guard.poll_child_health();
    Ok(proc_guard.status_dto())
}

/// Maximum accepted encoded JPEG frame size (8 MiB).
const MAX_JPEG_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Inner implementation for [`push_stream_frame`].
pub fn push_stream_frame_impl(app: &AppState, frame_bytes: &[u8]) -> Result<u64, String> {
    let mut proc_guard = match app.twitch_stream.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };

    proc_guard.poll_child_health();

    if frame_bytes.len() < 2 || frame_bytes[0] != 0xFF || frame_bytes[1] != 0xD8 {
        return Err("stream frame must be a valid JPEG payload (missing SOI header)".to_owned());
    }
    if frame_bytes.len() > MAX_JPEG_FRAME_BYTES {
        return Err(format!(
            "JPEG frame exceeds maximum size of {MAX_JPEG_FRAME_BYTES} bytes (got {})",
            frame_bytes.len()
        ));
    }

    match &mut proc_guard.lifecycle {
        StreamLifecycle::Live {
            transport: StreamTransport::ProgramMixPending(_) | StreamTransport::ProgramMixRunning(_),
            ..
        } => push_program_mix_frame(app, &mut proc_guard, frame_bytes),
        StreamLifecycle::Live {
            transport:
                StreamTransport::Direct {
                    frame_tx,
                    writer_error,
                    stderr_tail,
                    ..
                },
            frames_pushed,
            ..
        } => match frame_tx.try_send(frame_bytes.to_vec()) {
            Ok(()) => {
                *frames_pushed = frames_pushed.saturating_add(1);
                let count = *frames_pushed;
                if count == 1 || count % 60 == 0 {
                    eprintln!(
                        "[chromaticity][stream] pushed frame #{} ({} bytes)",
                        count,
                        frame_bytes.len()
                    );
                }
                Ok(count)
            }
            Err(TrySendError::Full(_)) => {
                // Drop frame under backpressure instead of blocking the Tauri IPC thread.
                Ok(*frames_pushed)
            }
            Err(TrySendError::Disconnected(_)) => {
                let writer_err = match writer_error.lock() {
                    Ok(g) => g.clone(),
                    Err(p) => p.into_inner().clone(),
                }
                .unwrap_or_else(|| "ffmpeg stdin pipe closed".to_owned());
                let stderr_excerpt = read_stderr_tail_buf(stderr_tail);
                let raw_msg = if stderr_excerpt.is_empty() {
                    format!("failed to write JPEG frame to ffmpeg stdin: {writer_err}")
                } else {
                    format!(
                        "failed to write JPEG frame to ffmpeg stdin: {writer_err} ({stderr_excerpt})"
                    )
                };
                let redacted = proc_guard.fail_live(&raw_msg);
                Err(redacted)
            }
        },
        StreamLifecycle::Offline { .. }
        | StreamLifecycle::Reconnecting { .. }
        | StreamLifecycle::Failed { .. } => {
            Err("cannot push stream frame while stream is not live".to_owned())
        }
    }
}

/// Start a live RTMPS/RTMP/SRT broadcast stream via external `ffmpeg`, with
/// optional single-encode multi-destination simulcast (`-f tee`).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn start_twitch_stream(
    app_state: State<'_, AppState>,
    ingest_url: String,
    stream_key: String,
    bitrate_kbps: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
    audio_device: Option<String>,
    simulcast_targets: Option<Vec<String>>,
) -> Result<StreamStatusDto, String> {
    start_twitch_stream_detailed_impl(
        app_state.inner(),
        ingest_url,
        stream_key,
        bitrate_kbps,
        width,
        height,
        fps,
        audio_device,
        simulcast_targets,
    )
}

/// Detailed live broadcast starter supporting RTMPS/RTMP/SRT and optional
/// single-encode multi-destination simulcast (`simulcast_targets`).
#[allow(clippy::too_many_arguments)]
pub fn start_twitch_stream_detailed(
    app_state: State<'_, AppState>,
    ingest_url: String,
    stream_key: String,
    bitrate_kbps: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
    audio_device: Option<String>,
    simulcast_targets: Option<Vec<String>>,
) -> Result<StreamStatusDto, String> {
    start_twitch_stream_detailed_impl(
        app_state.inner(),
        ingest_url,
        stream_key,
        bitrate_kbps,
        width,
        height,
        fps,
        audio_device,
        simulcast_targets,
    )
}

/// Stop the active Twitch broadcast stream and reap any running `ffmpeg` child.
#[tauri::command]
pub fn stop_twitch_stream(app_state: State<'_, AppState>) -> Result<StreamStatusDto, String> {
    stop_twitch_stream_impl(app_state.inner())
}

/// Return the current live broadcast status snapshot (stream key is never included).
#[tauri::command]
pub fn get_stream_status(app_state: State<'_, AppState>) -> Result<StreamStatusDto, String> {
    get_stream_status_impl(app_state.inner())
}

/// Pipe one JPEG frame into the active encoder (`image2pipe` / `mjpeg`)
/// via Tauri v2 raw binary IPC (`InvokeBody::Raw`), avoiding JSON serialization.
#[tauri::command]
pub fn push_stream_frame(
    app_state: State<'_, AppState>,
    request: tauri::ipc::Request<'_>,
) -> Result<u64, String> {
    let result = match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => push_stream_frame_impl(app_state.inner(), bytes),
        tauri::ipc::InvokeBody::Json(_) => {
            Err("push_stream_frame requires raw binary Uint8Array/ArrayBuffer body".to_owned())
        }
    };
    if let Err(ref err) = result {
        eprintln!("[chromaticity][stream] push_stream_frame error: {err}");
    }
    result
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-NET-HARDENING (T1) — validates Twitch RTMPS endpoint
    //! validation, ffmpeg VideoToolbox/FLV argument construction, stream-key
    //! redaction on error outputs, and safe idle status/stop behavior.
    //! Evidence: EV-INTEGRATION-MATRIX (T1) — validates StreamLifecycle
    //! ReconnectWatchdog backoff transitions (Live -> Reconnecting -> Failed)
    //! and explicit Reconnecting -> Offline stop handling.

    use super::*;
    use chromaticity_runtime::broadcast_stream::REDACTED_SECRET_PLACEHOLDER;

    #[test]
    fn endpoint_config_rejects_empty_key_and_invalid_scheme_and_accepts_twitch_rtmps() {
        let empty_key_err = build_validated_endpoint_config(
            "rtmps://live.twitch.tv/app",
            StreamSecretKey::new("   "),
            6_000,
        )
        .unwrap_err();
        assert!(
            empty_key_err.contains("stream key"),
            "unexpected error for empty key: {empty_key_err}"
        );

        let bad_scheme_err = build_validated_endpoint_config(
            "http://live.twitch.tv/app",
            StreamSecretKey::new("live_12345_secret"),
            6_000,
        )
        .unwrap_err();
        assert!(
            bad_scheme_err.contains("rtmps://"),
            "unexpected error for bad scheme: {bad_scheme_err}"
        );
        assert!(
            !bad_scheme_err.contains("live_12345_secret"),
            "secret key leaked into validation error"
        );

        let valid = build_validated_endpoint_config(
            "rtmps://live.twitch.tv/app",
            StreamSecretKey::new("live_12345_secret"),
            6_000,
        )
        .unwrap();
        assert_eq!(valid.protocol, StreamProtocol::Rtmps);
        assert_eq!(valid.ingest_url, "rtmps://live.twitch.tv/app");
        assert_eq!(valid.target_bitrate_kbps, 6_000);
        assert_eq!(
            format!("{:?}", valid.stream_key),
            REDACTED_SECRET_PLACEHOLDER
        );
    }

    #[test]
    fn build_twitch_ffmpeg_args_configures_videotoolbox_flv_and_redacts_errors() {
        let secret_raw = "live_987654321_superSecretKey";
        let secret = StreamSecretKey::new(secret_raw);
        let args = build_twitch_ffmpeg_args(
            "rtmps://live.twitch.tv/app/",
            &secret,
            6_000,
            1920,
            1080,
            60,
            None,
        )
        .unwrap();

        assert!(args.windows(2).any(|w| w == ["-f", "image2pipe"]));
        assert!(args.windows(2).any(|w| w == ["-vcodec", "mjpeg"]));
        assert!(args.windows(2).any(|w| w == ["-r", "60"]));
        assert!(args.windows(2).any(|w| w == ["-i", "pipe:0"]));
        assert!(args.windows(2).any(|w| w == ["-b:v", "6000k"]));
        assert!(args.windows(2).any(|w| w == ["-maxrate", "6000k"]));
        assert!(args.windows(2).any(|w| w == ["-bufsize", "12000k"]));
        assert!(args.windows(2).any(|w| w == ["-g", "120"]));
        assert!(args.windows(2).any(|w| w == ["-c:a", "aac"]));
        assert!(args.windows(2).any(|w| w == ["-b:a", "160k"]));
        assert!(args.windows(2).any(|w| w == ["-ar", "44100"]));
        assert!(args.windows(2).any(|w| w == ["-ac", "2"]));
        assert!(args.windows(2).any(|w| w == ["-map", "0:v:0"]));
        assert!(args.windows(2).any(|w| w == ["-map", "1:a:0"]));
        assert!(args.windows(2).any(|w| w == ["-f", "flv"]));

        let parsed = parse_avfoundation_audio_devices(
            "[AVFoundation indev @ 0x1] AVFoundation video devices:\n\
             [AVFoundation indev @ 0x1] [0] FaceTime HD Camera\n\
             [AVFoundation indev @ 0x1] AVFoundation audio devices:\n\
             [AVFoundation indev @ 0x1] [0] MacBook Pro Microphone\n\
             [AVFoundation indev @ 0x1] [1] DDJ-FLX10\n",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].value, ":0");
        assert_eq!(parsed[0].label, "MacBook Pro Microphone (:0)");
        assert_eq!(parsed[1].value, ":1");
        assert_eq!(parsed[1].label, "DDJ-FLX10 (:1)");

        #[cfg(target_os = "macos")]
        {
            assert!(args.windows(2).any(|w| w == ["-c:v", "h264_videotoolbox"]));
            assert!(args.windows(2).any(|w| w == ["-realtime", "true"]));
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert!(args.windows(2).any(|w| w == ["-c:v", "libx264"]));
        }

        // Trailing slash on ingest URL must be trimmed before appending the key.
        assert_eq!(
            args.last().map(String::as_str),
            Some("rtmps://live.twitch.tv/app/live_987654321_superSecretKey")
        );

        // Simulated ffmpeg error line containing the full destination URL must scrub the key.
        let raw_stderr = format!("rtmps://live.twitch.tv/app/{secret_raw}: Input/output error");
        let scrubbed = secret.redact_in_text(&raw_stderr);
        assert!(!scrubbed.contains(secret_raw));
        assert!(scrubbed.contains(REDACTED_SECRET_PLACEHOLDER));
    }

    #[test]
    fn get_stream_status_and_stop_twitch_stream_are_safe_when_idle() {
        let app = AppState::new();

        let status = get_stream_status_impl(&app).unwrap();
        assert_eq!(status.state, "offline");
        assert!(!status.is_live);
        assert_eq!(status.protocol, "rtmps");
        assert_eq!(status.frames_pushed, 0);
        assert_eq!(status.encoder, selected_video_encoder());
        assert!(status.last_error.is_none());

        let stopped = stop_twitch_stream_impl(&app).unwrap();
        assert_eq!(stopped.state, "offline");
        assert!(!stopped.is_live);
        assert_eq!(stopped.frames_pushed, 0);

        // Pushing a frame while idle fails cleanly without panicking.
        let frame_bytes = vec![0xFF_u8, 0xD8, 0xFF, 0xD9];
        let push_err = push_stream_frame_impl(&app, &frame_bytes).unwrap_err();
        assert!(push_err.contains("not live"));
    }

    #[test]
    fn program_mix_is_its_own_choice_and_builds_flv_output_args() {
        assert!(is_program_mix_audio(Some(" program-mix ")));
        assert!(!is_program_mix_audio(Some(":0")));
        assert!(!is_program_mix_audio(None));
        let args = program_mix_output_args("rtmp://x/app/KEY", 6000, 1280, 720, 30);
        assert_eq!(args.last().map(String::as_str), Some("rtmp://x/app/KEY"));
        let has = |pair: [&str; 2]| args.windows(2).any(|w| w == pair);
        assert!(has(["-f", "flv"]));
        assert!(has(["-c:a", "aac"]));
        assert!(has(["-ar", "44100"]));
        assert!(has(["-g", "60"]));
        assert!(has(["-bufsize", "12000k"]));
        assert!(
            !args
                .iter()
                .any(|a| a.contains("anullsrc") || a.contains("avfoundation"))
        );
        // Inputs (and their -map) come from the paced encoder, not here.
        assert!(!args.iter().any(|a| a == "-i" || a == "-map"));
    }

    #[test]
    fn build_twitch_ffmpeg_args_handles_audio_device_and_rejects_unsafe_values() {
        let secret_raw = "live_audio_test_secret_key";
        let secret = StreamSecretKey::new(secret_raw);

        // None and whitespace-only fall back to silent anullsrc.
        for empty_opt in [None, Some(""), Some("   ")] {
            let args = build_twitch_ffmpeg_args(
                "rtmps://live.twitch.tv/app",
                &secret,
                6_000,
                1280,
                720,
                30,
                empty_opt,
            )
            .unwrap();
            assert!(args.windows(2).any(|w| w == ["-f", "lavfi"]));
            assert!(
                args.windows(2)
                    .any(|w| w == ["-i", "anullsrc=channel_layout=stereo:sample_rate=44100"])
            );
            assert!(!args.iter().any(|a| a == "avfoundation"));
        }

        // Valid audio device selects avfoundation on macOS (and anullsrc elsewhere).
        let with_device = build_twitch_ffmpeg_args(
            "rtmps://live.twitch.tv/app",
            &secret,
            6_000,
            1280,
            720,
            30,
            Some("  :0  "),
        )
        .unwrap();
        #[cfg(target_os = "macos")]
        {
            assert!(with_device.windows(2).any(|w| w == ["-f", "avfoundation"]));
            assert!(with_device.windows(2).any(|w| w == ["-i", ":0"]));
            assert!(!with_device.iter().any(|a| a.contains("anullsrc")));
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert!(with_device.windows(2).any(|w| w == ["-f", "lavfi"]));
        }

        // Named device with spaces, hyphens, and underscores is normalized to `:name` audio-only.
        let named = build_twitch_ffmpeg_args(
            "rtmps://live.twitch.tv/app",
            &secret,
            6_000,
            1280,
            720,
            30,
            Some("BlackHole 2ch_main-1"),
        )
        .unwrap();
        #[cfg(target_os = "macos")]
        {
            assert!(
                named
                    .windows(2)
                    .any(|w| w == ["-i", ":BlackHole 2ch_main-1"])
            );
        }

        // Unsafe device strings (including `0:1` video+audio prefix) are rejected cleanly.
        let too_long = "a".repeat(MAX_AUDIO_DEVICE_LEN + 1);
        for unsafe_dev in [
            "-f",
            "-i",
            "--evil",
            "0:1",
            ":0:1",
            ":",
            ":0;rm -rf /",
            "dev|pipe",
            &too_long,
        ] {
            let err = build_twitch_ffmpeg_args(
                "rtmps://live.twitch.tv/app",
                &secret,
                6_000,
                1280,
                720,
                30,
                Some(unsafe_dev),
            )
            .unwrap_err();
            assert!(!err.contains(secret_raw), "secret leaked into error: {err}");
        }
    }

    #[test]
    fn stream_lifecycle_keeps_state_name_and_is_live_in_lockstep_across_transitions() {
        let secret_raw = "live_state_machine_secret_xyz";
        let config = build_validated_endpoint_config(
            "rtmps://live.twitch.tv/app",
            StreamSecretKey::new(secret_raw),
            6_000,
        )
        .unwrap();
        let mut streamer = BroadcastStreamer::new(config.clone()).unwrap();
        streamer.start().unwrap();
        streamer.on_connected(1_000).unwrap();

        let mut proc = TwitchStreamProcess::new();
        // Offline invariant
        let off = proc.status_dto();
        assert_eq!(proc.state_name(), "offline");
        assert_eq!(off.state, "offline");
        assert!(!off.is_live);
        assert!(!proc.is_accepting_frames());

        // Live (ProgramMixPending) invariant
        proc.lifecycle = StreamLifecycle::Live {
            streamer,
            transport: StreamTransport::ProgramMixPending(PendingProgramMix {
                ffmpeg: PathBuf::from("/nonexistent/ffmpeg"),
                output_args: vec![],
                fps: 30,
            }),
            frames_pushed: 7,
            target: ReconnectTarget {
                protocol: IngestProtocol::Rtmps,
                ingest_url: config.ingest_url.clone(),
                stream_key: config.stream_key.clone(),
                simulcast_targets: Vec::new(),
                bitrate_kbps: 6_000,
                width: 1280,
                height: 720,
                fps: 30,
                program_mix: true,
                audio_device: None,
            },
        };
        let live = proc.status_dto();
        assert_eq!(proc.state_name(), "live");
        assert_eq!(live.state, "live");
        assert!(live.is_live);
        assert!(proc.is_accepting_frames());
        assert_eq!(live.frames_pushed, 7);
        assert!(live.last_error.is_none());

        // First transport error transitions Live -> Reconnecting with secret redaction
        let redacted = proc.fail_live(&format!("rtmps://live.twitch.tv/app/{secret_raw}: broken"));
        assert!(!redacted.contains(secret_raw));
        assert!(redacted.contains(REDACTED_SECRET_PLACEHOLDER));
        let reconnecting = proc.status_dto();
        assert_eq!(proc.state_name(), "reconnecting");
        assert_eq!(reconnecting.state, "reconnecting");
        assert!(!reconnecting.is_live);
        assert!(!proc.is_accepting_frames());
        assert_eq!(reconnecting.frames_pushed, 0);
        assert_eq!(reconnecting.last_error.as_deref(), Some(redacted.as_str()));

        // Exhausting remaining watchdog retries transitions Reconnecting -> Failed
        for _ in 0..config.max_reconnect_attempts {
            let _ = proc.fail_live(&format!("rtmps://live.twitch.tv/app/{secret_raw}: broken"));
        }
        let failed = proc.status_dto();
        assert_eq!(proc.state_name(), "failed");
        assert_eq!(failed.state, "failed");
        assert!(!failed.is_live);
        assert!(!proc.is_accepting_frames());
        assert_eq!(failed.frames_pushed, 0);
        assert!(
            failed
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("exhausted") && !e.contains(secret_raw))
        );

        // Stop transitions Failed -> Offline cleanly
        proc.stop();
        let after_stop = proc.status_dto();
        assert_eq!(proc.state_name(), "offline");
        assert_eq!(after_stop.state, "offline");
        assert!(!after_stop.is_live);
        assert!(after_stop.last_error.is_none());
    }

    #[test]
    fn stream_lifecycle_watchdog_transitions_live_to_reconnecting_to_failed_and_stop_to_offline() {
        let secret_raw = "live_watchdog_secret_abc";
        let config = build_validated_endpoint_config(
            "rtmps://live.twitch.tv/app",
            StreamSecretKey::new(secret_raw),
            6_000,
        )
        .unwrap();
        assert_eq!(config.max_reconnect_attempts, 3);

        let make_live = || {
            let mut streamer = BroadcastStreamer::new(config.clone()).unwrap();
            streamer.start().unwrap();
            streamer.on_connected(1_000).unwrap();
            let mut proc = TwitchStreamProcess::new();
            proc.lifecycle = StreamLifecycle::Live {
                streamer,
                transport: StreamTransport::ProgramMixPending(PendingProgramMix {
                    ffmpeg: PathBuf::from("/nonexistent/ffmpeg"),
                    output_args: vec![],
                    fps: 30,
                }),
                frames_pushed: 12,
                target: ReconnectTarget {
                    protocol: IngestProtocol::Rtmps,
                    ingest_url: config.ingest_url.clone(),
                    stream_key: config.stream_key.clone(),
                    simulcast_targets: Vec::new(),
                    bitrate_kbps: 6_000,
                    width: 1280,
                    height: 720,
                    fps: 30,
                    program_mix: true,
                    audio_device: None,
                },
            };
            proc
        };

        // Path A: Live -> Reconnecting (attempts 1, 2, 3 with exponential backoff) -> Failed.
        let mut proc = make_live();
        let err1 = proc.handle_transport_failure_at(
            10_000,
            &format!("rtmps://live.twitch.tv/app/{secret_raw}: reset by peer"),
        );
        assert!(!err1.contains(secret_raw));
        assert!(err1.contains(REDACTED_SECRET_PLACEHOLDER));
        assert!(err1.contains("attempt 1/3"));
        assert_eq!(proc.state_name(), "reconnecting");
        assert!(!proc.status_dto().is_live);
        assert_eq!(proc.status_dto().last_error.as_deref(), Some(err1.as_str()));
        match &proc.lifecycle {
            StreamLifecycle::Reconnecting {
                attempt,
                next_retry_at_ms,
                ..
            } => {
                assert_eq!(*attempt, 1);
                assert_eq!(*next_retry_at_ms, 11_000);
            }
            _ => panic!("expected Reconnecting after first failure"),
        }

        let err2 = proc.handle_transport_failure_at(11_000, "ingest timeout");
        assert!(err2.contains("attempt 2/3"));
        assert_eq!(proc.state_name(), "reconnecting");
        match &proc.lifecycle {
            StreamLifecycle::Reconnecting {
                attempt,
                next_retry_at_ms,
                ..
            } => {
                assert_eq!(*attempt, 2);
                assert_eq!(*next_retry_at_ms, 13_000);
            }
            _ => panic!("expected Reconnecting after second failure"),
        }

        let err3 = proc.handle_transport_failure_at(13_000, "ingest timeout");
        assert!(err3.contains("attempt 3/3"));
        assert_eq!(proc.state_name(), "reconnecting");
        match &proc.lifecycle {
            StreamLifecycle::Reconnecting {
                attempt,
                next_retry_at_ms,
                ..
            } => {
                assert_eq!(*attempt, 3);
                assert_eq!(*next_retry_at_ms, 17_000);
            }
            _ => panic!("expected Reconnecting after third failure"),
        }

        // Fourth failure exhausts watchdog (max_reconnect_attempts = 3) -> Failed.
        let err4 = proc.handle_transport_failure_at(17_000, "ingest unreachable");
        assert!(err4.contains("exhausted 3 reconnect attempts"));
        assert_eq!(proc.state_name(), "failed");
        let failed_dto = proc.status_dto();
        assert_eq!(failed_dto.state, "failed");
        assert!(!failed_dto.is_live);
        assert_eq!(failed_dto.last_error.as_deref(), Some(err4.as_str()));

        // Path B: Explicit stop() during Reconnecting transitions cleanly to Offline.
        let mut proc_b = make_live();
        let _ = proc_b.handle_transport_failure_at(20_000, "network drop");
        assert_eq!(proc_b.state_name(), "reconnecting");
        assert!(!proc_b.status_dto().is_live);
        proc_b.stop();
        let stopped_dto = proc_b.status_dto();
        assert_eq!(proc_b.state_name(), "offline");
        assert_eq!(stopped_dto.state, "offline");
        assert!(!stopped_dto.is_live);
        assert!(stopped_dto.last_error.is_none());
    }

    #[test]
    fn poll_child_health_respawns_reconnecting_to_live_and_fails_when_exhausted() {
        let secret_raw = "live_respawn_secret_987";
        let config = build_validated_endpoint_config(
            "rtmps://live.twitch.tv/app",
            StreamSecretKey::new(secret_raw),
            6_000,
        )
        .unwrap();

        let make_live = || {
            let mut streamer = BroadcastStreamer::new(config.clone()).unwrap();
            streamer.start().unwrap();
            streamer.on_connected(1_000).unwrap();
            let mut proc = TwitchStreamProcess::new();
            proc.lifecycle = StreamLifecycle::Live {
                streamer,
                transport: StreamTransport::ProgramMixPending(PendingProgramMix {
                    ffmpeg: PathBuf::from("/nonexistent/ffmpeg"),
                    output_args: vec![],
                    fps: 30,
                }),
                frames_pushed: 42,
                target: ReconnectTarget {
                    protocol: IngestProtocol::Rtmps,
                    ingest_url: config.ingest_url.clone(),
                    stream_key: config.stream_key.clone(),
                    simulcast_targets: Vec::new(),
                    bitrate_kbps: 6_000,
                    width: 1280,
                    height: 720,
                    fps: 30,
                    program_mix: true,
                    audio_device: None,
                },
            };
            proc
        };

        // Case 1: Reconnecting -> Live once backoff timer elapses and spawner succeeds.
        let mut proc = make_live();
        let _ = proc.handle_transport_failure_at(10_000, "broken pipe");
        assert_eq!(proc.state_name(), "reconnecting");

        // Before next_retry_at_ms (11_000), spawner must not fire.
        let mut spawn_calls = 0u32;
        proc.poll_child_health_at(10_500, |_| {
            spawn_calls += 1;
            Err("should not be called early".to_owned())
        });
        assert_eq!(spawn_calls, 0);
        assert_eq!(proc.state_name(), "reconnecting");

        // At next_retry_at_ms (11_000), spawner fires and transitions Reconnecting -> Live.
        proc.poll_child_health_at(11_000, |target| {
            spawn_calls += 1;
            assert_eq!(target.ingest_url, "rtmps://live.twitch.tv/app");
            assert_eq!(target.bitrate_kbps, 6_000);
            assert_eq!(target.width, 1280);
            assert_eq!(target.height, 720);
            assert_eq!(target.fps, 30);
            assert!(target.program_mix);
            // Debug output must never leak the stream key.
            let dbg = format!("{target:?}");
            assert!(!dbg.contains(secret_raw));
            assert!(dbg.contains(REDACTED_SECRET_PLACEHOLDER));
            Ok(StreamTransport::ProgramMixPending(PendingProgramMix {
                ffmpeg: PathBuf::from("/respawned/ffmpeg"),
                output_args: vec![],
                fps: target.fps,
            }))
        });
        assert_eq!(spawn_calls, 1);
        let live_dto = proc.status_dto();
        assert_eq!(proc.state_name(), "live");
        assert_eq!(live_dto.state, "live");
        assert!(live_dto.is_live);
        assert!(proc.is_accepting_frames());
        assert_eq!(live_dto.frames_pushed, 0);
        assert!(live_dto.last_error.is_none());

        // Case 2: Repeated respawn failures advance watchdog and transition Reconnecting -> Failed.
        let mut proc_fail = make_live();
        let _ = proc_fail.handle_transport_failure_at(10_000, "initial drop");
        assert_eq!(proc_fail.state_name(), "reconnecting");

        // Attempt 1 respawn at 11_000 fails -> schedules attempt 2 at 13_000.
        proc_fail.poll_child_health_at(11_000, |_| {
            Err(format!("rtmps://live.twitch.tv/app/{secret_raw}: refused"))
        });
        assert_eq!(proc_fail.state_name(), "reconnecting");
        let err_after_1 = proc_fail.status_dto().last_error.unwrap();
        assert!(!err_after_1.contains(secret_raw));
        assert!(err_after_1.contains(REDACTED_SECRET_PLACEHOLDER));
        assert!(err_after_1.contains("attempt 2/3"));

        // Attempt 2 respawn at 13_000 fails -> schedules attempt 3 at 17_000.
        proc_fail.poll_child_health_at(13_000, |_| Err("dns failure".to_owned()));
        assert_eq!(proc_fail.state_name(), "reconnecting");
        assert!(
            proc_fail
                .status_dto()
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("attempt 3/3"))
        );

        // Attempt 3 respawn at 17_000 fails -> retries exhausted -> Failed.
        proc_fail.poll_child_health_at(17_000, |_| {
            Err(format!("rtmps://live.twitch.tv/app/{secret_raw}: timeout"))
        });
        let failed_dto = proc_fail.status_dto();
        assert_eq!(proc_fail.state_name(), "failed");
        assert_eq!(failed_dto.state, "failed");
        assert!(!failed_dto.is_live);
        assert!(failed_dto.last_error.as_deref().is_some_and(|e| {
            e.contains("exhausted 3 reconnect attempts")
                && e.contains(REDACTED_SECRET_PLACEHOLDER)
                && !e.contains(secret_raw)
        }));
    }

    #[test]
    fn srt_url_validation_mpegts_args_and_passphrase_streamid_redaction() {
        let srt_url = "srt://ingest.example.com:9000?mode=caller&passphrase=s3cr3tPass!&streamid=#!::r=live/ch1,m=publish&latency=200000";
        let (proto, validated) = validate_stream_url(srt_url).unwrap();
        assert_eq!(proto, IngestProtocol::Srt);
        assert_eq!(proto.label(), "srt");
        assert_eq!(proto.ffmpeg_muxer(), "mpegts");
        assert_eq!(validated, srt_url);

        // Endpoint config accepts SRT even when stream_key is empty (credentials in query).
        let cfg =
            build_validated_endpoint_config(srt_url, StreamSecretKey::new(""), 6_000).unwrap();
        assert_eq!(cfg.target_bitrate_kbps, 6_000);

        // Direct ffmpeg args emit `-f mpegts` (never `-f flv`) and preserve the SRT URL verbatim.
        let args = build_stream_ffmpeg_args(
            srt_url,
            &StreamSecretKey::new(""),
            6_000,
            1920,
            1080,
            60,
            None,
            None,
        )
        .unwrap();
        assert!(args.windows(2).any(|w| w == ["-f", "mpegts"]));
        assert!(!args.windows(2).any(|w| w == ["-f", "flv"]));
        assert_eq!(args.last().map(String::as_str), Some(srt_url));

        // Program-mix helper also switches to `-f mpegts` for `srt://`.
        let pm_args = program_mix_output_args(srt_url, 6_000, 1280, 720, 30);
        assert!(pm_args.windows(2).any(|w| w == ["-f", "mpegts"]));
        assert!(!pm_args.windows(2).any(|w| w == ["-f", "flv"]));

        // Redaction scrubs `passphrase` and `streamid` in URLs, error lines, and StreamStatusDto.
        let redacted_url = redact_url_secrets(srt_url);
        assert!(!redacted_url.contains("s3cr3tPass!"));
        assert!(!redacted_url.contains("#!::r=live/ch1,m=publish"));
        assert!(redacted_url.contains("passphrase=[REDACTED]"));
        assert!(redacted_url.contains("streamid=[REDACTED]"));
        assert!(redacted_url.contains("mode=caller"));
        assert!(redacted_url.contains("latency=200000"));

        let stderr_line = format!("[srt @ 0x1] Connection failed for {srt_url}: I/O error");
        let target = ReconnectTarget {
            protocol: IngestProtocol::Srt,
            ingest_url: srt_url.to_owned(),
            stream_key: StreamSecretKey::new(""),
            simulcast_targets: Vec::new(),
            bitrate_kbps: 6_000,
            width: 1280,
            height: 720,
            fps: 30,
            program_mix: false,
            audio_device: None,
        };
        let scrubbed_stderr = target.redact_text(&stderr_line);
        assert!(!scrubbed_stderr.contains("s3cr3tPass!"));
        assert!(!scrubbed_stderr.contains("#!::r=live/ch1,m=publish"));
        assert!(scrubbed_stderr.contains(REDACTED_SECRET_PLACEHOLDER));

        // Debug representation of ReconnectTarget must never leak SRT credentials.
        let dbg = format!("{target:?}");
        assert!(!dbg.contains("s3cr3tPass!"));
        assert!(!dbg.contains("#!::r=live/ch1,m=publish"));

        // StreamStatusDto exposes `protocol: "srt"` and redacts `ingest_url`.
        let mut proc = TwitchStreamProcess::new();
        proc.protocol = IngestProtocol::Srt;
        proc.ingest_url = srt_url.to_owned();
        let dto = proc.status_dto();
        assert_eq!(dto.protocol, "srt");
        assert_eq!(dto.simulcast_count, 0);
        assert!(!dto.ingest_url.contains("s3cr3tPass!"));
        assert!(!dto.ingest_url.contains("#!::r=live/ch1,m=publish"));
        assert!(dto.ingest_url.contains("passphrase=[REDACTED]"));
        assert!(dto.ingest_url.contains("streamid=[REDACTED]"));
    }

    #[test]
    fn simulcast_tee_muxer_combines_mixed_rtmps_and_srt_targets_with_onfail_ignore() {
        let primary_key = StreamSecretKey::new("live_twitch_primary_secret");
        let youtube_target = "rtmps://a.rtmp.youtube.com/live2/yt-secret-key-999".to_owned();
        let srt_target =
            "srt://backup.example.com:9001?passphrase=srtBackupSecret&streamid=live/bkp".to_owned();
        let simulcast_list = vec![youtube_target.clone(), srt_target.clone()];

        let args = build_stream_ffmpeg_args(
            "rtmps://live.twitch.tv/app/",
            &primary_key,
            6_000,
            1920,
            1080,
            60,
            None,
            Some(&simulcast_list),
        )
        .unwrap();

        // Single-encode `-f tee` requires `-flags +global_header` and must not emit standalone `-f flv`.
        assert!(args.windows(2).any(|w| w == ["-flags", "+global_header"]));
        assert!(args.windows(2).any(|w| w == ["-f", "tee"]));
        assert!(!args.windows(2).any(|w| w == ["-f", "flv"]));
        assert!(!args.windows(2).any(|w| w == ["-f", "mpegts"]));

        let expected_tee = format!(
            "[f=flv:onfail=ignore]rtmps://live.twitch.tv/app/live_twitch_primary_secret|\
             [f=flv:onfail=ignore]{youtube_target}|\
             [f=mpegts:onfail=ignore]{srt_target}"
        );
        assert_eq!(args.last().map(String::as_str), Some(expected_tee.as_str()));

        // Verify ReconnectTarget preserves protocol & simulcast targets and redacts all secrets.
        let validated_simulcast = validate_simulcast_targets(Some(&simulcast_list)).unwrap();
        let config = build_validated_endpoint_config(
            "rtmps://live.twitch.tv/app",
            primary_key.clone(),
            6_000,
        )
        .unwrap();
        let mut streamer = BroadcastStreamer::new(config).unwrap();
        streamer.start().unwrap();
        streamer.on_connected(1_000).unwrap();

        let mut proc = TwitchStreamProcess::new();
        proc.protocol = IngestProtocol::Rtmps;
        proc.simulcast_count = validated_simulcast.len();
        proc.lifecycle = StreamLifecycle::Live {
            streamer,
            transport: StreamTransport::ProgramMixPending(PendingProgramMix {
                ffmpeg: PathBuf::from("/nonexistent/ffmpeg"),
                output_args: vec![],
                fps: 60,
            }),
            frames_pushed: 5,
            target: ReconnectTarget {
                protocol: IngestProtocol::Rtmps,
                ingest_url: "rtmps://live.twitch.tv/app".to_owned(),
                stream_key: primary_key,
                simulcast_targets: validated_simulcast,
                bitrate_kbps: 6_000,
                width: 1920,
                height: 1080,
                fps: 60,
                program_mix: true,
                audio_device: None,
            },
        };
        assert_eq!(proc.status_dto().simulcast_count, 2);

        // Transport failure redacts primary key, YouTube key, and SRT passphrase/streamid.
        let raw_err = format!(
            "tee error: rtmps://live.twitch.tv/app/live_twitch_primary_secret | {youtube_target} | {srt_target}"
        );
        let redacted = proc.handle_transport_failure_at(10_000, &raw_err);
        assert!(!redacted.contains("live_twitch_primary_secret"));
        assert!(!redacted.contains("yt-secret-key-999"));
        assert!(!redacted.contains("srtBackupSecret"));
        assert!(!redacted.contains("live/bkp"));

        // Reconnect respawn preserves protocol and all simulcast targets.
        proc.poll_child_health_at(11_000, |target| {
            assert_eq!(target.protocol, IngestProtocol::Rtmps);
            assert_eq!(target.simulcast_targets.len(), 2);
            assert_eq!(target.simulcast_targets[0].protocol, IngestProtocol::Rtmps);
            assert_eq!(target.simulcast_targets[1].protocol, IngestProtocol::Srt);
            Ok(StreamTransport::ProgramMixPending(PendingProgramMix {
                ffmpeg: PathBuf::from("/respawned/ffmpeg"),
                output_args: vec![],
                fps: target.fps,
            }))
        });
        assert_eq!(proc.state_name(), "live");
        assert_eq!(proc.status_dto().simulcast_count, 2);
    }

    #[test]
    fn rejects_invalid_schemes_shell_metacharacters_and_excess_simulcast_targets() {
        let invalid_urls = [
            "file:///etc/passwd",
            "http://live.twitch.tv/app",
            "https://live.twitch.tv/app",
            "ftp://example.com/live",
            "pipe:0",
            "rtmps://live.twitch.tv/app|rm -rf /",
            "rtmps://live.twitch.tv/app;whoami",
            "srt://ingest.example.com:9000?passphrase=$(id)",
            "srt://ingest.example.com:9000`uname`",
            "srt://ingest.example.com:9000[f=null]/dev/null",
            "srt://ingest.example.com:9000 with space",
            "srt://ingest.example.com:9000\nline2",
            "srt://:9000",
            "srt://ingest.example.com:0",
            "srt://ingest.example.com:99999",
            "",
        ];
        for bad in invalid_urls {
            assert!(
                validate_stream_url(bad).is_err(),
                "expected invalid stream URL to be rejected: {bad:?}"
            );
        }

        // More than MAX_SIMULCAST_TARGETS (3) must be rejected.
        let four_targets = vec![
            "rtmps://a.rtmp.youtube.com/live2/k1".to_owned(),
            "rtmps://fa723fc1b171.global-contribute.live-video.net/app/k2".to_owned(),
            "srt://ingest1.example.com:9000?passphrase=p1".to_owned(),
            "srt://ingest2.example.com:9000?passphrase=p2".to_owned(),
        ];
        let err = validate_simulcast_targets(Some(&four_targets)).unwrap_err();
        assert!(
            err.contains("at most 3"),
            "expected max-3 simulcast error, got: {err}"
        );

        // Exactly 3 valid targets must succeed.
        let three_targets = &four_targets[..3];
        let ok = validate_simulcast_targets(Some(three_targets)).unwrap();
        assert_eq!(ok.len(), 3);

        // Invalid scheme inside simulcast_targets is rejected cleanly.
        let bad_simulcast = vec!["file:///tmp/evil.flv".to_owned()];
        let bad_err = validate_simulcast_targets(Some(&bad_simulcast)).unwrap_err();
        assert!(bad_err.contains("simulcast target #1"));
    }
}
