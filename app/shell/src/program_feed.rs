// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! Mix program frames for the native stage output (milestone 4b).
//!
//! The Mix view composites its program in the webview. While the stage
//! output runs natively, Mix sends each composited frame as JPEG
//! (`push_program_frame`), the same encoding it already sends to the
//! recorder. [`ProgramFeed`] keeps the newest one; the native output loop
//! decodes it ([`decode_rgba`]) and draws it instead of the single active
//! scene for as long as frames keep arriving ([`FRESH_FOR`], the same idle
//! rule the canvas output window uses for its mirror).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

/// A program frame counts as live for this long after it arrived.
pub const FRESH_FOR: Duration = Duration::from_millis(1500);

/// Largest program frame accepted (8 MiB, as for stream frames).
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Largest decoded program frame (4K).
const MAX_DIM: usize = 3840;

#[derive(Debug)]
struct Latest {
    seq: u64,
    at: Instant,
    jpeg: Arc<Vec<u8>>,
}

/// The newest Mix program frame. See the module docs.
#[derive(Debug, Default)]
pub struct ProgramFeed {
    latest: Mutex<Option<Latest>>,
    next_seq: AtomicU64,
}

impl ProgramFeed {
    /// Store `jpeg` as the newest frame.
    ///
    /// # Errors
    ///
    /// Not a JPEG (no SOI marker) or larger than [`MAX_FRAME_BYTES`].
    pub fn push(&self, jpeg: &[u8]) -> Result<u64, String> {
        if jpeg.len() < 2 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
            return Err("program frame must be a JPEG (missing SOI marker)".into());
        }
        if jpeg.len() > MAX_FRAME_BYTES {
            return Err(format!(
                "program frame exceeds {MAX_FRAME_BYTES} bytes (got {})",
                jpeg.len()
            ));
        }
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let mut latest = match self.latest.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        *latest = Some(Latest {
            seq,
            at: Instant::now(),
            jpeg: Arc::new(jpeg.to_vec()),
        });
        Ok(seq)
    }

    /// The newest frame (`seq`, JPEG bytes) if it arrived within
    /// [`FRESH_FOR`] of `now`.
    #[must_use]
    pub fn fresh(&self, now: Instant) -> Option<(u64, Arc<Vec<u8>>)> {
        let latest = match self.latest.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        latest
            .as_ref()
            .filter(|l| now.saturating_duration_since(l.at) <= FRESH_FOR)
            .map(|l| (l.seq, Arc::clone(&l.jpeg)))
    }

    /// The newest frame whatever its age (for "hold the last Mix frame"),
    /// until [`Self::clear`] says Mix has closed.
    #[must_use]
    pub fn latest(&self) -> Option<(u64, Arc<Vec<u8>>)> {
        let latest = match self.latest.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        latest.as_ref().map(|l| (l.seq, Arc::clone(&l.jpeg)))
    }

    /// Forget the current frame (the output falls back to the scene).
    pub fn clear(&self) {
        match self.latest.lock() {
            Ok(mut g) => *g = None,
            Err(p) => *p.into_inner() = None,
        }
    }
}

/// Decode a JPEG to tightly packed RGBA8, row 0 at the top.
///
/// # Errors
///
/// Corrupt data, or dimensions beyond 4K.
pub fn decode_rgba(jpeg: &[u8]) -> Result<((u32, u32), Vec<u8>), String> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(MAX_DIM)
        .set_max_height(MAX_DIM);
    let mut decoder = JpegDecoder::new_with_options(jpeg, options);
    let pixels = decoder
        .decode()
        .map_err(|e| format!("program frame decode failed: {e:?}"))?;
    let info = decoder
        .info()
        .ok_or_else(|| "program frame has no image info".to_string())?;
    let size = (u32::from(info.width), u32::from(info.height));
    if pixels.len() != (size.0 as usize) * (size.1 as usize) * 4 {
        return Err(format!(
            "program frame decoded to {} bytes for {}x{}",
            pixels.len(),
            size.0,
            size.1
        ));
    }
    Ok((size, pixels))
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;

    /// A 16x8 solid red JPEG made by ffmpeg (`None` when ffmpeg is not
    /// installed, and the test then skips).
    fn red_jpeg() -> Option<Vec<u8>> {
        let ffmpeg = crate::commands::stream::resolve_ffmpeg_binary()?;
        let out = std::process::Command::new(ffmpeg)
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:s=16x8",
                "-frames:v",
                "1",
                "-q:v",
                "2",
                "-f",
                "mjpeg",
                "pipe:1",
            ])
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    }

    #[test]
    fn decodes_to_rgba_at_the_right_size() {
        let Some(jpeg) = red_jpeg() else {
            eprintln!("no ffmpeg; skipping");
            return;
        };
        let ((w, h), rgba) = decode_rgba(&jpeg).unwrap();
        assert_eq!((w, h), (16, 8));
        assert_eq!(rgba.len(), 16 * 8 * 4);
        let centre = &rgba[(4 * 16 + 8) * 4..(4 * 16 + 8) * 4 + 4];
        assert!(
            centre[0] > 240 && centre[1] < 20 && centre[2] < 20,
            "{centre:?}"
        );
        assert_eq!(centre[3], 255);
        assert!(decode_rgba(&[0xFF, 0xD8, 0x00]).is_err());
    }

    #[test]
    fn frames_are_fresh_only_for_a_while_and_must_be_jpeg() {
        let feed = ProgramFeed::default();
        assert!(feed.push(b"not a jpeg").is_err());
        let t0 = Instant::now();
        assert!(feed.fresh(t0).is_none());
        let seq = feed.push(&[0xFF, 0xD8, 1, 2]).unwrap();
        let (got, bytes) = feed.fresh(Instant::now()).unwrap();
        assert_eq!((got, bytes.len()), (seq, 4));
        assert!(feed.fresh(Instant::now() + FRESH_FOR * 2).is_none());
        assert_eq!(feed.push(&[0xFF, 0xD8]).unwrap(), seq + 1);
        // A stale frame is still the latest until Mix clears it.
        assert_eq!(feed.latest().unwrap().0, seq + 1);
        feed.clear();
        assert!(feed.fresh(Instant::now()).is_none());
        assert!(feed.latest().is_none());
    }
}
