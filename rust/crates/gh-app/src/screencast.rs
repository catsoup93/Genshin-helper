//! Linux screen capture through xdg-desktop-portal ScreenCast and PipeWire.
//!
//! The portal asks the user for a WINDOW source (client-area frames) and falls
//! back to whatever source the user picked, typically a MONITOR. The returned
//! PipeWire remote is read on a dedicated thread; only the newest frame is
//! kept. Region captures crop that frame, so the compositor is never asked for
//! a second stream.
//!
//! Capture is passive: the game process is not touched, and the portal only
//! observes the selected surface.

use gh_core::frame::{FrameBuf, PixelFormat, RectI32};
use gh_core::platform::{CaptureBackend, WindowCaptureOutcome, WindowId};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::Pod;
use spa::param::video::{VideoFormat, VideoInfoRaw};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const TOKEN_FILE: &str = "portal_screencast_token";
const BPP: usize = 4;
static MONITOR_SOURCE_WARNING: std::sync::Once = std::sync::Once::new();
/// A producer that stops sending frames is treated as stalled rather than
/// serving the last frame forever. Screen casts normally send at the negotiated
/// framerate, so this only trips on a broken/paused producer.
const STALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Live PipeWire capture backend with a portal-owned session.
pub struct PipeWireCapture {
    shared: Arc<CaptureState>,
    stop: Arc<AtomicBool>,
    control: Mutex<Control>,
}

struct Control {
    quit: Option<pw::channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    closed: bool,
}

impl PipeWireCapture {
    /// Starts the portal dialog and capture loop in the background.
    ///
    /// Returns immediately. Until the first frame arrives every capture returns
    /// `None`; while the portal is open but warming up, window captures report
    /// `WarmingUp`.
    pub fn start() -> Self {
        let shared = Arc::new(CaptureState::new());
        let stop = Arc::new(AtomicBool::new(false));
        let (quit, quit_rx) = pw::channel::channel();

        let shared_thread = Arc::clone(&shared);
        let stop_thread = Arc::clone(&stop);
        let quit_watch = quit.clone();
        let thread = std::thread::Builder::new()
            .name("gh-portal-capture".to_owned())
            .spawn(move || portal_thread(shared_thread, quit_rx, quit_watch, stop_thread))
            .map_err(|err| {
                shared.fail(format!("could not start portal thread: {err}"));
            })
            .ok();

        Self {
            shared,
            stop,
            control: Mutex::new(Control {
                quit: Some(quit),
                thread,
                closed: false,
            }),
        }
    }

    /// True while the portal session is open and has not errored out.
    pub fn session_open(&self) -> bool {
        self.shared.session_open()
    }

    /// True while the stream is actively delivering fresh frames.
    ///
    /// False while the portal is still warming up, while PipeWire reports a
    /// paused/error/connecting stream, after the portal session closes, and
    /// when no buffer has arrived for [`STALL_TIMEOUT`].
    pub fn is_delivering(&self) -> bool {
        self.shared.is_delivering()
    }

    /// Current stream rectangle, if a size is known.
    ///
    /// A WINDOW stream starts at `(0, 0)` because its frames are client-area
    /// relative. A MONITOR stream uses the portal's compositor position so
    /// `capture_region` screen coordinates line up with the monitor origin.
    pub fn stream_rect(&self) -> Option<RectI32> {
        let guard = self.shared.meta.lock().ok()?;
        let meta = guard
            .as_ref()
            .filter(|meta| meta.width > 0 && meta.height > 0)?;
        Some(RectI32 {
            x: meta.origin_x,
            y: meta.origin_y,
            width: meta.width as i32,
            height: meta.height as i32,
        })
    }

    /// True when the selected portal source is a single window.
    pub fn source_is_window(&self) -> bool {
        self.shared.source_is_window()
    }

    /// Monitor rectangle in compositor logical coordinates for a monitor source.
    pub fn monitor_rect(&self) -> Option<RectI32> {
        self.shared.monitor_rect()
    }

    fn capture(&self, left: i32, top: i32, width: i32, height: i32, bgra: bool) -> Option<FrameBuf> {
        self.shared.crop(left, top, width, height, bgra)
    }
}

impl CaptureBackend for PipeWireCapture {
    fn capture_region(&self, left: i32, top: i32, width: i32, height: i32) -> Option<FrameBuf> {
        self.capture(left, top, width, height, false)
    }

    fn capture_region_bgra(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<FrameBuf> {
        self.capture(left, top, width, height, true)
    }

    fn capture_window_client_outcome(
        &self,
        _window: WindowId,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> WindowCaptureOutcome {
        match self.capture(left, top, width, height, false) {
            Some(frame) => WindowCaptureOutcome::Frame(frame),
            None if self.shared.session_open() => WindowCaptureOutcome::WarmingUp,
            None => WindowCaptureOutcome::Failed,
        }
    }

    fn capture_window_client(
        &self,
        _window: WindowId,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    ) -> Option<FrameBuf> {
        self.capture(left, top, width, height, false)
    }

    fn window_capture_status(&self) -> String {
        self.shared.status()
    }

    fn close(&self) {
        let mut control = match self.control.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if control.closed {
            return;
        }
        control.closed = true;
        self.stop.store(true, Ordering::Release);
        if let Some(quit) = control.quit.take() {
            let _ = quit.send(());
        }
        if let Some(thread) = control.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for PipeWireCapture {
    fn drop(&mut self) {
        self.close();
    }
}

struct CaptureState {
    latest: Mutex<Option<Arc<FrameBuf>>>,
    meta: Mutex<Option<StreamMeta>>,
    status: Mutex<String>,
    last_frame: Mutex<Option<Instant>>,
    open: AtomicBool,
    closed: AtomicBool,
    terminal: AtomicBool,
    streaming: AtomicBool,
}

#[derive(Clone, Copy)]
struct StreamMeta {
    width: u32,
    height: u32,
    logical_width: u32,
    logical_height: u32,
    origin_x: i32,
    origin_y: i32,
    window: bool,
}

impl CaptureState {
    fn new() -> Self {
        Self {
            latest: Mutex::new(None),
            meta: Mutex::new(None),
            status: Mutex::new("portal(connecting)".to_owned()),
            last_frame: Mutex::new(None),
            open: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            streaming: AtomicBool::new(false),
        }
    }

    fn session_open(&self) -> bool {
        self.open.load(Ordering::Acquire) && !self.closed.load(Ordering::Acquire)
    }

    fn is_delivering(&self) -> bool {
        if !self.session_open() || !self.streaming.load(Ordering::Acquire) {
            return false;
        }
        let last = self.last_frame.lock().ok().and_then(|guard| *guard);
        last.is_some_and(|at| at.elapsed() <= STALL_TIMEOUT)
    }

    fn set_streaming(&self, streaming: bool) {
        self.streaming.store(streaming, Ordering::Release);
    }

    fn source_label(&self) -> &'static str {
        let window = self
            .meta
            .lock()
            .ok()
            .and_then(|meta| meta.as_ref().map(|meta| meta.window))
            .unwrap_or(false);
        if window { "window" } else { "monitor" }
    }

    fn source_is_window(&self) -> bool {
        self.meta
            .lock()
            .ok()
            .and_then(|meta| meta.as_ref().map(|meta| meta.window))
            .unwrap_or(false)
    }

    fn monitor_rect(&self) -> Option<RectI32> {
        let guard = self.meta.lock().ok()?;
        let meta = guard.as_ref().filter(|meta| !meta.window)?;
        let width = meta.logical_width.max(1) as i32;
        let height = meta.logical_height.max(1) as i32;
        Some(RectI32 {
            x: meta.origin_x,
            y: meta.origin_y,
            width,
            height,
        })
    }

    fn status(&self) -> String {
        self.status
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn set_status(&self, status: impl Into<String>) {
        // Once a terminal state is recorded, later stream callbacks must not
        // overwrite the reason the capture stopped.
        if self.terminal.load(Ordering::Acquire) {
            return;
        }
        self.write_status(status.into());
    }

    fn write_status(&self, status: String) {
        tracing::info!(target: "gh_app::capture", "{status}");
        match self.status.lock() {
            Ok(mut guard) => *guard = status,
            Err(poisoned) => *poisoned.into_inner() = status,
        }
    }

    fn set_meta(&self, meta: StreamMeta) {
        let mut guard = match self.meta.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let resized = guard
            .as_ref()
            .is_none_or(|old| old.width != meta.width || old.height != meta.height);
        *guard = Some(meta);
        drop(guard);
        if resized {
            // Frames from the old size must not be cropped with the new size.
            self.clear_frame();
        }
    }

    fn publish(&self, frame: FrameBuf) {
        match self.latest.lock() {
            Ok(mut guard) => *guard = Some(Arc::new(frame)),
            Err(poisoned) => *poisoned.into_inner() = Some(Arc::new(frame)),
        }
        match self.last_frame.lock() {
            Ok(mut guard) => *guard = Some(Instant::now()),
            Err(poisoned) => *poisoned.into_inner() = Some(Instant::now()),
        }
    }

    fn clear_frame(&self) {
        match self.latest.lock() {
            Ok(mut guard) => *guard = None,
            Err(poisoned) => *poisoned.into_inner() = None,
        }
    }

    fn mark_closed(&self, reason: impl Into<String>) {
        self.terminal.store(true, Ordering::Release);
        self.closed.store(true, Ordering::Release);
        self.open.store(false, Ordering::Release);
        self.streaming.store(false, Ordering::Release);
        self.clear_frame();
        self.write_status(format!("portal(closed: {})", reason.into()));
    }

    fn fail(&self, reason: impl Into<String>) {
        self.terminal.store(true, Ordering::Release);
        self.open.store(false, Ordering::Release);
        self.streaming.store(false, Ordering::Release);
        self.clear_frame();
        self.write_status(format!("portal(error: {})", reason.into()));
    }

    fn crop(
        &self,
        left: i32,
        top: i32,
        width: i32,
        height: i32,
        bgra: bool,
    ) -> Option<FrameBuf> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let frame = self.latest.lock().ok()?.clone()?;
        let (origin_x, origin_y) = self
            .meta
            .lock()
            .ok()
            .and_then(|meta| meta.as_ref().map(|m| (m.origin_x, m.origin_y)))
            .unwrap_or((0, 0));

        let x = i64::from(left) - i64::from(origin_x);
        let y = i64::from(top) - i64::from(origin_y);
        let w = u32::try_from(width).ok()?;
        let h = u32::try_from(height).ok()?;
        if x < 0 || y < 0 {
            return None;
        }
        let x = u32::try_from(x).ok()?;
        let y = u32::try_from(y).ok()?;
        if x.checked_add(w)? > frame.width || y.checked_add(h)? > frame.height {
            return None;
        }

        let src_channels = 3usize;
        let dst_channels = if bgra { 4usize } else { 3usize };
        let src_stride = frame.stride;
        let dst_stride = w as usize * dst_channels;
        let mut data = Vec::with_capacity(dst_stride * h as usize);
        for row in y..y + h {
            let start = row as usize * src_stride + x as usize * src_channels;
            let src = &frame.data[start..start + w as usize * src_channels];
            if bgra {
                for px in src.as_chunks::<3>().0 {
                    data.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
            } else {
                data.extend_from_slice(src);
            }
        }
        Some(FrameBuf {
            width: w,
            height: h,
            stride: dst_stride,
            format: if bgra {
                PixelFormat::Bgra8
            } else {
                PixelFormat::Bgr8
            },
            data,
        })
    }
}

struct PortalHandoff {
    fd: OwnedFd,
    node_id: u32,
    session: ashpd::desktop::Session<ashpd::desktop::screencast::Screencast>,
    meta: StreamMeta,
    source_label: String,
}

fn portal_thread(
    shared: Arc<CaptureState>,
    quit_rx: pw::channel::Receiver<()>,
    quit: pw::channel::Sender<()>,
    stop: Arc<AtomicBool>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            shared.fail(format!("tokio runtime: {err}"));
            return;
        }
    };

    let handoff = runtime.block_on(async {
        let open = open_portal();
        tokio::pin!(open);
        loop {
            tokio::select! {
                result = &mut open => break Some(result),
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if stop.load(Ordering::Acquire) {
                        // Application shutdown while the portal dialog is open.
                        shared.set_status("portal(cancelled)".to_owned());
                        return None;
                    }
                }
            }
        }
    });

    let Some(handoff) = handoff else {
        return;
    };
    let handoff = match handoff {
        Ok(handoff) => handoff,
        Err(err) => {
            shared.fail(err);
            return;
        }
    };

    shared.set_meta(handoff.meta);
    if handoff.meta.width > 0 && handoff.meta.height > 0 {
        tracing::info!(
            target: "gh_app::capture",
            source = %handoff.source_label,
            width = handoff.meta.width,
            height = handoff.meta.height,
            "[Capture] ScreenCast source: {} {}x{}",
            handoff.source_label,
            handoff.meta.width,
            handoff.meta.height
        );
    } else {
        tracing::info!(
            target: "gh_app::capture",
            source = %handoff.source_label,
            "[Capture] ScreenCast source: {} (size pending)",
            handoff.source_label
        );
    }
    shared.set_status(format!(
        "portal({} {}x{})",
        handoff.source_label, handoff.meta.width, handoff.meta.height
    ));
    if !handoff.meta.window {
        MONITOR_SOURCE_WARNING.call_once(|| {
            tracing::warn!(
                target: "gh_app::capture",
                "[Capture] source is a monitor; the HUD overlay will appear in the captured frame and may contaminate CV. Select a WINDOW source for clean overlay separation."
            );
        });
    }

    let shared_pw = Arc::clone(&shared);
    let stop_pw = Arc::clone(&stop);
    let pipewire_thread = std::thread::Builder::new()
        .name("gh-pipewire-capture".to_owned())
        .spawn(move || {
            if let Err(err) = run_pipewire(handoff.fd, handoff.node_id, shared_pw.clone(), quit_rx)
            {
                shared_pw.fail(format!("pipewire: {err}"));
                // Wakes the portal watcher; no frame can arrive without a loop.
                stop_pw.store(true, Ordering::Release);
            }
        });

    let pipewire_thread = match pipewire_thread {
        Ok(thread) => thread,
        Err(err) => {
            shared.fail(format!("could not start pipewire thread: {err}"));
            return;
        }
    };

    runtime.block_on(watch_session(handoff.session, &shared, &quit, &stop));

    // The pipewire loop owns the only remaining receiver. It exits either from
    // the quit message or because the stream/session was torn down.
    stop.store(true, Ordering::Release);
    let _ = pipewire_thread.join();
}

async fn open_portal() -> Result<PortalHandoff, String> {
    use ashpd::desktop::screencast::{
        CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
    };
    use ashpd::desktop::PersistMode;

    let proxy = Screencast::new()
        .await
        .map_err(|err| format!("ScreenCast portal unavailable: {err}"))?;
    let session = proxy
        .create_session(Default::default())
        .await
        .map_err(|err| format!("could not create portal session: {err}"))?;

    let token = load_restore_token();
    let mut options = SelectSourcesOptions::default()
        .set_cursor_mode(CursorMode::HIDDEN)
        .set_sources(SourceType::WINDOW | SourceType::MONITOR)
        .set_multiple(false)
        .set_persist_mode(PersistMode::ExplicitlyRevoked);
    if let Some(token) = token.as_deref() {
        options = options.set_restore_token(token);
    }
    proxy
        .select_sources(&session, options)
        .await
        .map_err(|err| format!("could not select portal sources: {err}"))?;

    let streams = proxy
        .start(&session, None, Default::default())
        .await
        .map_err(|err| format!("could not start portal session: {err}"))?
        .response()
        .map_err(|err| format!("portal start failed: {err}"))?;

    if let Some(token) = streams.restore_token() {
        save_restore_token(token);
    }

    // Prefer a WINDOW stream for client-area frames; otherwise keep the first
    // stream, which is normally a monitor.
    let stream = streams
        .streams()
        .iter()
        .find(|stream| stream.source_type() == Some(SourceType::WINDOW))
        .or_else(|| streams.streams().first())
        .ok_or_else(|| "portal returned no streams".to_owned())?;

    let (width, height) = stream
        .size()
        .map(|(width, height)| (width.max(0) as u32, height.max(0) as u32))
        .unwrap_or((0, 0));
    let window = stream.source_type() == Some(SourceType::WINDOW);
    let (origin_x, origin_y) = match stream.position() {
        Some((x, y)) if !window => (x, y),
        _ => (0, 0),
    };

    let source_label = if window { "window" } else { "monitor" }.to_owned();
    let fd = proxy
        .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
        .await
        .map_err(|err| format!("could not open PipeWire remote: {err}"))?;

    Ok(PortalHandoff {
        fd,
        node_id: stream.pipe_wire_node_id(),
        session,
        meta: StreamMeta {
            width,
            height,
            logical_width: width,
            logical_height: height,
            origin_x,
            origin_y,
            window,
        },
        source_label,
    })
}

async fn wait_for_stop(stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn watch_session(
    session: ashpd::desktop::Session<ashpd::desktop::screencast::Screencast>,
    shared: &CaptureState,
    quit: &pw::channel::Sender<()>,
    stop: &AtomicBool,
) {
    use futures_util::StreamExt;

    let closed = tokio::select! {
        result = session.receive_closed() => result,
        _ = wait_for_stop(stop) => return,
    };
    let closed = match closed {
        Ok(closed) => closed,
        Err(err) => {
            shared.set_status(format!("portal(close-watch unavailable: {err})"));
            wait_for_stop(stop).await;
            return;
        }
    };
    let mut closed = std::pin::pin!(closed);

    while !stop.load(Ordering::Acquire) {
        match tokio::time::timeout(Duration::from_millis(250), closed.next()).await {
            Ok(Some(_)) => {
                shared.mark_closed("session closed by portal");
                let _ = quit.send(());
                return;
            }
            Ok(None) => {
                shared.mark_closed("session signal ended");
                let _ = quit.send(());
                return;
            }
            Err(_) => {}
        }
    }
}

struct PwUserData {
    format: VideoInfoRaw,
    shared: Arc<CaptureState>,
    width: u32,
    height: u32,
}

fn run_pipewire(
    fd: OwnedFd,
    node_id: u32,
    shared: Arc<CaptureState>,
    quit_rx: pw::channel::Receiver<()>,
) -> Result<(), String> {
    use pw::properties::properties;

    let mainloop = pw::main_loop::MainLoopRc::new(None)
        .map_err(|err| format!("main loop: {err}"))?;
    let _quit = quit_rx.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        move |_| mainloop.quit()
    });

    let context = pw::context::ContextRc::new(&mainloop, None)
        .map_err(|err| format!("context: {err}"))?;
    let core = context
        .connect_fd_rc(fd, None)
        .map_err(|err| format!("connect remote: {err}"))?;

    let props = properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
        *pw::keys::APP_NAME => "Genshin Helper",
        *pw::keys::NODE_NAME => "genshin-helper-capture",
    };
    let stream = pw::stream::StreamRc::new(core, "genshin-helper-capture", props)
        .map_err(|err| format!("stream: {err}"))?;

    let user_data = PwUserData {
        format: VideoInfoRaw::default(),
        shared: Arc::clone(&shared),
        width: 0,
        height: 0,
    };
    let listener = stream
        .add_local_listener_with_user_data(user_data)
        .state_changed(|_stream, user_data, _old, new| {
            use pw::stream::StreamState;
            match new {
                StreamState::Streaming => {
                    user_data.shared.set_streaming(true);
                    if user_data.width > 0 && user_data.height > 0 {
                        user_data.shared.set_status(format!(
                            "pipewire(streaming {} {}x{} {})",
                            user_data.shared.source_label(),
                            user_data.width,
                            user_data.height,
                            format_name(user_data.format.format())
                        ));
                    }
                }
                StreamState::Paused => {
                    // A paused stream stops updating the last frame; do not
                    // serve stale pixels as if they were live or report a
                    // window to the tracking loop.
                    user_data.shared.set_streaming(false);
                    user_data.shared.clear_frame();
                    user_data.shared.set_status("pipewire(paused)".to_owned());
                }
                StreamState::Error(err) => {
                    user_data.shared.set_streaming(false);
                    user_data.shared.fail(format!("stream error: {err}"));
                }
                StreamState::Unconnected | StreamState::Connecting => {
                    user_data.shared.set_streaming(false);
                }
            }
        })
        .param_changed(|_stream, user_data, id, param| {
            let Some(param) = param else {
                return;
            };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            if user_data.format.parse(param).is_err() {
                return;
            }
            let size = user_data.format.size();
            if size.width == 0 || size.height == 0 {
                return;
            }
            let width = size.width;
            let height = size.height;
            if width == user_data.width && height == user_data.height {
                return;
            }
            user_data.width = width;
            user_data.height = height;

            // Keep the portal's origin for MONITOR streams; a WINDOW stream
            // starts at the client-area origin.
            let (origin, window, logical_width, logical_height) = user_data
                .shared
                .meta
                .lock()
                .ok()
                .and_then(|meta| {
                    meta.as_ref().map(|meta| {
                        (
                            (meta.origin_x, meta.origin_y),
                            meta.window,
                            meta.logical_width,
                            meta.logical_height,
                        )
                    })
                })
                .unwrap_or(((0, 0), false, 0, 0));
            user_data.shared.set_meta(StreamMeta {
                width,
                height,
                logical_width: if logical_width > 0 {
                    logical_width
                } else {
                    width
                },
                logical_height: if logical_height > 0 {
                    logical_height
                } else {
                    height
                },
                origin_x: origin.0,
                origin_y: origin.1,
                window,
            });

            let source = if window { "window" } else { "monitor" };
            let format = format_name(user_data.format.format());
            tracing::info!(
                target: "gh_app::capture",
                source,
                width,
                height,
                format,
                "[Capture] PipeWire stream: {} {}x{} {}",
                source,
                width,
                height,
                format
            );
            if u64::from(width) * 9 != u64::from(height) * 16 {
                tracing::warn!(
                    target: "gh_app::capture",
                    width,
                    height,
                    "[Capture] stream aspect is not 16:9 ({}x{}); UI scaling uses height/1080 and overlays may clip",
                    width,
                    height
                );
            }
            user_data.shared.set_status(format!(
                "pipewire({} {}x{} {})",
                source, width, height, format
            ));
        })
        .process(|stream, user_data| {
            user_data.process(stream);
        })
        .register()
        .map_err(|err| format!("listener: {err}"))?;

    let object = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 1920,
                height: 1080
            },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: 16384,
                height: 16384
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 30, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction {
                num: 1000,
                denom: 1
            }
        ),
    );

    let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(object),
    )
    .map_err(|err| format!("format pod: {err}"))?
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&values).ok_or_else(|| "invalid format pod".to_owned())?];

    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node_id),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|err| format!("connect stream: {err}"))?;

    shared.set_status("pipewire(connected)".to_owned());
    mainloop.run();
    drop(listener);
    Ok(())
}

impl PwUserData {
    fn process(&mut self, stream: &pw::stream::Stream) {
        let Some(mut buffer) = stream.dequeue_buffer() else {
            return;
        };
        let datas = buffer.datas_mut();
        let Some(data) = datas.first_mut() else {
            return;
        };

        let chunk = data.chunk();
        if chunk
            .flags()
            .contains(spa::buffer::ChunkFlags::CORRUPTED)
        {
            return;
        }
        let offset = chunk.offset() as usize;
        let size = chunk.size() as usize;
        let stride = chunk.stride();
        let Some(bytes) = data.data() else {
            return;
        };

        let Some(frame) = convert_frame(
            bytes,
            offset,
            size,
            stride,
            self.width as usize,
            self.height as usize,
            self.format.format(),
        ) else {
            return;
        };
        self.shared.publish(frame);
    }
}

fn format_name(format: VideoFormat) -> &'static str {
    if format == VideoFormat::BGRx {
        "BGRx"
    } else if format == VideoFormat::BGRA {
        "BGRA"
    } else if format == VideoFormat::RGBx {
        "RGBx"
    } else if format == VideoFormat::RGBA {
        "RGBA"
    } else {
        "unsupported"
    }
}

/// Converts one negotiated PipeWire buffer to packed BGR8.
///
/// Handles `BGRx`/`BGRA`/`RGBx`/`RGBA`, chunk offsets, stride padding, zero
/// stride (tightly packed) and negative stride (bottom-up rows). Any buffer
/// that does not fit its chunk is rejected rather than read out of bounds.
fn convert_frame(
    bytes: &[u8],
    offset: usize,
    size: usize,
    stride: i32,
    width: usize,
    height: usize,
    format: VideoFormat,
) -> Option<FrameBuf> {
    if width == 0 || height == 0 {
        return None;
    }
    let row_bytes = width.checked_mul(BPP)?;
    let stride_abs = if stride == 0 {
        row_bytes
    } else {
        stride.unsigned_abs() as usize
    };
    if stride_abs < row_bytes {
        return None;
    }
    let limit = if size > 0 {
        offset.checked_add(size)?.min(bytes.len())
    } else {
        bytes.len()
    };
    // A negative stride still addresses `height` rows upward from the chunk.
    let last = offset
        .checked_add(stride_abs.checked_mul(height - 1)?)?
        .checked_add(row_bytes)?;
    if offset >= limit || last > limit {
        return None;
    }

    let dst_stride = width * 3;
    let mut out = Vec::with_capacity(dst_stride * height);
    for row in 0..height {
        let src_row = if stride < 0 { height - 1 - row } else { row };
        let start = offset + src_row * stride_abs;
        let src = &bytes[start..start + row_bytes];
        if format == VideoFormat::BGRx || format == VideoFormat::BGRA {
            for px in src.as_chunks::<BPP>().0 {
                out.extend_from_slice(&px[..3]);
            }
        } else if format == VideoFormat::RGBx || format == VideoFormat::RGBA {
            for px in src.as_chunks::<BPP>().0 {
                out.extend_from_slice(&[px[2], px[1], px[0]]);
            }
        } else {
            return None;
        }
    }

    Some(FrameBuf {
        width: width as u32,
        height: height as u32,
        stride: dst_stride,
        format: PixelFormat::Bgr8,
        data: out,
    })
}

fn token_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("GH_PORTAL_TOKEN_FILE") {
        return Some(PathBuf::from(path));
    }
    // Runtime state, not source/config: keep it out of the repo even when the
    // dev-mode config lives in the checkout root.
    Some(gh_core::paths::resolve_paths().cache_dir.join(TOKEN_FILE))
}

/// Deletes the persisted ScreenCast restore token.
///
/// Returns the token path and whether a file was actually removed.
pub(crate) fn reset_restore_token() -> Result<(PathBuf, bool), String> {
    let path = token_path().ok_or_else(|| "could not resolve the token path".to_owned())?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok((path, true)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok((path, false)),
        Err(err) => Err(format!("could not delete {}: {err}", path.display())),
    }
}

fn load_restore_token() -> Option<String> {
    let path = token_path()?;
    let token = std::fs::read_to_string(path).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

fn save_restore_token(token: &str) {
    let Some(path) = token_path() else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(err) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(target: "gh_app::capture", "could not create token dir: {err}");
        return;
    }
    if let Err(err) = std::fs::write(&path, token) {
        tracing::warn!(target: "gh_app::capture", "could not persist restore token: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn bgrx_row(width: usize, row: u8) -> Vec<u8> {
        let mut data = Vec::new();
        for x in 0..width {
            data.extend_from_slice(&[row, x as u8, 7, 0xff]);
        }
        data
    }

    #[test]
    fn converts_bgrx_with_padding() {
        let width = 3;
        let height = 2;
        let stride = 16;
        let mut bytes = Vec::new();
        for row in 0..height {
            let mut line = bgrx_row(width, row as u8 + 1);
            line.resize(stride, 0xaa);
            bytes.extend_from_slice(&line);
        }
        let frame = convert_frame(
            &bytes,
            0,
            bytes.len(),
            stride as i32,
            width,
            height,
            VideoFormat::BGRx,
        )
        .expect("frame");
        assert_eq!(frame.width, 3);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.stride, 9);
        assert_eq!(&frame.data[0..3], &[1, 0, 7]);
        assert_eq!(&frame.data[9..12], &[2, 0, 7]);
    }

    #[test]
    fn converts_rgba_and_flips_negative_stride() {
        let width = 2;
        let height = 2;
        let stride = (width * BPP) as i32;
        // Bottom-up: first row in memory is the visual bottom row.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0, 0, 9, 255, 0, 0, 8, 255]); // bottom: B=9,8
        bytes.extend_from_slice(&[0, 0, 2, 255, 0, 0, 1, 255]); // top: B=2,1
        let frame = convert_frame(
            &bytes,
            0,
            bytes.len(),
            -stride,
            width,
            height,
            VideoFormat::RGBA,
        )
        .expect("frame");
        assert_eq!(&frame.data[0..3], &[2, 0, 0]);
        assert_eq!(&frame.data[3..6], &[1, 0, 0]);
        assert_eq!(&frame.data[6..9], &[9, 0, 0]);
    }

    #[test]
    fn rejects_truncated_buffers() {
        let bytes = vec![0u8; 8];
        assert!(
            convert_frame(&bytes, 0, bytes.len(), 16, 3, 2, VideoFormat::BGRx).is_none()
        );
    }

    #[test]
    fn crops_relative_to_origin() {
        let state = CaptureState::new();
        state.set_meta(StreamMeta {
            width: 4,
            height: 4,
            logical_width: 4,
            logical_height: 4,
            origin_x: 100,
            origin_y: 50,
            window: false,
        });
        let stride = 12;
        state.publish(FrameBuf {
            width: 4,
            height: 4,
            stride,
            format: PixelFormat::Bgr8,
            data: (0..stride * 4).map(|v| v as u8).collect(),
        });
        let frame = state.crop(101, 51, 2, 2, false).expect("crop");
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.data[0], 15);
        assert!(state.crop(0, 0, 2, 2, false).is_none());
    }

    /// Manual end-to-end check for the portal + PipeWire pipeline.
    ///
    /// Run with a graphical session and a ScreenCast portal available:
    ///
    /// ```text
    /// cargo test -p gh-app live_portal_capture -- --ignored --nocapture
    /// ```
    ///
    /// Select the game window (preferred) or a monitor in the portal dialog.
    /// The test waits up to 60 seconds for the first frame and prints the
    /// negotiated status/size.
    #[test]
    #[ignore = "requires a graphical session with xdg-desktop-portal"]
    fn live_portal_capture() {
        let capture = PipeWireCapture::start();
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut ready = None;
        while Instant::now() < deadline {
            if let Some(rect) = capture.stream_rect()
                && capture
                    .capture_region(rect.x, rect.y, 1, 1)
                    .is_some()
            {
                ready = Some(rect);
                break;
            }
            if !capture.session_open() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let Some(rect) = ready else {
            let status = capture.window_capture_status();
            capture.close();
            panic!("no portal frame within 60s (status: {status})");
        };
        println!(
            "portal stream: {}x{} at ({}, {}) ({})",
            rect.width,
            rect.height,
            rect.x,
            rect.y,
            capture.window_capture_status()
        );

        let w = rect.width.min(64);
        let h = rect.height.min(64);
        let frame = capture
            .capture_region(rect.x, rect.y, w, h)
            .expect("crop from latest portal frame");
        assert_eq!(frame.width, w as u32);
        assert_eq!(frame.height, h as u32);
        assert_eq!(frame.format, PixelFormat::Bgr8);
        assert_eq!(frame.stride, w as usize * 3);
        capture.close();
    }
}
