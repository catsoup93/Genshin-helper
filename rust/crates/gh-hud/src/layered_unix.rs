//! Unix no-op overlay host used to keep the portable HUD renderers compiling.
//!
//! The real Wayland layer-shell host arrives in Phase 6. Until then every host
//! operation is a no-op/`None`, while the renderer/controller APIs stay intact.

use crate::HudResult;
use gh_core::frame::RectI32;
use gh_core::platform::{OverlayBackend, OverlayConfig, OverlayHandler};

pub use gh_core::platform::{OverlayHandler as LayeredHandler, OverlayMessage, OverlaySurface};
pub use gh_core::{WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP_CAPTURE_AFFINITY};

pub const WDA_REFRESH_INTERVAL_MS: u64 = 2000;
pub const WDA_REFRESH_MS: u32 = 2000;
pub const CAPTURE_AFFINITY_MSG: u32 = gh_core::WM_APP_CAPTURE_AFFINITY;
pub const TIMER_ID_WDA_REFRESH: usize = 102;
pub const OFFSCREEN_TEST_OFFSET: (i32, i32) = (-20_000, -20_000);

#[derive(Debug, Clone)]
pub struct LayeredWindowConfig {
    pub class_prefix: &'static str,
    pub window_title: &'static str,
    pub thread_name: &'static str,
    pub screen_offset: (i32, i32),
    pub enable_wda: bool,
    pub initial_capture_visible: bool,
    pub wda_refresh_ms: u32,
    pub resizable: bool,
    pub clamp_to_monitor: bool,
    pub min_size: (i32, i32),
    pub max_size: (i32, i32),
    pub resize_border_px: i32,
}

impl Default for LayeredWindowConfig {
    fn default() -> Self {
        Self {
            class_prefix: "GenshinHelperLayered",
            window_title: "GenshinHelperHUD",
            thread_name: "GH_LayeredHud",
            screen_offset: (0, 0),
            enable_wda: false,
            initial_capture_visible: false,
            wda_refresh_ms: WDA_REFRESH_MS,
            resizable: false,
            clamp_to_monitor: false,
            min_size: (220, 200),
            max_size: (720, 560),
            resize_border_px: 10,
        }
    }
}

impl From<OverlayConfig> for LayeredWindowConfig {
    fn from(config: OverlayConfig) -> Self {
        Self {
            class_prefix: config.class_prefix,
            window_title: config.window_title,
            thread_name: config.thread_name,
            screen_offset: config.screen_offset,
            enable_wda: config.enable_wda.unwrap_or(false),
            initial_capture_visible: config.initial_capture_visible.unwrap_or(false),
            wda_refresh_ms: config.wda_refresh_ms,
            resizable: config.resizable,
            clamp_to_monitor: config.clamp_to_monitor,
            min_size: config.min_size,
            max_size: config.max_size,
            resize_border_px: config.resize_border_px,
        }
    }
}

pub fn is_hud_offscreen_env() -> bool {
    false
}

pub fn resolve_screen_offset(configured: (i32, i32), _env_offscreen: bool) -> (i32, i32) {
    configured
}

pub fn query_monitor_work_area(_point_x: i32, _point_y: i32) -> (i32, i32, i32, i32) {
    (0, 0, 1920, 1080)
}

pub fn query_monitor_bounds(_point_x: i32, _point_y: i32) -> (i32, i32, i32, i32) {
    (0, 0, 1920, 1080)
}

pub fn rgba_to_premultiplied_bgra_into(rgba: &[u8], out_bgra: &mut [u8]) -> HudResult<()> {
    if !rgba.len().is_multiple_of(4) {
        return Err(crate::HudError::InvalidBuffer(format!(
            "RGBA slice length {} is not a multiple of 4",
            rgba.len()
        )));
    }
    if out_bgra.len() != rgba.len() {
        return Err(crate::HudError::InvalidBuffer(format!(
            "output BGRA length {} does not match input RGBA length {}",
            out_bgra.len(),
            rgba.len()
        )));
    }
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out_bgra.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = src[3] as u16;
        dst[0] = ((src[2] as u16 * a + 127) / 255) as u8;
        dst[1] = ((src[1] as u16 * a + 127) / 255) as u8;
        dst[2] = ((src[0] as u16 * a + 127) / 255) as u8;
        dst[3] = src[3];
    }
    Ok(())
}

pub fn premultiplied_rgba_to_bgra_into(pm_rgba: &[u8], out_bgra: &mut [u8]) -> HudResult<()> {
    if !pm_rgba.len().is_multiple_of(4) {
        return Err(crate::HudError::InvalidBuffer(format!(
            "premultiplied RGBA slice length {} is not a multiple of 4",
            pm_rgba.len()
        )));
    }
    if out_bgra.len() != pm_rgba.len() {
        return Err(crate::HudError::InvalidBuffer(format!(
            "output BGRA length {} does not match input premultiplied RGBA length {}",
            out_bgra.len(),
            pm_rgba.len()
        )));
    }
    for (src, dst) in pm_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out_bgra.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = src[3];
        dst[0] = src[2].min(a);
        dst[1] = src[1].min(a);
        dst[2] = src[0].min(a);
        dst[3] = a;
    }
    Ok(())
}

pub fn premultiplied_rgba_to_bgra(pm_rgba: &[u8]) -> HudResult<Vec<u8>> {
    let mut out = vec![0u8; pm_rgba.len()];
    premultiplied_rgba_to_bgra_into(pm_rgba, &mut out)?;
    Ok(out)
}

pub fn rgba_to_premultiplied_bgra(rgba: &[u8]) -> HudResult<Vec<u8>> {
    let mut out = vec![0u8; rgba.len()];
    rgba_to_premultiplied_bgra_into(rgba, &mut out)?;
    Ok(out)
}

pub struct LayeredWindowHost;

impl Default for LayeredWindowHost {
    fn default() -> Self {
        Self
    }
}

impl LayeredWindowHost {
    pub fn new(_config: LayeredWindowConfig) -> Self {
        Self
    }

    pub fn ensure_started<H, F>(&self, _make_handler: F) -> Option<isize>
    where
        H: LayeredHandler,
        F: FnOnce() -> H + Send + 'static,
    {
        None
    }

    pub fn post_overlay_message(&self, _msg: OverlayMessage) -> bool {
        false
    }

    pub fn set_capture_visible(&self, _visible: bool) -> bool {
        true
    }

    pub fn capture_visible(&self) -> bool {
        false
    }

    pub fn raw_hwnd(&self) -> Option<isize> {
        None
    }

    pub fn wda_refresh_count(&self) -> usize {
        0
    }

    pub fn is_visible(&self) -> bool {
        false
    }

    pub fn is_edit_mode(&self) -> bool {
        false
    }

    pub fn is_thread_running(&self) -> bool {
        false
    }

    pub fn set_screen_offset(&self, _offset: (i32, i32)) {}

    pub fn screen_offset(&self) -> (i32, i32) {
        (0, 0)
    }

    pub fn surface_size(&self) -> (i32, i32) {
        (0, 0)
    }

    pub fn surface_realloc_count(&self) -> usize {
        0
    }

    pub fn close(&self) {}
}

impl OverlayBackend for LayeredWindowHost {
    fn ensure_started(
        &self,
        _config: OverlayConfig,
        _handler: Box<dyn OverlayHandler>,
    ) -> Option<isize> {
        None
    }

    fn post_message(&self, _msg: OverlayMessage) -> bool {
        false
    }

    fn raw_window_id(&self) -> Option<isize> {
        None
    }

    fn is_visible(&self) -> bool {
        false
    }

    fn is_edit_mode(&self) -> bool {
        false
    }

    fn is_thread_running(&self) -> bool {
        false
    }

    fn set_screen_offset(&self, _offset: (i32, i32)) {}

    fn screen_offset(&self) -> (i32, i32) {
        (0, 0)
    }

    fn surface_size(&self) -> (i32, i32) {
        (0, 0)
    }

    fn surface_realloc_count(&self) -> usize {
        0
    }

    fn close(&self) {}
}

// Keep these names available to tests that use the portable conversion helpers.
pub fn compute_resize_hit_test(
    _screen_x: i32,
    _screen_y: i32,
    _rect: RectI32,
    _border_px: i32,
) -> u32 {
    0
}

pub fn clamp_sizing_rect(
    _edge: usize,
    _rect: &mut RectI32,
    _min_size: (i32, i32),
    _max_size: (i32, i32),
) {
}

pub fn apply_direct_drag_resize(
    _hit: u32,
    start_rect: RectI32,
    _dx: i32,
    _dy: i32,
    _min_size: (i32, i32),
    _max_size: (i32, i32),
    _work_area: Option<(i32, i32, i32, i32)>,
) -> RectI32 {
    start_rect
}

#[allow(dead_code)]
pub(crate) fn assert_hwnd_offscreen_from_virtual_desktop(_hwnd: isize) {}
