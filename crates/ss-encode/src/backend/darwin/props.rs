//! VideoToolbox property / rate-control selection, as pure data.
//!
//! No `VTCompressionSession` in sight: this module decides *what* the session would be configured
//! with, so the decision is reviewable and unit-testable off a Mac. `mod.rs` is where the plan is
//! (eventually) applied to real `CFString` keys.
#![allow(dead_code)] // scaffold

/// Rate-control knobs the macOS analogue of the NVENC direct path needs, resolved up front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VtPropertyPlan {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// `kVTCompressionPropertyKey_AverageBitRate`.
    pub avg_bitrate_bps: u64,
    /// `kVTCompressionPropertyKey_RealTime` — always true for a stream host.
    pub real_time: bool,
    /// `kVTCompressionPropertyKey_EnableLowLatencyRateControl` (macOS 12+). This is what makes
    /// VideoToolbox behave like NVENC's low-latency preset: no frame reordering, one-frame delay.
    pub low_latency_rate_control: bool,
    /// `kVTCompressionPropertyKey_MaxFrameDelayCount` — 1 means "emit as soon as the frame is
    /// coded", i.e. the encoder never holds a queue.
    pub max_frame_delay: u32,
    /// `kVTCompressionPropertyKey_AllowFrameReordering` — must be false; B-frames are a latency
    /// tax no stream host pays.
    pub allow_frame_reordering: bool,
    /// `kVTCompressionPropertyKey_MaxKeyFrameInterval` in frames.
    pub keyframe_interval_frames: u32,
    /// `kVTCompressionPropertyKey_ReferenceBufferCount` — the DPB depth available for
    /// reference-frame-invalidation-style recovery (the sketch of NVENC/RFI on macOS).
    pub reference_buffer_count: u32,
}

pub const MIN_BITRATE_BPS: u64 = 1_500_000;
pub const MAX_BITRATE_BPS: u64 = 200_000_000;
pub const BITRATE_QUANTUM_BPS: u64 = 100_000;
pub const DEFAULT_KEYFRAME_SECS: u32 = 2;

/// A first-cut bitrate model: bits per pixel per frame, clamped and quantised. It exists so the
/// session has a defensible number when the client asks for a mode but no explicit bitrate; the
/// adaptive controller owns it afterwards.
pub fn bitrate_for(width: u32, height: u32, fps: u32, bits_per_pixel: f32) -> u64 {
    let bpp = if bits_per_pixel.is_finite() && bits_per_pixel > 0.0 { bits_per_pixel } else { 0.08 };
    let raw = (width as f64) * (height as f64) * (fps.max(1) as f64) * (bpp as f64);
    let clamped = (raw as u64).clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS);
    // Quantise UP to the quantum so a clamped floor cannot round to zero.
    clamped.div_ceil(BITRATE_QUANTUM_BPS) * BITRATE_QUANTUM_BPS
}

/// Keyframe interval in frames for a given GOP length in seconds.
pub fn keyframe_interval(fps: u32, secs: u32) -> u32 {
    fps.max(1).saturating_mul(secs.max(1))
}

/// How many past frames a reference invalidation can legitimately target, given the DPB depth.
/// VideoToolbox cannot express NVENC's `nvEncInvalidateRefFrames`, but it can be told to keep a
/// deeper reference buffer and then forced to code a clean P-frame against an older reference by
/// reconfiguring — this is the upper bound on that window.
pub fn rfi_window_frames(reference_buffer_count: u32) -> u32 {
    reference_buffer_count.saturating_sub(1)
}

impl VtPropertyPlan {
    /// The plan for a streaming session.
    pub fn for_stream(width: u32, height: u32, fps: u32, avg_bitrate_bps: u64) -> Self {
        let fps = fps.clamp(1, 240);
        VtPropertyPlan {
            width,
            height,
            fps,
            avg_bitrate_bps: avg_bitrate_bps.clamp(MIN_BITRATE_BPS, MAX_BITRATE_BPS),
            real_time: true,
            low_latency_rate_control: true,
            max_frame_delay: 1,
            allow_frame_reordering: false,
            keyframe_interval_frames: keyframe_interval(fps, DEFAULT_KEYFRAME_SECS),
            reference_buffer_count: 6,
        }
    }

    /// The HEVC profile the plan implies. 8-bit 4:2:0 main only for now: capture is 8-bit NV12,
    /// so an HDR/main10 label would be a lie (the exact rule the Windows host already applies).
    pub fn hevc_profile(&self) -> &'static str {
        "HEVC_Main_AutoLevel"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_plan_is_low_latency() {
        let p = VtPropertyPlan::for_stream(1920, 1080, 60, 20_000_000);
        assert!(p.real_time);
        assert!(p.low_latency_rate_control);
        assert_eq!(p.max_frame_delay, 1);
        assert!(!p.allow_frame_reordering);
    }

    #[test]
    fn bitrate_clamps_both_ends() {
        assert_eq!(bitrate_for(16, 16, 1, 0.01), MIN_BITRATE_BPS);
        assert_eq!(bitrate_for(7680, 4320, 120, 1.0), MAX_BITRATE_BPS);
    }

    #[test]
    fn bitrate_is_quantised() {
        let b = bitrate_for(1920, 1080, 60, 0.08);
        assert_eq!(b % BITRATE_QUANTUM_BPS, 0, "bitrate {b} not quantised");
    }

    #[test]
    fn bitrate_rejects_non_finite_bpp() {
        let a = bitrate_for(1920, 1080, 60, f32::NAN);
        let b = bitrate_for(1920, 1080, 60, 0.08);
        assert_eq!(a, b);
    }

    #[test]
    fn bitrate_scales_with_pixels_and_rate() {
        let small = bitrate_for(1280, 720, 30, 0.08);
        let big = bitrate_for(1920, 1080, 60, 0.08);
        assert!(big > small);
    }

    #[test]
    fn keyframe_interval_follows_fps() {
        assert_eq!(keyframe_interval(60, 2), 120);
        assert_eq!(keyframe_interval(0, 0), 1);
    }

    #[test]
    fn rfi_window_is_dpb_minus_one() {
        assert_eq!(rfi_window_frames(6), 5);
        assert_eq!(rfi_window_frames(0), 0);
    }

    #[test]
    fn profile_is_main_for_8bit() {
        assert_eq!(VtPropertyPlan::for_stream(1920, 1080, 60, 8_000_000).hevc_profile(), "HEVC_Main_AutoLevel");
    }
}
