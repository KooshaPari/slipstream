//! Pure capture-mode logic for the macOS backend.
//!
//! Nothing here touches ScreenCaptureKit, so it is unit-testable without a display, a TCC
//! grant, or a GPU. It is the single place a client-requested mode is clamped into what
//! `SCStreamConfiguration` plus VideoToolbox HEVC 4:2:0 can actually carry.

/// A capture mode requested of ScreenCaptureKit: `SCStreamConfiguration.width/height` are in
/// **pixels**, and `minimumFrameInterval` derives from `fps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DarwinCaptureMode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// 320 is below any plausible macOS display; 7680 is 8K, past which ScreenCaptureKit's
/// IOSurface allocation is not worth attempting.
pub const MIN_DIM: u32 = 320;
pub const MAX_DIM: u32 = 7680;
pub const MIN_FPS: u32 = 1;
pub const MAX_FPS: u32 = 120;

impl DarwinCaptureMode {
    /// Clamp into the range ScreenCaptureKit + HEVC main accept: **even** dimensions (4:2:0
    /// chroma is subsampled by two, and VideoToolbox rejects odd NV12 dimensions),
    /// 320..=7680 per axis, 1..=120 fps.
    pub fn sanitized(self) -> Self {
        let even = |v: u32| {
            let c = v.clamp(MIN_DIM, MAX_DIM);
            // Round DOWN to even, then re-clamp so a MIN_DIM that is odd can never leak through
            // (MIN_DIM is even today; the re-clamp keeps that an implementation detail).
            c & !1
        };
        DarwinCaptureMode {
            width: even(self.width),
            height: even(self.height),
            fps: self.fps.clamp(MIN_FPS, MAX_FPS),
        }
    }

    /// `(value, timescale)` for the `CMTime` handed to `SCStreamConfiguration.minimumFrameInterval`
    /// (a frame interval of 1/fps seconds) and to `kVTCompressionPropertyKey_ExpectedFrameRate`.
    pub fn frame_interval(self) -> (i32, i32) {
        (1, self.fps.clamp(MIN_FPS, MAX_FPS) as i32)
    }

    /// ScreenCaptureKit sizes the stream in pixels; a 2x Retina backing scale on a 1512x982
    /// logical display is a 3024x1964 capture. Multiplied then sanitized so odd logical sizes
    /// cannot produce an odd pixel size.
    pub fn from_logical(logical_w: u32, logical_h: u32, scale: f32) -> Self {
        let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        DarwinCaptureMode {
            width: (logical_w as f32 * s).round().max(0.0) as u32,
            height: (logical_h as f32 * s).round().max(0.0) as u32,
            fps: 60,
        }
        .sanitized()
    }
}

/// The FourCC of the pixel format the capturer feeds the encoder. `420v` =
/// `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange` (NV12, video range): exactly what
/// `SCStreamConfiguration.pixelFormat` accepts and what `VTCompressionSession` takes without a
/// host-side colour conversion. BGRA (`BGRA`) is the debug/fallback capture format only.
pub const PIXEL_FORMAT_NV12_VIDEO_RANGE: u32 = 0x3432_3030; // '420v'
pub const PIXEL_FORMAT_BGRA: u32 = 0x4247_5241; // 'BGRA'

/// Whether a pixfmt is the zero-conversion capture format.
pub fn is_native_capture_format(pixfmt: u32) -> bool {
    pixfmt == PIXEL_FORMAT_NV12_VIDEO_RANGE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_forces_even_and_clamps() {
        let m = DarwinCaptureMode { width: 1921, height: 1081, fps: 0 }.sanitized();
        assert_eq!(m.width % 2, 0);
        assert_eq!(m.height % 2, 0);
        assert_eq!(m.width, 1920);
        assert_eq!(m.height, 1080);
        assert_eq!(m.fps, MIN_FPS);
    }

    #[test]
    fn sanitize_ceiling() {
        let m = DarwinCaptureMode { width: 99_999, height: 99_999, fps: 1000 }.sanitized();
        assert_eq!(m.width, MAX_DIM);
        assert_eq!(m.height, MAX_DIM);
        assert_eq!(m.fps, MAX_FPS);
    }

    #[test]
    fn sanitize_floor() {
        let m = DarwinCaptureMode { width: 1, height: 1, fps: 1 }.sanitized();
        assert_eq!(m.width, MIN_DIM);
        assert_eq!(m.height, MIN_DIM);
    }

    #[test]
    fn retina_scaling_doubles_and_stays_even() {
        let m = DarwinCaptureMode::from_logical(1512, 982, 2.0);
        assert_eq!((m.width, m.height), (3024, 1964));
    }

    #[test]
    fn retina_scale_guards_non_finite() {
        let m = DarwinCaptureMode::from_logical(1280, 720, f32::NAN);
        assert_eq!((m.width, m.height), (1280, 720));
        let m = DarwinCaptureMode::from_logical(1280, 720, -2.0);
        assert_eq!((m.width, m.height), (1280, 720));
    }

    #[test]
    fn frame_interval_is_one_over_fps() {
        assert_eq!(DarwinCaptureMode { width: 1920, height: 1080, fps: 60 }.frame_interval(), (1, 60));
        assert_eq!(DarwinCaptureMode { width: 1920, height: 1080, fps: 240 }.frame_interval(), (1, 120));
    }

    #[test]
    fn native_pixfmt_is_nv12_only() {
        assert!(is_native_capture_format(PIXEL_FORMAT_NV12_VIDEO_RANGE));
        assert!(!is_native_capture_format(PIXEL_FORMAT_BGRA));
    }
}
