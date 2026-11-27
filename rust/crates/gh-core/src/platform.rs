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

/// Game-window and monitor geometry used to place Linux layer-shell overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameDisplayInfo {
    /// Game/client rectangle in capture pixels.
    ///
    /// For a WINDOW stream this is 0-based. For a MONITOR stream the origin is
    /// the monitor's compositor-space origin, matching the existing
    /// `capture_region` coordinate convention.
    pub game_rect: RectI32,
    /// Monitor rectangle in compositor logical coordinates, when known.
    pub monitor_rect: Option<RectI32>,
    /// Game-window rectangle in compositor logical coordinates, when a passive
    /// compositor query is available. `None` means "assume the window fills its
    /// monitor" (fullscreen/fallback).
    pub window_rect_logical: Option<RectI32>,
    /// True when the portal source is a single window, so the overlay is not
    /// part of the captured surface.
    pub source_is_window: bool,
}

/// Read-only game/browser window and pointer queries used by capture orchestration.
pub trait WindowQuery: Send + Sync {
    /// Finds the first visible game window matching `titles`.
    ///
    /// When `include_minimized` is true, minimized windows are also considered.
    fn find_game_window(&self, titles: &[&str], include_minimized: bool) -> Option<WindowInfo>;

    /// Returns true when `window` is the current foreground window.
    fn is_window_foreground(&self, window: WindowId) -> bool;

    /// Returns whether the game window is currently focused.
    ///
    /// `None` means the backend cannot determine focus. The default derives it
    /// from `find_game_window` + `is_window_foreground`.
    fn game_focus_state(&self, titles: &[&str]) -> Option<bool> {
        self.find_game_window(titles, false)
            .map(|window| self.is_window_foreground(window.id))
    }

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

    /// Game-window and monitor geometry for Linux overlay placement.
    ///
    /// Backends without a Linux overlay keep the default `None`.
    fn game_display_info(&self) -> Option<GameDisplayInfo> {
        None
    }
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

    /// Invokes the callback registered for `action` without synthesizing any input.
    ///
    /// Returns `false` when the action is unknown, disabled, or the backend has
    /// not started. External trigger paths (CLI/portal) use this so they run the
    /// exact same callbacks as native hotkeys.
    fn trigger(&self, _action: &str) -> bool {
        false
    }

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

/// Opaque overlay window handle.
pub type OverlayId = isize;

/// Result of an overlay surface operation. The backend owns the platform error text.
pub type OverlayResult<T> = Result<T, String>;

/// Typed controller-to-overlay messages. Replaces raw `u32` / `wparam` / `lparam`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMessage {
    /// Show using the controller's already-published state.
    Show,
    /// Re-render from the controller's already-published state.
    Update,
    /// Hide without destroying the surface.
    Hide,
    /// Request window destruction.
    Close,
    /// Enter or leave edit mode.
    Edit { enabled: bool },
    /// A decoded radar/guide asset is ready.
    AssetReady,
}

/// Platform-neutral overlay window configuration.
#[derive(Debug, Clone)]
pub struct OverlayConfig {
    pub class_prefix: &'static str,
    pub window_title: &'static str,
    pub thread_name: &'static str,
    pub screen_offset: (i32, i32),

    /// `None` = backend has no capture-affinity concept (Linux no-op).
    /// Windows maps `None` to its existing `enable_wda = true` default.
    pub enable_wda: Option<bool>,

    /// `None` = backend default. Windows maps `None` to its existing
    /// `initial_capture_visible = false` default.
    pub initial_capture_visible: Option<bool>,

    pub wda_refresh_ms: u32,
    pub resizable: bool,
    pub clamp_to_monitor: bool,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    pub resize_border_px: i32,
}

/// UI-thread surface operations. Native handles stay inside the platform backend.
pub trait OverlaySurface {
    fn window_id(&self) -> OverlayId;

    fn is_visible(&self) -> bool;
    fn is_dragging(&self) -> bool;
    fn is_edit_mode(&self) -> bool;
    fn is_click_through(&self) -> bool;

    fn surface_size(&self) -> (i32, i32);
    fn surface_realloc_count(&self) -> usize;
    fn screen_offset(&self) -> (i32, i32);

    fn set_edit_mode(&mut self, enabled: bool);

    /// No-op by default on backends without capture-affinity support.
    fn set_capture_visible(&mut self, _visible: bool) {}

    /// Callers pass premultiplied RGBA8 pixels; the backend converts them to its
    /// native surface format (for example BGRA on Windows).
    #[allow(clippy::too_many_arguments)]
    fn present_premultiplied_rgba(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        pm_rgba: &[u8],
        global_alpha: u8,
        keep_position: bool,
    ) -> OverlayResult<()>;

    /// Callers pass straight RGBA8 pixels; the backend converts them to its
    /// native surface format and premultiplies if required.
    #[allow(clippy::too_many_arguments)]
    fn present_straight_rgba(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        rgba: &[u8],
        global_alpha: u8,
        keep_position: bool,
    ) -> OverlayResult<()>;

    fn present_alpha(&mut self, global_alpha: u8) -> bool;
    fn present_position(&mut self, x: i32, y: i32, global_alpha: u8) -> bool;

    fn hide(&mut self);
    fn hide_and_release_surface(&mut self);

    fn set_timer(&self, id: usize, interval_ms: u32);
    fn kill_timer(&self, id: usize);

    fn destroy_window(&mut self);
}

/// Callbacks invoked on the backend's overlay/UI thread.
pub trait OverlayHandler: Send + 'static {
    /// Return `true` when handled; `false` delegates to the backend default.
    fn on_app_message(
        &mut self,
        _ctx: &mut dyn OverlaySurface,
        _msg: OverlayMessage,
    ) -> bool {
        false
    }

    fn on_timer(&mut self, _ctx: &mut dyn OverlaySurface, _timer_id: usize) {}

    /// Called only while edit mode is active.
    fn on_drag_start(&mut self, _ctx: &mut dyn OverlaySurface) {}

    /// Called only during edit-mode direct movement.
    fn on_moving(&mut self, _ctx: &mut dyn OverlaySurface, _window_rect: RectI32) {}

    /// Called only during edit-mode resize.
    fn on_sizing(&mut self, _ctx: &mut dyn OverlaySurface, _window_rect: RectI32) {}

    /// Called only at the end of an edit-mode drag/resize.
    fn on_drag_end(&mut self, _ctx: &mut dyn OverlaySurface, _window_rect: RectI32) {}

    /// Called only while edit mode is active.
    fn on_wheel(&mut self, _ctx: &mut dyn OverlaySurface, _delta: i16, _ctrl_held: bool) {}

    fn on_destroy(&mut self, _ctx: &mut dyn OverlaySurface) {}
}

impl<T: OverlayHandler + ?Sized> OverlayHandler for Box<T> {
    fn on_app_message(
        &mut self,
        ctx: &mut dyn OverlaySurface,
        msg: OverlayMessage,
    ) -> bool {
        (**self).on_app_message(ctx, msg)
    }

    fn on_timer(&mut self, ctx: &mut dyn OverlaySurface, timer_id: usize) {
        (**self).on_timer(ctx, timer_id);
    }

    fn on_drag_start(&mut self, ctx: &mut dyn OverlaySurface) {
        (**self).on_drag_start(ctx);
    }

    fn on_moving(&mut self, ctx: &mut dyn OverlaySurface, window_rect: RectI32) {
        (**self).on_moving(ctx, window_rect);
    }

    fn on_sizing(&mut self, ctx: &mut dyn OverlaySurface, window_rect: RectI32) {
        (**self).on_sizing(ctx, window_rect);
    }

    fn on_drag_end(&mut self, ctx: &mut dyn OverlaySurface, window_rect: RectI32) {
        (**self).on_drag_end(ctx, window_rect);
    }

    fn on_wheel(&mut self, ctx: &mut dyn OverlaySurface, delta: i16, ctrl_held: bool) {
        (**self).on_wheel(ctx, delta, ctrl_held);
    }

    fn on_destroy(&mut self, ctx: &mut dyn OverlaySurface) {
        (**self).on_destroy(ctx);
    }
}

/// Overlay window host backend.
pub trait OverlayBackend: Send + Sync {
    fn ensure_started(
        &self,
        config: OverlayConfig,
        handler: Box<dyn OverlayHandler>,
    ) -> Option<OverlayId>;

    fn post_message(&self, msg: OverlayMessage) -> bool;

    /// No-op default: backends without capture-affinity support report success.
    fn set_capture_visible(&self, _visible: bool) -> bool {
        true
    }

    /// `true` means the overlay may appear in screen capture and must be hidden
    /// before capturing a frame; backends with no such concept return `false`.
    fn capture_visible(&self) -> bool {
        false
    }

    fn raw_window_id(&self) -> Option<OverlayId>;
    fn is_visible(&self) -> bool;
    fn is_edit_mode(&self) -> bool;
    fn is_thread_running(&self) -> bool;

    fn set_screen_offset(&self, offset: (i32, i32));
    fn screen_offset(&self) -> (i32, i32);
    fn surface_size(&self) -> (i32, i32);
    fn surface_realloc_count(&self) -> usize;

    fn close(&self);
}
