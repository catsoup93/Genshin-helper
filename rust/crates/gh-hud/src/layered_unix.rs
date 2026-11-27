//! Linux layer-shell overlay host (`wlr-layer-shell`, read-only/passive).
//!
//! The host runs a dedicated Wayland/calloop thread and implements the same
//! portable `OverlayBackend`/`OverlaySurface` contract as the Windows layered
//! window. It never injects input into the game; pointer events are only
//! accepted while the overlay is in edit mode.

#[path = "layered_unix/wayland.rs"]
mod wayland;

use crate::HudResult;
use gh_core::frame::RectI32;
use gh_core::platform::{
    GameDisplayInfo, OverlayBackend, OverlayConfig, OverlayHandler,
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

pub use gh_core::platform::{OverlayHandler as LayeredHandler, OverlayMessage, OverlaySurface};
pub use gh_core::{WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP_CAPTURE_AFFINITY};

pub const WDA_REFRESH_INTERVAL_MS: u64 = 2000;
pub const WDA_REFRESH_MS: u32 = 2000;
pub const CAPTURE_AFFINITY_MSG: u32 = gh_core::WM_APP_CAPTURE_AFFINITY;
pub const TIMER_ID_WDA_REFRESH: usize = 102;
pub const OFFSCREEN_TEST_OFFSET: (i32, i32) = (-20_000, -20_000);

pub const HTLEFT: u32 = 10;
pub const HTRIGHT: u32 = 11;
pub const HTTOP: u32 = 12;
pub const HTTOPLEFT: u32 = 13;
pub const HTTOPRIGHT: u32 = 14;
pub const HTBOTTOM: u32 = 15;
pub const HTBOTTOMLEFT: u32 = 16;
pub const HTBOTTOMRIGHT: u32 = 17;
pub const HTCAPTION: u32 = 2;

static GAME_DISPLAY: OnceLock<Mutex<Option<GameDisplayInfo>>> = OnceLock::new();
static GAME_DISPLAY_GENERATION: AtomicU64 = AtomicU64::new(0);
static NEXT_WINDOW_ID: AtomicUsize = AtomicUsize::new(1);
static OVERLAY_UNAVAILABLE_WARNED: std::sync::Once = std::sync::Once::new();

fn warn_overlay_unavailable(reason: &str) {
    OVERLAY_UNAVAILABLE_WARNED.call_once(|| {
        tracing::warn!(
            target: "gh_hud::overlay",
            "[Overlay] layer-shell overlay unavailable: {reason}; continuing without HUD overlay"
        );
    });
}

fn game_display_lock() -> &'static Mutex<Option<GameDisplayInfo>> {
    GAME_DISPLAY.get_or_init(|| Mutex::new(None))
}

/// Publishes the latest game-window/monitor geometry for overlay placement.
pub fn set_game_display_info(info: Option<GameDisplayInfo>) {
    let mut guard = game_display_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if *guard != info {
        *guard = info;
        GAME_DISPLAY_GENERATION.fetch_add(1, Ordering::Release);
    }
}

pub(crate) fn current_game_display_info() -> Option<GameDisplayInfo> {
    game_display_lock()
        .lock()
        .ok()
        .and_then(|guard| *guard)
}

pub(crate) fn game_display_generation() -> u64 {
    GAME_DISPLAY_GENERATION.load(Ordering::Acquire)
}

/// Game-window size used by the toast/nav renderers on Unix.
pub fn screen_dimensions() -> (i32, i32) {
    current_game_display_info()
        .map(|info| {
            (
                info.game_rect.width.max(1),
                info.game_rect.height.max(1),
            )
        })
        .unwrap_or((1920, 1080))
}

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
    /// Explicit Wayland output name; `GH_OVERLAY_OUTPUT` is the default.
    pub output_name: Option<String>,
}

pub(crate) fn env_output_name() -> Option<String> {
    std::env::var("GH_OVERLAY_OUTPUT")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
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
            output_name: env_output_name(),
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
            output_name: env_output_name(),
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
    let (width, height) = screen_dimensions();
    (0, 0, width, height)
}

pub fn query_monitor_bounds(_point_x: i32, _point_y: i32) -> (i32, i32, i32, i32) {
    let (width, height) = screen_dimensions();
    (0, 0, width, height)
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

/// Pure hit-test resolver shared with the Wayland pointer path.
pub fn compute_resize_hit_test(screen_x: i32, screen_y: i32, rect: RectI32, border_px: i32) -> u32 {
    let border = border_px.max(4);
    let left = screen_x < rect.x + border;
    let right = screen_x >= rect.x + rect.width - border;
    let top = screen_y < rect.y + border;
    let bottom = screen_y >= rect.y + rect.height - border;
    match (left, right, top, bottom) {
        (true, _, true, _) => HTTOPLEFT,
        (_, true, true, _) => HTTOPRIGHT,
        (true, _, _, true) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (true, _, _, _) => HTLEFT,
        (_, true, _, _) => HTRIGHT,
        (_, _, true, _) => HTTOP,
        (_, _, _, true) => HTBOTTOM,
        _ => HTCAPTION,
    }
}

pub fn clamp_sizing_rect(
    edge: usize,
    rect: &mut RectI32,
    min_size: (i32, i32),
    max_size: (i32, i32),
) {
    let min_w = min_size.0.max(32);
    let min_h = min_size.1.max(32);
    let max_w = max_size.0.max(min_w);
    let max_h = max_size.1.max(min_h);
    let clamped_w = rect.width.clamp(min_w, max_w);
    if clamped_w != rect.width {
        if matches!(edge as u32, HTLEFT | HTTOPLEFT | HTBOTTOMLEFT) {
            rect.x += rect.width - clamped_w;
        }
        rect.width = clamped_w;
    }
    let clamped_h = rect.height.clamp(min_h, max_h);
    if clamped_h != rect.height {
        if matches!(edge as u32, HTTOP | HTTOPLEFT | HTTOPRIGHT) {
            rect.y += rect.height - clamped_h;
        }
        rect.height = clamped_h;
    }
}

/// Direct-manipulation move/resize geometry, shared with the Wayland pointer path.
pub fn apply_direct_drag_resize(
    hit: u32,
    start_rect: RectI32,
    dx: i32,
    dy: i32,
    min_size: (i32, i32),
    max_size: (i32, i32),
    work_area: Option<(i32, i32, i32, i32)>,
) -> RectI32 {
    let min_w = min_size.0.max(32);
    let min_h = min_size.1.max(32);
    let max_w = max_size.0.max(min_w);
    let max_h = max_size.1.max(min_h);

    if hit == HTCAPTION {
        let mut x = start_rect.x.saturating_add(dx);
        let mut y = start_rect.y.saturating_add(dy);
        let width = start_rect.width.clamp(min_w, max_w);
        let height = start_rect.height.clamp(min_h, max_h);
        if let Some((left, top, right, bottom)) = work_area
            && right > left
            && bottom > top
        {
            x = x.clamp(left, (right - width).max(left));
            y = y.clamp(top, (bottom - height).max(top));
        }
        return RectI32 {
            x,
            y,
            width,
            height,
        };
    }

    let mut left = start_rect.x;
    let mut top = start_rect.y;
    let mut right = start_rect.x.saturating_add(start_rect.width);
    let mut bottom = start_rect.y.saturating_add(start_rect.height);
    let moves_left = matches!(hit, HTLEFT | HTTOPLEFT | HTBOTTOMLEFT);
    let moves_right = matches!(hit, HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT);
    let moves_top = matches!(hit, HTTOP | HTTOPLEFT | HTTOPRIGHT);
    let moves_bottom = matches!(hit, HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT);

    if moves_left {
        let mut new_left = left.saturating_add(dx);
        if let Some((work_left, _, _, _)) = work_area {
            new_left = new_left.max(work_left);
        }
        left = new_left.clamp(right.saturating_sub(max_w), right.saturating_sub(min_w));
    } else if moves_right {
        let mut new_right = right.saturating_add(dx);
        if let Some((_, _, work_right, _)) = work_area {
            new_right = new_right.min(work_right);
        }
        right = new_right.clamp(left.saturating_add(min_w), left.saturating_add(max_w));
    }

    if moves_top {
        let mut new_top = top.saturating_add(dy);
        if let Some((_, work_top, _, _)) = work_area {
            new_top = new_top.max(work_top);
        }
        top = new_top.clamp(bottom.saturating_sub(max_h), bottom.saturating_sub(min_h));
    } else if moves_bottom {
        let mut new_bottom = bottom.saturating_add(dy);
        if let Some((_, _, _, work_bottom)) = work_area {
            new_bottom = new_bottom.min(work_bottom);
        }
        bottom = new_bottom.clamp(top.saturating_add(min_h), top.saturating_add(max_h));
    }

    RectI32 {
        x: left,
        y: top,
        width: (right - left).max(min_w),
        height: (bottom - top).max(min_h),
    }
}

pub(crate) struct HostShared {
    pub window_id: isize,
    pub visible: AtomicBool,
    pub edit_mode: AtomicBool,
    pub click_through: AtomicBool,
    pub running: AtomicBool,
    pub surface_size: Mutex<(i32, i32)>,
    pub realloc_count: AtomicUsize,
    pub screen_offset: Mutex<(i32, i32)>,
}

impl HostShared {
    fn new(screen_offset: (i32, i32)) -> Self {
        Self {
            window_id: NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed) as isize,
            visible: AtomicBool::new(false),
            edit_mode: AtomicBool::new(false),
            click_through: AtomicBool::new(true),
            running: AtomicBool::new(false),
            surface_size: Mutex::new((0, 0)),
            realloc_count: AtomicUsize::new(0),
            screen_offset: Mutex::new(screen_offset),
        }
    }

    pub fn set_surface_size(&self, size: (i32, i32)) {
        *self
            .surface_size
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = size;
    }

    pub fn screen_offset(&self) -> (i32, i32) {
        *self
            .screen_offset
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub(crate) enum HostCommand {
    Message(OverlayMessage),
    SetScreenOffset((i32, i32)),
    Close,
}

pub struct LayeredWindowHost {
    shared: Arc<HostShared>,
    config: Mutex<LayeredWindowConfig>,
    channel: Mutex<Option<calloop::channel::Sender<HostCommand>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for LayeredWindowHost {
    fn default() -> Self {
        Self::new(LayeredWindowConfig::default())
    }
}

impl LayeredWindowHost {
    pub fn new(config: LayeredWindowConfig) -> Self {
        let shared = Arc::new(HostShared::new(config.screen_offset));
        Self {
            shared,
            config: Mutex::new(config),
            channel: Mutex::new(None),
            thread: Mutex::new(None),
        }
    }

    pub fn ensure_started<H, F>(&self, make_handler: F) -> Option<isize>
    where
        H: LayeredHandler,
        F: FnOnce() -> H + Send + 'static,
    {
        if self.shared.running.load(Ordering::Acquire) {
            return Some(self.shared.window_id);
        }

        let mut thread_guard = self
            .thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let need_spawn = thread_guard
            .as_ref()
            .is_none_or(|handle| handle.is_finished());
        if need_spawn {
            let (sender, receiver) = calloop::channel::channel();
            let (ready_tx, ready_rx) =
                std::sync::mpsc::sync_channel::<Result<(), String>>(1);
            let config = self
                .config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let shared = Arc::clone(&self.shared);
            let handler: Box<dyn OverlayHandler> = Box::new(make_handler());
            let handle = match std::thread::Builder::new()
                .name(config.thread_name.to_owned())
                .spawn(move || {
                    let result = wayland::run_wayland(
                        config,
                        handler,
                        shared,
                        receiver,
                        ready_tx.clone(),
                    );
                    if let Err(err) = result {
                        let _ = ready_tx.send(Err(err));
                    }
                }) {
                Ok(handle) => handle,
                Err(err) => {
                    warn_overlay_unavailable(&format!("could not start thread: {err}"));
                    return None;
                }
            };

            match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
                Ok(Ok(())) => {
                    *self
                        .channel
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sender);
                    *thread_guard = Some(handle);
                    self.shared.running.store(true, Ordering::Release);
                    Some(self.shared.window_id)
                }
                Ok(Err(err)) => {
                    warn_overlay_unavailable(&err);
                    None
                }
                Err(_) => {
                    warn_overlay_unavailable("startup timed out");
                    None
                }
            }
        } else {
            Some(self.shared.window_id)
        }
    }

    pub fn post_overlay_message(&self, msg: OverlayMessage) -> bool {
        self.channel.lock().ok().is_some_and(|guard| {
            guard
                .as_ref()
                .is_some_and(|sender| sender.send(HostCommand::Message(msg)).is_ok())
        })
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
        self.shared.visible.load(Ordering::Acquire)
    }

    pub fn is_edit_mode(&self) -> bool {
        self.shared.edit_mode.load(Ordering::Acquire)
    }

    pub fn is_thread_running(&self) -> bool {
        self.shared.running.load(Ordering::Acquire)
    }

    pub fn set_screen_offset(&self, offset: (i32, i32)) {
        *self
            .shared
            .screen_offset
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = offset;
        if let Ok(guard) = self.channel.lock()
            && let Some(sender) = guard.as_ref()
        {
            let _ = sender.send(HostCommand::SetScreenOffset(offset));
        }
    }

    pub fn screen_offset(&self) -> (i32, i32) {
        self.shared.screen_offset()
    }

    pub fn surface_size(&self) -> (i32, i32) {
        *self
            .shared
            .surface_size
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn surface_realloc_count(&self) -> usize {
        self.shared.realloc_count.load(Ordering::Acquire)
    }

    pub fn close(&self) {
        self.shared.running.store(false, Ordering::Release);
        if let Ok(guard) = self.channel.lock()
            && let Some(sender) = guard.as_ref()
        {
            let _ = sender.send(HostCommand::Close);
        }
        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for LayeredWindowHost {
    fn drop(&mut self) {
        self.close();
    }
}

impl OverlayBackend for LayeredWindowHost {
    fn ensure_started(
        &self,
        config: OverlayConfig,
        handler: Box<dyn OverlayHandler>,
    ) -> Option<isize> {
        if !self.shared.running.load(Ordering::Acquire) {
            *self
                .config
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = config.into();
        }
        self.ensure_started(move || handler)
    }

    fn post_message(&self, msg: OverlayMessage) -> bool {
        self.post_overlay_message(msg)
    }

    fn raw_window_id(&self) -> Option<isize> {
        if self.is_thread_running() {
            Some(self.shared.window_id)
        } else {
            None
        }
    }

    fn is_visible(&self) -> bool {
        LayeredWindowHost::is_visible(self)
    }

    fn is_edit_mode(&self) -> bool {
        LayeredWindowHost::is_edit_mode(self)
    }

    fn is_thread_running(&self) -> bool {
        LayeredWindowHost::is_thread_running(self)
    }

    fn set_screen_offset(&self, offset: (i32, i32)) {
        LayeredWindowHost::set_screen_offset(self, offset);
    }

    fn screen_offset(&self) -> (i32, i32) {
        LayeredWindowHost::screen_offset(self)
    }

    fn surface_size(&self) -> (i32, i32) {
        LayeredWindowHost::surface_size(self)
    }

    fn surface_realloc_count(&self) -> usize {
        LayeredWindowHost::surface_realloc_count(self)
    }

    fn set_capture_visible(&self, _visible: bool) -> bool {
        true
    }

    fn capture_visible(&self) -> bool {
        false
    }

    fn close(&self) {
        LayeredWindowHost::close(self);
    }
}

#[allow(dead_code)]
pub(crate) fn assert_hwnd_offscreen_from_virtual_desktop(_hwnd: isize) {}
