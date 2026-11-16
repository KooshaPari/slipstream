//! macOS host capture — ScreenCaptureKit (`SCStream` + `SCContentFilter`).
//!
//! **STATUS: SCAFFOLD.** [`ScreenCaptureKitCapturer`] implements the crate's [`Capturer`] trait and
//! gates on TCC, but `next_frame` is a labelled `Err`: no `SCStream` is opened yet. See PR.md for
//! the staged follow-up (capture working -> encoder -> vdisplay -> input -> packaging).
//!
//! Why the shape below: ScreenCaptureKit hands every frame as a `CMSampleBuffer` whose image buffer
//! is an **IOSurface-backed CVPixelBuffer**. That is the macOS analogue of Linux dmabuf, with two
//! hard differences stated up front (PR.md §"Zero-copy reality"):
//!   * there is no dmabuf on macOS, so `FramePayload` has no macOS GPU variant to populate;
//!   * the CVPixelBuffer is only valid for the callback's duration unless retained, so the
//!     pipeline either retains it (`CFRetain`, then feed VideoToolbox directly) or copies once.
//! The intended final path retains the pixel buffer and hands it to VideoToolbox with
//! `VTCompressionSessionEncodeFrame` — one copy fewer than any CPU round trip, but still a
//! reference-count handoff rather than the Linux fd/GPU-handle pass.
#![allow(dead_code)] // scaffold: nothing in the host dispatches to it yet (PR.md follow-up 1).

pub mod ffi;
pub mod mode;

use anyhow::{anyhow, Result};
use ss_frame::CapturedFrame;

use crate::{CaptureTelemetry, Capturer};

/// Stable backend label for diagnostics/stats.
pub const BACKEND: &str = "screencapturekit";

/// A ScreenCaptureKit capturer for one display.
///
/// Real fields land with the SCStream wiring; the ones here are the ones the trait contract
/// genuinely needs now (the sanitized mode and the activity gate), so the struct is not a stub
/// that has to be rewritten wholesale.
pub struct ScreenCaptureKitCapturer {
    display_id: u32,
    mode: mode::DarwinCaptureMode,
    active: bool,
}

impl ScreenCaptureKitCapturer {
    /// Open capture for `display_id` (a `CGDirectDisplayID`). Fails early, with the exact panes to
    /// visit, when Screen Recording is not granted — ScreenCaptureKit otherwise returns a black
    /// stream with no error, which is the worst possible failure mode to debug remotely.
    pub fn open(display_id: u32, mode: mode::DarwinCaptureMode) -> Result<Self> {
        let tcc = ffi::tcc_state();
        if !tcc.can_capture() {
            return Err(anyhow!(
                "Screen Recording permission is not granted; enable it in {} and restart the host \
                 process (macOS caches the grant per process)",
                tcc.missing_panes().join(", ")
            ));
        }
        Ok(Self { display_id, mode: mode.sanitized(), active: false })
    }

    pub fn display_id(&self) -> u32 {
        self.display_id
    }

    pub fn mode(&self) -> mode::DarwinCaptureMode {
        self.mode
    }
}

impl Capturer for ScreenCaptureKitCapturer {
    fn next_frame(&mut self) -> Result<CapturedFrame> {
        Err(anyhow!(
            "darwin capture scaffold: SCStream/SCContentFilter not wired yet (see PR.md follow-up 1)"
        ))
    }

    fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    /// No frame has ever been delivered, so a pooling caller must never re-admit this capturer.
    fn is_alive(&self) -> bool {
        false
    }

    fn backend_name(&self) -> &'static str {
        BACKEND
    }

    fn telemetry(&self) -> CaptureTelemetry {
        CaptureTelemetry::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_sanitizes_mode_and_reports_backend() {
        // On CI/headless macOS the TCC preflight is false, so this may legitimately error; the
        // assertions that matter are the ones that hold either way.
        match ScreenCaptureKitCapturer::open(1, mode::DarwinCaptureMode { width: 1921, height: 1081, fps: 300 }) {
            Ok(c) => {
                assert_eq!(c.mode().width % 2, 0);
                assert_eq!(c.mode().fps, mode::MAX_FPS);
                assert_eq!(c.backend_name(), BACKEND);
                assert!(!c.is_alive());
            }
            Err(e) => {
                let msg = e.to_string();
                assert!(msg.contains("Screen Recording"), "unexpected error: {msg}");
            }
        }
    }
}
