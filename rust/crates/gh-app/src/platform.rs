//! Composition-root factories for platform backend implementations.
//!
//! Runtime code in `gh-app` talks to `gh_core::platform` traits. Only this
//! module names the concrete platform types.

use gh_core::platform::{CaptureBackend, HotkeyBackend, HotkeySuppressFn, WindowQuery};
#[cfg(target_os = "linux")]
use gh_core::platform::GameDisplayInfo;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(windows)]
pub fn capture_backend() -> Arc<dyn CaptureBackend> {
    Arc::new(gh_win32::capture::ScreenCapturer::new(
        gh_win32::capture::DIB_POOL_SLOTS,
    ))
}

#[cfg(target_os = "linux")]
pub fn capture_and_window_query() -> (Arc<dyn CaptureBackend>, Arc<dyn WindowQuery>) {
    tracing::info!(
        target: "gh_app::capture",
        "[Capture] Linux backend: xdg-desktop-portal ScreenCast + PipeWire"
    );
    let capture = Arc::new(crate::screencast::PipeWireCapture::start());
    let query = Arc::new(LinuxWindowQuery {
        capture: Arc::clone(&capture),
        geometry: crate::hypr_geometry::GeometryCache::start(),
        last_delivering: AtomicBool::new(false),
    });
    (capture, query)
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn capture_and_window_query() -> (Arc<dyn CaptureBackend>, Arc<dyn WindowQuery>) {
    (Arc::new(UnixCaptureBackend), Arc::new(UnixWindowQuery))
}

#[cfg(windows)]
pub fn window_query_backend() -> Arc<dyn WindowQuery> {
    Arc::new(gh_win32::capture::WindowFinder)
}

#[cfg(windows)]
pub fn hotkey_backend(
    suppress_triggers: bool,
    should_suppress: Option<HotkeySuppressFn>,
) -> Arc<dyn HotkeyBackend> {
    Arc::new(gh_win32::hotkey::UnifiedHotkeyManager::new(
        suppress_triggers,
        should_suppress,
    ))
}

#[cfg(unix)]
pub fn hotkey_backend(
    _suppress_triggers: bool,
    _should_suppress: Option<HotkeySuppressFn>,
) -> Arc<dyn HotkeyBackend> {
    Arc::new(UnixHotkeyBackend::new())
}

#[cfg(target_os = "linux")]
const STREAM_WINDOW_ID: gh_core::platform::WindowId = 1;

/// WindowQuery backed only by the live ScreenCast stream.
///
/// The portal is the source of truth: whatever surface the user selected is the
/// "game window". Its size is the negotiated PipeWire buffer size, so cropping,
/// 4K scaling, and HiDPI buffers all use the same coordinates the CV expects.
#[cfg(target_os = "linux")]
struct LinuxWindowQuery {
    capture: Arc<crate::screencast::PipeWireCapture>,
    geometry: Arc<crate::hypr_geometry::GeometryCache>,
    last_delivering: AtomicBool,
}

#[cfg(target_os = "linux")]
fn stream_window_info(
    delivering: bool,
    rect: Option<gh_core::frame::RectI32>,
) -> Option<gh_core::platform::WindowInfo> {
    // Paused, stalled, or closed streams report no window so the tracking
    // loop parks instead of processing stale pixels.
    if !delivering {
        return None;
    }
    let rect = rect?;
    if rect.width < 1 || rect.height < 1 {
        return None;
    }
    Some(gh_core::platform::WindowInfo {
        id: STREAM_WINDOW_ID,
        rect,
    })
}

#[cfg(target_os = "linux")]
impl WindowQuery for LinuxWindowQuery {
    fn find_game_window(
        &self,
        _titles: &[&str],
        _include_minimized: bool,
    ) -> Option<gh_core::platform::WindowInfo> {
        let delivering = self.capture.is_delivering();
        if self
            .last_delivering
            .swap(delivering, Ordering::AcqRel)
            != delivering
        {
            self.geometry.force_refresh();
        }
        stream_window_info(delivering, self.capture.stream_rect())
    }

    fn is_window_foreground(&self, _window: gh_core::platform::WindowId) -> bool {
        self.capture.is_delivering()
    }

    fn game_focus_state(&self, titles: &[&str]) -> Option<bool> {
        if let Some(geometry) = self.geometry.latest()
            && geometry.game_focused.is_some()
        {
            return geometry.game_focused;
        }
        self.find_game_window(titles, false)
            .map(|window| self.is_window_foreground(window.id))
    }

    fn is_game_visible_unfocused(
        &self,
        _window: gh_core::platform::WindowId,
        _game_rect: gh_core::frame::RectI32,
        _hud_windows: &[gh_core::platform::WindowId],
        _allow_partial: bool,
    ) -> bool {
        false
    }

    fn cursor_screen_pos(&self) -> Option<(i32, i32)> {
        None
    }

    fn monitor_count(&self) -> usize {
        1
    }

    fn game_display_info(&self) -> Option<GameDisplayInfo> {
        if !self.capture.is_delivering() {
            return None;
        }
        let rect = self.capture.stream_rect()?;
        let source_is_window = self.capture.source_is_window();
        let geometry = self.geometry.latest();
        let (monitor_rect, window_rect_logical) = match geometry {
            Some(geometry) => {
                if source_is_window {
                    crate::hypr_geometry::warn_stream_size_mismatch(geometry, rect);
                }
                (Some(geometry.monitor_rect), Some(geometry.window_rect))
            }
            None => (self.capture.monitor_rect(), None),
        };
        Some(GameDisplayInfo {
            game_rect: if source_is_window {
                gh_core::frame::RectI32 {
                    x: 0,
                    y: 0,
                    width: rect.width,
                    height: rect.height,
                }
            } else {
                rect
            },
            monitor_rect,
            window_rect_logical,
            source_is_window,
        })
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
struct UnixCaptureBackend;

#[cfg(all(unix, not(target_os = "linux")))]
impl CaptureBackend for UnixCaptureBackend {
    fn capture_region(
        &self,
        _left: i32,
        _top: i32,
        _width: i32,
        _height: i32,
    ) -> Option<gh_core::frame::FrameBuf> {
        None
    }

    fn capture_region_bgra(
        &self,
        _left: i32,
        _top: i32,
        _width: i32,
        _height: i32,
    ) -> Option<gh_core::frame::FrameBuf> {
        None
    }

    fn close(&self) {}
}

#[cfg(all(unix, not(target_os = "linux")))]
struct UnixWindowQuery;

#[cfg(all(unix, not(target_os = "linux")))]
impl WindowQuery for UnixWindowQuery {
    fn find_game_window(
        &self,
        _titles: &[&str],
        _include_minimized: bool,
    ) -> Option<gh_core::platform::WindowInfo> {
        None
    }

    fn is_window_foreground(&self, _window: gh_core::platform::WindowId) -> bool {
        false
    }

    fn is_game_visible_unfocused(
        &self,
        _window: gh_core::platform::WindowId,
        _game_rect: gh_core::frame::RectI32,
        _hud_windows: &[gh_core::platform::WindowId],
        _allow_partial: bool,
    ) -> bool {
        false
    }

    fn cursor_screen_pos(&self) -> Option<(i32, i32)> {
        None
    }

    fn monitor_count(&self) -> usize {
        1
    }
}

#[cfg(unix)]
#[derive(Default)]
struct UnixHotkeyBinding {
    hotkey: String,
    callback: Option<gh_core::platform::HotkeyCallback>,
    enabled: bool,
}

#[cfg(unix)]
#[derive(Default)]
struct UnixHotkeyState {
    bindings: std::collections::BTreeMap<String, UnixHotkeyBinding>,
    order: Vec<String>,
    running: bool,
}

/// External-trigger hotkey backend for Linux/Wayland.
///
/// No OS hook is installed (compositor binds live outside the process). The
/// registered callbacks are kept so `ctl`/GlobalShortcuts can invoke exactly the
/// same action code without synthesizing input.
#[cfg(unix)]
struct UnixHotkeyBackend {
    state: std::sync::Mutex<UnixHotkeyState>,
}

#[cfg(unix)]
impl UnixHotkeyBackend {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(UnixHotkeyState::default()),
        }
    }
}

#[cfg(unix)]
impl HotkeyBackend for UnixHotkeyBackend {
    fn register(
        &self,
        action: &str,
        hotkey: &str,
        callback: gh_core::platform::HotkeyCallback,
        enabled: bool,
        _suppress_override: Option<bool>,
    ) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if !state.bindings.contains_key(action) {
            state.order.push(action.to_owned());
        }
        state.bindings.insert(
            action.to_owned(),
            UnixHotkeyBinding {
                hotkey: hotkey.trim().to_ascii_lowercase(),
                callback: Some(callback),
                enabled,
            },
        );
    }

    fn trigger(&self, action: &str) -> bool {
        let callback = {
            let Ok(state) = self.state.lock() else {
                return false;
            };
            if !state.running {
                return false;
            }
            state
                .bindings
                .get(action)
                .filter(|binding| binding.enabled)
                .and_then(|binding| binding.callback.as_ref().map(Arc::clone))
        };
        let Some(callback) = callback else {
            return false;
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback()));
        true
    }

    fn start(&self) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        state.running = true;
        true
    }

    fn stop(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.running = false;
        }
    }

    fn set_enabled(&self, action: &str, enabled: bool) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if let Some(binding) = state.bindings.get_mut(action) {
            binding.enabled = enabled;
            true
        } else {
            false
        }
    }

    fn set_suppress_triggers(&self, _enabled: bool) {}

    fn set_should_suppress(&self, _callback: Option<HotkeySuppressFn>) {}

    fn update_binding(&self, action: &str, hotkey: &str) -> bool {
        let hotkey = hotkey.trim().to_ascii_lowercase();
        if hotkey.is_empty() {
            return false;
        }
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if let Some(binding) = state.bindings.get_mut(action) {
            binding.hotkey = hotkey;
            true
        } else {
            false
        }
    }

    fn get_display_name(&self, action: &str) -> String {
        let Ok(state) = self.state.lock() else {
            return "NONE".to_owned();
        };
        if let Some(binding) = state.bindings.get(action) {
            return gh_core::protocol::format_hotkey_display_name(&binding.hotkey);
        }
        if let Some(first) = state.order.first()
            && let Some(binding) = state.bindings.get(first)
        {
            return gh_core::protocol::format_hotkey_display_name(&binding.hotkey);
        }
        "NONE".to_owned()
    }
}

#[cfg(windows)]
pub use gh_win32::audio::AudioFeedback;
#[cfg(windows)]
pub use gh_win32::game_settings::{
    BorderlessLaunchResult, UipiStatus, check_uipi_status, is_process_elevated,
    launch_genshin_borderless, relaunch_current_exe_elevated,
};
#[cfg(windows)]
pub use gh_win32::locale::Win32LocaleProvider;
#[cfg(windows)]
pub use gh_win32::runtime::{HighResTimer, SingleInstanceMutex, is_desktop_sandbox_env};
#[cfg(windows)]
pub use gh_win32::switcher::WindowSwitcher;
#[cfg(windows)]
pub use gh_win32::sys_info::{
    DisplayTopology, GameWindowDiag, MonitorInfo, OsEnvInfo, collect_display_topology,
    collect_os_env_info, probe_game_window_diag, reveal_path_in_explorer,
};
#[cfg(windows)]
pub use gh_win32::tray::{SystemTrayApp, TrayCallbacks, TrayState};
#[cfg(windows)]
pub use gh_win32::win_ocr::WindowsOcrService;

#[cfg(unix)]
pub type TrayCallback = Arc<dyn Fn() + Send + Sync>;

#[cfg(unix)]
#[derive(Clone, Default)]
pub struct TrayCallbacks {
    pub on_toggle_engine: Option<TrayCallback>,
    pub on_open_map: Option<TrayCallback>,
    pub on_open_diagnostics: Option<TrayCallback>,
    pub on_open_config_dir: Option<TrayCallback>,
    pub on_quit: Option<TrayCallback>,
    pub on_launch_borderless: Option<TrayCallback>,
    pub on_open_support: Option<TrayCallback>,
    pub on_check_update: Option<TrayCallback>,
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    Connected,
    Idle,
    Paused,
    Offline,
}

#[cfg(unix)]
pub struct SystemTrayApp;

#[cfg(unix)]
impl SystemTrayApp {
    pub fn new(
        _callbacks: TrayCallbacks,
        _initial_active: bool,
        _lang: Option<String>,
    ) -> Self {
        Self
    }

    pub fn start(&self) -> bool {
        false
    }

    pub fn set_state(&self, _state: TrayState, _tooltip: &str, _engine_active: Option<bool>) {}

    pub fn set_state_str(&self, _state: &str, _tooltip: &str, _engine_active: Option<bool>) {}

    pub fn set_uipi_warning(&self, _mismatch: bool) {}

    pub fn set_available_update(&self, _version: Option<&str>) {}

    pub fn set_update_status(&self, _version: Option<&str>, _ready_to_restart: bool) {}

    pub fn set_language(&self, _lang: Option<&str>) {}

    pub fn close(&self) {}
}

#[cfg(unix)]
pub struct AudioFeedback;

#[cfg(unix)]
impl AudioFeedback {
    pub fn new(_enabled: bool, _volume: i32) -> Self {
        Self
    }

    pub fn set_enabled(&self, _enabled: bool) -> bool {
        false
    }

    pub fn set_volume(&self, _volume: i32) -> i32 {
        0
    }

    pub fn play(&self, _kind: &str, _force: bool) -> bool {
        false
    }

    pub fn close(&self) {}
}

#[cfg(unix)]
pub struct Win32LocaleProvider;

#[cfg(unix)]
impl Win32LocaleProvider {
    pub const fn new() -> Self {
        Self
    }
}

#[cfg(unix)]
impl Default for Win32LocaleProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(unix)]
impl gh_core::traits::LocaleProvider for Win32LocaleProvider {
    fn system_language_tag(&self) -> String {
        "en-US".to_owned()
    }
}

#[cfg(unix)]
pub struct WindowsOcrService;

#[cfg(unix)]
impl WindowsOcrService {
    pub fn try_new() -> gh_core::CoreResult<Self> {
        Err(gh_core::CoreError::Unimplemented(
            "WinRT OCR is unavailable on Linux",
        ))
    }
}

#[cfg(unix)]
pub struct SingleInstanceMutex {
    name: String,
}

#[cfg(unix)]
impl SingleInstanceMutex {
    pub fn try_acquire(name: &str) -> std::io::Result<Option<Self>> {
        Ok(Some(Self {
            name: name.to_owned(),
        }))
    }

    pub fn acquire_with_takeover<F>(
        name: &str,
        _retry_delay: std::time::Duration,
        _on_contended_first: F,
    ) -> std::io::Result<Option<Self>>
    where
        F: FnMut(),
    {
        Self::try_acquire(name)
    }

    pub fn acquire_for_port(_port: u16) -> std::io::Result<Option<Self>> {
        Self::try_acquire("genshin-helper")
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn is_primary(&self) -> bool {
        true
    }
}

#[cfg(unix)]
pub struct HighResTimer {
    active: bool,
}

#[cfg(unix)]
impl HighResTimer {
    pub const fn new() -> Self {
        Self { active: false }
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub fn set(&mut self, on: bool) {
        self.active = on;
    }
}

#[cfg(unix)]
impl Default for HighResTimer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UipiStatus {
    pub self_elevated: bool,
    pub game_elevated: Option<bool>,
    pub uipi_blocked: bool,
    pub needs_elevation: bool,
    pub mismatch: bool,
    pub reason: String,
}

#[cfg(unix)]
pub fn is_process_elevated() -> bool {
    false
}

#[cfg(unix)]
pub fn check_uipi_status(_game_hwnd: Option<isize>) -> UipiStatus {
    UipiStatus {
        self_elevated: false,
        game_elevated: None,
        uipi_blocked: false,
        needs_elevation: false,
        mismatch: false,
        reason: "UIPI does not exist on Linux.".to_owned(),
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BorderlessLaunchResult {
    pub ok: bool,
    pub dry_run: bool,
    pub exe_path: Option<String>,
    pub cmd: Vec<String>,
    pub pid: Option<u32>,
    pub error: Option<String>,
}

#[cfg(unix)]
pub fn launch_genshin_borderless(
    _width: Option<u32>,
    _height: Option<u32>,
    _exe_path: Option<&str>,
    dry_run: bool,
) -> BorderlessLaunchResult {
    BorderlessLaunchResult {
        ok: false,
        dry_run,
        exe_path: None,
        cmd: Vec::new(),
        pid: None,
        error: Some("Borderless launch is not implemented on Linux yet.".to_owned()),
    }
}

#[cfg(unix)]
pub struct WindowSwitcher;

#[cfg(unix)]
impl WindowSwitcher {
    pub fn toggle_game_and_browser(
        _titles: &[&str],
        _on_focus_browser_tab: Option<&dyn Fn()>,
    ) -> &'static str {
        "none"
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OsEnvInfo {
    pub os_name: String,
    pub build_number: u32,
    pub ubr: u32,
    pub display_version: String,
    pub arch: String,
    pub logical_cores: usize,
    pub total_ram_gb: u32,
    pub gpu_adapters: Vec<String>,
}

#[cfg(unix)]
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub is_primary: bool,
    pub bounds: [i32; 4],
    pub work_area: [i32; 4],
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub scale_pct: u32,
    pub refresh_hz: u32,
}

#[cfg(unix)]
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DisplayTopology {
    pub monitor_count: usize,
    pub primary_screen: [i32; 2],
    pub monitors: Vec<MonitorInfo>,
}

#[cfg(unix)]
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GameWindowDiag {
    pub found: bool,
    pub is_foreground: bool,
    pub is_minimized: bool,
    pub is_borderless_guess: bool,
    pub client_rect: Option<[i32; 4]>,
    pub window_rect: Option<[i32; 4]>,
    pub monitor_index: Option<usize>,
    pub monitor_scale_pct: Option<u32>,
}

#[cfg(unix)]
pub fn collect_os_env_info() -> OsEnvInfo {
    OsEnvInfo {
        os_name: "Linux".to_owned(),
        build_number: 0,
        ubr: 0,
        display_version: String::new(),
        arch: std::env::consts::ARCH.to_owned(),
        logical_cores: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
        total_ram_gb: 0,
        gpu_adapters: Vec::new(),
    }
}

#[cfg(unix)]
pub fn collect_display_topology() -> DisplayTopology {
    DisplayTopology {
        monitor_count: 1,
        primary_screen: [1920, 1080],
        monitors: vec![MonitorInfo {
            index: 0,
            is_primary: true,
            bounds: [0, 0, 1920, 1080],
            work_area: [0, 0, 1920, 1080],
            dpi_x: 96,
            dpi_y: 96,
            scale_pct: 100,
            refresh_hz: 60,
        }],
    }
}

#[cfg(unix)]
pub fn probe_game_window_diag(
    _hwnd: Option<isize>,
    client_rect: Option<[i32; 4]>,
    _topology: &DisplayTopology,
) -> GameWindowDiag {
    GameWindowDiag {
        client_rect,
        ..Default::default()
    }
}

#[cfg(unix)]
pub fn reveal_path_in_explorer(_path: &std::path::Path) -> bool {
    false
}

#[cfg(unix)]
impl gh_core::traits::OcrProvider for WindowsOcrService {
    fn recognize_text(
        &self,
        _frame: gh_core::frame::FrameView<'_>,
    ) -> gh_core::CoreResult<String> {
        Err(gh_core::CoreError::Unimplemented(
            "WinRT OCR is unavailable on Linux",
        ))
    }
}

#[cfg(windows)]
pub use gh_win32::hotkey_conflicts::HotkeyConflictAdvisor;

#[cfg(unix)]
#[derive(Debug, Default)]
pub struct HotkeyConflictAdvisor;

#[cfg(unix)]
impl HotkeyConflictAdvisor {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(unix)]
impl gh_core::traits::ConflictAdvisor for HotkeyConflictAdvisor {
    fn check_conflicts(&self, _request: &serde_json::Value) -> gh_core::CoreResult<serde_json::Value> {
        Err(gh_core::CoreError::Unimplemented(
            "hotkey conflict analysis is unavailable on Linux",
        ))
    }

    fn remap_external(&self, _request: &serde_json::Value) -> gh_core::CoreResult<serde_json::Value> {
        Err(gh_core::CoreError::Unimplemented(
            "external hotkey remapping is unavailable on Linux",
        ))
    }

    fn restore_external(&self, _request: &serde_json::Value) -> gh_core::CoreResult<serde_json::Value> {
        Err(gh_core::CoreError::Unimplemented(
            "external hotkey restore is unavailable on Linux",
        ))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gh_core::frame::RectI32;

    #[test]
    fn stream_query_requires_delivery_and_size() {
        let rect = RectI32 {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert!(stream_window_info(false, Some(rect)).is_none());
        assert!(stream_window_info(true, None).is_none());
        assert!(
            stream_window_info(
                true,
                Some(RectI32 {
                    width: 0,
                    ..rect
                })
            )
            .is_none()
        );
    }

    #[test]
    fn stream_query_uses_negotiated_size_and_origin() {
        let info = stream_window_info(
            true,
            Some(RectI32 { x: 1920, y: 0, width: 3840, height: 2160 }),
        )
        .expect("stream window");
        assert_eq!(info.id, STREAM_WINDOW_ID);
        assert_eq!(info.rect.width, 3840);
        assert_eq!(info.rect.height, 2160);
        assert_eq!(info.rect.x, 1920);
    }

    #[test]
    fn unix_hotkey_trigger_uses_registered_callback_and_respects_enabled() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let manager = UnixHotkeyBackend::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = Arc::clone(&calls);
        manager.register(
            "sync",
            "alt+f11",
            Arc::new(move || {
                calls_cb.fetch_add(1, Ordering::SeqCst);
            }),
            true,
            None,
        );

        assert!(!manager.trigger("sync"));
        assert!(manager.start());
        assert!(manager.trigger("sync"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(manager.set_enabled("sync", false));
        assert!(!manager.trigger("sync"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!manager.trigger("missing"));
        manager.stop();
        assert!(!manager.trigger("sync"));
    }
}
