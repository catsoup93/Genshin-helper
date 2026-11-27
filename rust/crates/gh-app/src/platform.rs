//! Composition-root factories for platform backend implementations.
//!
//! Runtime code in `gh-app` talks to `gh_core::platform` traits. Only this
//! module names the concrete Windows types.

use gh_core::platform::{CaptureBackend, HotkeyBackend, HotkeySuppressFn, WindowQuery};
use std::sync::Arc;

#[cfg(windows)]
pub fn capture_backend() -> Arc<dyn CaptureBackend> {
    Arc::new(gh_win32::capture::ScreenCapturer::new(
        gh_win32::capture::DIB_POOL_SLOTS,
    ))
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
