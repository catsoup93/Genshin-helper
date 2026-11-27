//! Portable platform backend traits shared by Windows and Linux implementations.
//!
//! This module contains no OS-specific code. Windows implementations live in
//! `gh-win32` (capture, window queries, hotkeys) and `gh-hud` (overlays); Unix
//! stubs are added behind `#[cfg(unix)]` in Phase 3.

use crate::frame::{FrameBuf, RectI32};
use std::sync::Arc;

/// Opaque native window handle. Windows uses `HWND`; Linux backends may use a
/// synthetic value until a real window is available.
pub type WindowId = isize;

/// A native game/browser window and its desktop rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: WindowId,
    pub rect: RectI32,
}

/// HDR capability and desktop coordinates for one display monitor.
///
/// This is a portable copy of the existing `gh-win32::wgc_hdr::MonitorHdrInfo`
/// payload; Windows keeps its native `HMONITOR` handle in `hmonitor`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorHdrInfo {
    /// Raw native monitor handle stored as `isize`.
    pub hmonitor: isize,
    /// Monitor desktop rectangle `(left, top, width, height)` in virtual-desktop pixels.
    pub rect: (i32, i32, i32, i32),
    /// True when the monitor is in an HDR / advanced-color mode.
    pub is_hdr: bool,
    /// SDR white level in nits (`[80.0, 1000.0]` on Windows).
    pub sdr_white_nits: f32,
}

impl MonitorHdrInfo {
    /// Returns true if screen region `(left, top, width, height)` lies wholly inside this monitor.
    #[inline]
    pub fn contains_region(&self, left: i32, top: i32, width: i32, height: i32) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        let (ml, mt, mw, mh) = self.rect;
        if mw <= 0 || mh <= 0 {
            return false;
        }
        let r_right = i64::from(left) + i64::from(width);
        let r_bottom = i64::from(top) + i64::from(height);
        let m_right = i64::from(ml) + i64::from(mw);
        let m_bottom = i64::from(mt) + i64::from(mh);
        i64::from(left) >= i64::from(ml)
            && i64::from(top) >= i64::from(mt)
            && r_right <= m_right
            && r_bottom <= m_bottom
    }
}

/// Outcome of an overlay-blind per-window client-area capture attempt.
pub enum WindowCaptureOutcome {
    /// Client pixels captured directly from the target window.
    Frame(FrameBuf),
    /// A window capture session is starting and the first frame is not ready yet.
    WarmingUp,
    /// Per-window capture is unavailable or failed for this tick.
    Failed,
}

/// Screen and window capture backend.
pub trait CaptureBackend: Send + Sync {
    /// Captures a desktop region as tightly packed `PixelFormat::Bgr8` pixels.
    ///
    /// `(left, top)` are virtual-desktop screen coordinates (top-left origin);
    /// `(width, height)` must be positive and are not scaled. The returned
    /// `FrameBuf` has `format == PixelFormat::Bgr8`, `stride == width * 3`, and
    /// `data.len() >= stride * height`. `None` means the region could not be
    /// captured (invalid size, unavailable display, or transient failure).
    fn capture_region(&self, left: i32, top: i32, width: i32, height: i32) -> Option<FrameBuf>;

    /// Captures a desktop region as tightly packed `PixelFormat::Bgra8` pixels.
    ///
    /// Coordinates and failure semantics are identical to [`Self::capture_region`],
    /// with `format == PixelFormat::Bgra8`, `stride == width * 4`, and
    /// `data.len() >= stride * height`.
    fn capture_region_bgra(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<FrameBuf>;

    /// Attempts an overlay-free capture of the target window's client area.
    ///
    /// `(left, top, width, height)` are the client-area desktop rectangle. The
    /// default implementation reports `Failed` so backends without a native
    /// per-window capture path keep the existing overlay-capture safety fallback.
    fn capture_window_client_outcome(
        &self,
        window: WindowId,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> WindowCaptureOutcome {
        let _ = (window, left, top, width, height);
        WindowCaptureOutcome::Failed
    }

    /// Convenience wrapper around [`Self::capture_window_client_outcome`] that
    /// returns a frame only when one is immediately ready.
    fn capture_window_client(
        &self,
        window: WindowId,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<FrameBuf> {
        let _ = (window, left, top, width, height);
        None
    }

    /// Human-readable status for diagnostics; empty when the backend has no
    /// per-window capture session to report.
    fn window_capture_status(&self) -> String {
        String::new()
    }

    /// Releases any active per-window capture session.
    fn release_window_capture(&self) {}

    /// Returns HDR metadata when the requested desktop region lies wholly on an
    /// HDR monitor. Backends without HDR capture return `None`.
    fn active_hdr_monitor_info(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<MonitorHdrInfo> {
        let _ = (left, top, width, height);
        None
    }

    /// Releases backend resources. Must be idempotent.
    fn close(&self);
}

/// Read-only game/browser window and pointer queries used by capture orchestration.
pub trait WindowQuery: Send + Sync {
    /// Finds the first visible game window matching `titles`.
    ///
    /// When `include_minimized` is true, minimized windows are also considered.
    fn find_game_window(&self, titles: &[&str], include_minimized: bool) -> Option<WindowInfo>;

    /// Returns true when `window` is the current foreground window.
    fn is_window_foreground(&self, window: WindowId) -> bool;

    /// Returns true when the game window is visible and not covered by another
    /// application, ignoring the supplied overlay windows.
    fn is_game_visible_unfocused(
        &self,
        window: WindowId,
        game_rect: RectI32,
        hud_windows: &[WindowId],
        allow_partial: bool,
    ) -> bool;

    /// Current mouse cursor position in virtual-desktop screen coordinates.
    fn cursor_screen_pos(&self) -> Option<(i32, i32)>;

    /// Number of active monitors.
    fn monitor_count(&self) -> usize;
}

/// Callback invoked when a registered hotkey fires.
pub type HotkeyCallback = Arc<dyn Fn() + Send + Sync>;

/// Predicate deciding whether the trigger key for an action should be suppressed.
pub type HotkeySuppressFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Global/native hotkey backend.
pub trait HotkeyBackend: Send + Sync {
    /// Registers or replaces an action binding.
    ///
    /// `action` is a canonical `HOTKEY_ACTIONS` name; `hotkey` uses the existing
    /// normalized `alt+f` / `alt+mouse4` format. `enabled` controls immediate
    /// delivery, and `suppress_override` overrides the backend-wide trigger
    /// suppression setting for this binding.
    fn register(
        &self,
        action: &str,
        hotkey: &str,
        callback: HotkeyCallback,
        enabled: bool,
        suppress_override: Option<bool>,
    );

    /// Starts listening. Returns false when the required OS hook cannot start.
    fn start(&self) -> bool;

    /// Stops listening and releases any native hook resources.
    fn stop(&self);

    /// Enables or disables an existing action without removing its binding.
    fn set_enabled(&self, action: &str, enabled: bool) -> bool;

    /// Sets the backend-wide trigger-suppression default.
    fn set_suppress_triggers(&self, enabled: bool);

    /// Replaces the optional suppression predicate.
    fn set_should_suppress(&self, callback: Option<HotkeySuppressFn>);

    /// Rebinds an existing action. Returns false for an invalid hotkey.
    fn update_binding(&self, action: &str, hotkey: &str) -> bool;

    /// Returns the human-readable display form for an action's current binding.
    fn get_display_name(&self, action: &str) -> String;
}
