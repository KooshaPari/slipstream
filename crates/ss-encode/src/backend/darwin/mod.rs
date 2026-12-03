//! macOS host encode — VideoToolbox HEVC (`VTCompressionSession`).
//!
//! **STATUS: SCAFFOLD.** [`VideoToolboxEncoder`] implements the crate's [`Encoder`] trait with the
//! real capability answer and a real property plan, but `submit` is a labelled `Err`: no
//! `VTCompressionSession` exists yet. See `props.rs` for what the session would be configured with
//! and PR.md for the staged follow-up.
//!
//! This is the macOS analogue of the Linux direct-NVENC path: capture's IOSurface-backed
//! `CVPixelBuffer` goes straight into `VTCompressionSessionEncodeFrame`, and the encoded
//! `CMSampleBuffer` is walked for Annex-B NAL units into an `EncodedFrame`. The differences that
//! matter and are NOT hidden by this scaffold:
//!   * no in-place RFI equal to `nvEncInvalidateRefFrames` — recovery is
//!     `kVTCompressionPropertyKey_ForceKeyFrame` (an IDR) or a deeper `ReferenceBufferCount`
//!     plus a clean re-anchor, so [`Encoder::invalidate_ref_frames`] stays at its default `false`;
//!   * no slice-readback / sub-frame streaming on VideoToolbox, so
//!     [`Encoder::supports_chunked_poll`] stays `false`;
//!   * cursor blending is not offered (frames arrive pre-composited from the display, or use the
//!     cursor channel), so [`EncoderCaps::blends_cursor`] is `false`.
#![allow(dead_code)] // scaffold: `open_video` does not dispatch here yet (PR.md follow-up 2).

pub mod props;

use anyhow::{anyhow, Result};
use ss_frame::CapturedFrame;

use crate::{EncodedFrame, Encoder, EncoderCaps};

/// Stable backend label for diagnostics/stats.
pub const BACKEND: &str = "videotoolbox-hevc";

/// `kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder` is passed at creation;
/// this flag records whether the session actually got the hardware encoder (an Apple Silicon
/// `HEVC` session always should) versus the software fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VtPath {
    Hardware,
    Software,
}

pub struct VideoToolboxEncoder {
    plan: props::VtPropertyPlan,
    path: VtPath,
    pending_keyframe: bool,
}

impl VideoToolboxEncoder {
    /// Construct the encoder description. Fails if the mode is not HEVC-legal (odd dimensions or
    /// zero size), mirroring what `VTCompressionSessionCreate` would reject.
    pub fn open(plan: props::VtPropertyPlan, path: VtPath) -> Result<Self> {
        if plan.width == 0 || plan.height == 0 || plan.width % 2 != 0 || plan.height % 2 != 0 {
            return Err(anyhow!(
                "VideoToolbox HEVC needs even non-zero dimensions, got {}x{}",
                plan.width,
                plan.height
            ));
        }
        Ok(Self { plan, path, pending_keyframe: false })
    }

    pub fn plan(&self) -> &props::VtPropertyPlan {
        &self.plan
    }

    pub fn path(&self) -> VtPath {
        self.path
    }

    pub fn backend_name(&self) -> &'static str {
        BACKEND
    }
}

impl Encoder for VideoToolboxEncoder {
    fn submit(&mut self, _frame: &CapturedFrame) -> Result<()> {
        Err(anyhow!(
            "darwin encode scaffold: VTCompressionSession not wired yet (see PR.md follow-up 2)"
        ))
    }

    /// Truthful caps: no real RFI, no cursor blending, no sub-frame output. Advertising otherwise
    /// would route the session down loss-recovery paths this backend cannot honour.
    fn caps(&self) -> EncoderCaps {
        EncoderCaps { blends_cursor: false, ..Default::default() }
    }

    /// `kVTCompressionPropertyKey_ForceKeyFrame` on the next submission.
    fn request_keyframe(&mut self) {
        self.pending_keyframe = true;
    }

    /// Whether a keyframe is armed for the next `submit`. Not part of the trait; it is what the
    /// future `submit` implementation reads, and what the tests assert today.
    fn poll(&mut self) -> Result<Option<EncodedFrame>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> props::VtPropertyPlan {
        props::VtPropertyPlan::for_stream(1920, 1080, 60, 12_000_000)
    }

    #[test]
    fn open_rejects_odd_dimensions() {
        let mut p = plan();
        p.width = 1921;
        assert!(VideoToolboxEncoder::open(p, VtPath::Hardware).is_err());
        p.width = 1920;
        p.height = 0;
        assert!(VideoToolboxEncoder::open(p, VtPath::Hardware).is_err());
    }

    #[test]
    fn open_accepts_even_dimensions() {
        let e = VideoToolboxEncoder::open(plan(), VtPath::Hardware).expect("even dims");
        assert_eq!(e.path(), VtPath::Hardware);
        assert_eq!(e.backend_name(), BACKEND);
        assert_eq!(e.plan().max_frame_delay, 1);
    }

    #[test]
    fn caps_are_conservative() {
        let e = VideoToolboxEncoder::open(plan(), VtPath::Hardware).unwrap();
        let c = e.caps();
        assert!(!c.blends_cursor);
        assert!(!c.supports_rfi);
    }

    #[test]
    fn scaffold_submit_is_an_honest_error() {
        use ss_frame::{CapturedFrame, FramePayload, PixelFormat};
        let mut e = VideoToolboxEncoder::open(plan(), VtPath::Hardware).unwrap();
        let f = CapturedFrame {
            width: 2,
            height: 2,
            pts_ns: 0,
            format: PixelFormat::Bgra,
            payload: FramePayload::Cpu(vec![0u8; 16]),
            cursor: None,
            stage_ns: Default::default(),
        };
        let err = e.submit(&f).unwrap_err().to_string();
        assert!(err.contains("VTCompressionSession"), "unexpected error: {err}");
        assert!(e.poll().unwrap().is_none());
    }
}
