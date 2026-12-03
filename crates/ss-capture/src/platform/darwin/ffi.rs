//! Minimal CoreGraphics / ApplicationServices FFI for TCC (permission) state.
//!
//! Hand-written `extern "C"` rather than the `objc2-*` family: the workspace `Cargo.lock` carries
//! only transitive `core-foundation`/`core-foundation-sys`, so `objc2-screen-capture-kit` /
//! `objc2-video-toolbox` are NOT available and adding them here would mean new network resolution
//! in a scaffold PR. These three symbols are stable C entry points, not ObjC, so a hand-written
//! declaration is the honest minimal binding (see PR.md "Why hand-written FFI").
#![allow(dead_code)] // scaffold: consumed once the capturer/injector is wired.

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    /// 10.15+: is Screen Recording currently granted for this process? Does NOT prompt.
    pub fn CGPreflightScreenCaptureAccess() -> bool;
    /// 10.15+: prompt (once per process lifetime) for Screen Recording; returns the grant state.
    pub fn CGRequestScreenCaptureAccess() -> bool;
    /// 10.15+: is this process allowed to post synthetic events (`CGEventPost`)?
    pub fn CGPreflightPostEventAccess() -> bool;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    /// Is this process trusted for Accessibility (AXUIElement APIs)? Returns a C `Boolean`
    /// (`unsigned char`), hence `u8` and not `bool`.
    pub fn AXIsProcessTrusted() -> u8;
}

/// The three TCC grants the macOS host needs, sampled without prompting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TccState {
    /// Screen Recording — required for ScreenCaptureKit to return any pixels.
    pub screen_recording: bool,
    /// Accessibility — required for `CGEventPost` keyboard/mouse synthesis.
    pub accessibility: bool,
    /// "Input Monitoring"/event-post preflight — the narrower gate `CGEventPost` also consults.
    pub post_events: bool,
}

/// Sample the current TCC state without raising any prompt.
pub fn tcc_state() -> TccState {
    // SAFETY: all three are argument-less C preflight calls with no side effects beyond reading
    // the TCC database; none prompt, none retain anything.
    unsafe {
        TccState {
            screen_recording: CGPreflightScreenCaptureAccess(),
            accessibility: AXIsProcessTrusted() != 0,
            post_events: CGPreflightPostEventAccess(),
        }
    }
}

impl TccState {
    /// ScreenCaptureKit can deliver frames.
    pub fn can_capture(&self) -> bool {
        self.screen_recording
    }

    /// `CGEventPost` will actually land. Accessibility is the documented requirement; the
    /// post-event preflight is what macOS 10.15+ consults for the same thing, so require both
    /// and let the error message name both panes.
    pub fn can_inject(&self) -> bool {
        self.accessibility && self.post_events
    }

    /// The exact System Settings panes an operator must visit, in the order the host needs them.
    pub fn missing_panes(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if !self.screen_recording {
            v.push("Privacy & Security > Screen Recording");
        }
        if !self.accessibility {
            v.push("Privacy & Security > Accessibility");
        }
        if !self.post_events {
            v.push("Privacy & Security > Input Monitoring");
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_gate_only_needs_screen_recording() {
        let s = TccState { screen_recording: true, accessibility: false, post_events: false };
        assert!(s.can_capture());
        assert!(!s.can_inject());
    }

    #[test]
    fn inject_gate_needs_both_event_grants() {
        let s = TccState { screen_recording: true, accessibility: true, post_events: false };
        assert!(!s.can_inject());
        let s = TccState { screen_recording: false, accessibility: true, post_events: true };
        assert!(s.can_inject());
        assert!(!s.can_capture());
    }

    #[test]
    fn missing_panes_are_ordered_and_complete() {
        let s = TccState::default();
        let p = s.missing_panes();
        assert_eq!(p.len(), 3);
        assert!(p[0].contains("Screen Recording"));
        assert!(p[2].contains("Input Monitoring"));
        let ok = TccState { screen_recording: true, accessibility: true, post_events: true };
        assert!(ok.missing_panes().is_empty());
    }
}
